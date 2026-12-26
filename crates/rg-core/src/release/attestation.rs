//! Detached release attestations: store and list publisher signatures.
//!
//! The server verifies the Ed25519 signature over the canonical manifest and
//! that the manifest still matches the release and its assets at submission
//! time. It never holds a private key and never decides publisher trust: a
//! valid signature here only means "this key signed these bytes", not that
//! any client should trust the key.
use chrono::Utc;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use rg_db::entities::release::Model as Release;
use rg_db::entities::release_asset::Model as Asset;
use rg_db::entities::release_attestation::{ActiveModel, Model as Attestation};
use rg_db::ops::release_attestation_ops as ops;
use rg_db::ops::release_ops;
use sea_orm::{ActiveValue::Set, DatabaseConnection};

use crate::error::{CoreError, CoreResult};

use super::manifest::{is_pinned_commit, is_sha256_hex, Manifest, ManifestAsset, MANIFEST_SCHEMA};

pub const ATTESTATION_ALGORITHM: &str = "ed25519";

#[derive(Debug, Clone)]
pub struct SubmitAttestation {
    pub manifest: serde_json::Value,
    pub algorithm: String,
    pub public_key: String,
    pub signature: String,
}

/// Decode a standard padded base64 string to exactly `len` bytes.
fn decode_exact(value: &str, len: usize, what: &str) -> CoreResult<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    if value != value.trim() {
        return Err(CoreError::invalid_input(format!(
            "{what} must not have surrounding whitespace"
        )));
    }
    let bytes = STANDARD
        .decode(value)
        .map_err(|_| CoreError::invalid_input(format!("{what} is not valid base64")))?;
    if bytes.len() != len {
        return Err(CoreError::invalid_input(format!(
            "{what} must decode to {len} bytes"
        )));
    }
    Ok(bytes)
}

fn manifest_from_value(value: &serde_json::Value) -> CoreResult<Manifest> {
    let mut manifest: Manifest = serde_json::from_value(value.clone())
        .map_err(|_| CoreError::invalid_input("manifest does not match the version 1 schema"))?;
    if manifest.schema != MANIFEST_SCHEMA {
        return Err(CoreError::invalid_input(format!(
            "unsupported manifest schema (expected {MANIFEST_SCHEMA})"
        )));
    }
    if manifest.instance.is_empty()
        || manifest.instance.len() > 512
        || manifest.instance != manifest.instance.trim()
        || manifest.instance.chars().any(char::is_control)
        || !(manifest.instance.starts_with("http://") || manifest.instance.starts_with("https://"))
    {
        return Err(CoreError::invalid_input(
            "manifest instance must be a canonical http(s) origin",
        ));
    }
    manifest.normalize();
    for asset in &manifest.assets {
        if asset.id <= 0
            || asset.filename.is_empty()
            || asset.size < 0
            || !is_sha256_hex(&asset.sha256)
        {
            return Err(CoreError::invalid_input(
                "manifest has an invalid asset record",
            ));
        }
    }
    if !is_pinned_commit(&manifest.target_commitish) {
        return Err(CoreError::invalid_input(
            "manifest target_commitish must be a pinned commit SHA",
        ));
    }
    Ok(manifest)
}

fn current_assets(assets: &[Asset]) -> CoreResult<Vec<ManifestAsset>> {
    let mut rows = Vec::with_capacity(assets.len());
    for asset in assets {
        let sha256 = asset
            .sha256
            .as_deref()
            .filter(|sha| is_sha256_hex(sha))
            .ok_or_else(|| {
                CoreError::conflict(format!(
                    "asset {} '{}' has no recorded SHA-256 and cannot be attested",
                    asset.id, asset.filename
                ))
            })?;
        rows.push(ManifestAsset {
            id: asset.id,
            filename: asset.filename.clone(),
            size: asset.size,
            sha256: sha256.to_ascii_lowercase(),
        });
    }
    rows.sort_by_key(|asset| asset.id);
    Ok(rows)
}

/// Whether `manifest` binds exactly the current release identity and assets.
fn manifest_matches(manifest: &Manifest, release: &Release, assets: &[Asset]) -> CoreResult<()> {
    let expected = current_assets(assets)?;
    let mut manifest = manifest.clone();
    manifest.normalize();
    if manifest.repository_id != release.repo_id
        || manifest.release_id != release.id
        || manifest.tag_name != release.tag_name
        || manifest.target_commitish != release.target_commitish
    {
        return Err(CoreError::conflict(
            "manifest does not match the current release identity or target",
        ));
    }
    if manifest.assets != expected {
        return Err(CoreError::conflict(
            "manifest does not match the current release assets",
        ));
    }
    if manifest
        .assets
        .windows(2)
        .any(|pair| pair[0].id == pair[1].id)
    {
        return Err(CoreError::invalid_input(
            "manifest contains duplicate asset ids",
        ));
    }
    Ok(())
}

fn attestation_json(row: &Attestation, manifest: &Manifest, current: bool) -> serde_json::Value {
    serde_json::json!({
        "id": row.id,
        "repo_id": row.repo_id,
        "release_id": row.release_id,
        "manifest_sha256": row.manifest_sha256,
        "manifest": manifest,
        "algorithm": row.algorithm,
        "public_key": row.public_key,
        "signature": row.signature,
        "submitted_by": row.submitted_by,
        "created_at": row.created_at,
        "current": current,
        // Explicitly never a trust verdict: only a local trust config can
        // decide whether this publisher key is trusted.
        "trust": "not_evaluated",
    })
}

fn row_manifest(row: &Attestation) -> Option<Manifest> {
    serde_json::from_str::<Manifest>(&row.manifest_json).ok()
}

fn row_is_current(row: &Attestation, release: &Release, assets: &[Asset]) -> bool {
    let Some(manifest) = row_manifest(row) else {
        return false;
    };
    if manifest.manifest_sha256().ok().as_deref() != Some(row.manifest_sha256.as_str()) {
        return false;
    }
    manifest_matches(&manifest, release, assets).is_ok()
}

/// Store one detached signature over the current manifest.
///
/// Returns `(record, created)`. Re-submitting the same key and signature for
/// the same manifest returns the existing row (`created=false`); a different
/// signature for the same key and manifest is a conflict.
pub async fn submit_attestation(
    db: &DatabaseConnection,
    repo_id: i64,
    release_id: i64,
    actor_id: i64,
    request: SubmitAttestation,
) -> CoreResult<(serde_json::Value, bool)> {
    if request.algorithm != ATTESTATION_ALGORITHM {
        return Err(CoreError::invalid_input(format!(
            "unsupported algorithm (expected {ATTESTATION_ALGORITHM})"
        )));
    }
    let public_key = request.public_key.trim().to_string();
    let signature = request.signature.trim().to_string();
    let key_bytes = decode_exact(&public_key, 32, "public_key")?;
    let sig_bytes = decode_exact(&signature, 64, "signature")?;
    let verifying_key = VerifyingKey::from_bytes(&key_bytes.try_into().expect("32 bytes"))
        .map_err(|_| CoreError::invalid_input("public_key is not a valid Ed25519 key"))?;
    let sig_array: [u8; 64] = sig_bytes.try_into().expect("64 bytes");
    let signature_value = Signature::from_bytes(&sig_array);

    let manifest = manifest_from_value(&request.manifest)?;
    let signing_bytes = manifest
        .signing_bytes()
        .map_err(|_| CoreError::invalid_input("manifest cannot be serialized"))?;
    let manifest_sha256 = manifest
        .manifest_sha256()
        .map_err(|_| CoreError::invalid_input("manifest cannot be hashed"))?;
    verifying_key
        .verify(&signing_bytes, &signature_value)
        .map_err(|_| {
            CoreError::invalid_input("signature does not verify over the canonical manifest")
        })?;

    let tx = super::service::begin_locked_release(db, repo_id).await?;
    let result: CoreResult<(Attestation, bool)> = async {
        if !release_ops::lock_release(&tx, repo_id, release_id).await? {
            return Err(CoreError::not_found("release not found"));
        }
        let release = release_ops::find_by_id(&tx, release_id)
            .await?
            .filter(|release| release.repo_id == repo_id)
            .ok_or_else(|| CoreError::not_found("release not found"))?;
        let assets = release_ops::list_assets(&tx, release_id).await?;
        manifest_matches(&manifest, &release, &assets)?;

        if let Some(existing) =
            ops::find_identity(&tx, release_id, &manifest_sha256, &public_key).await?
        {
            if existing.signature == signature {
                return Ok((existing, false));
            }
            return Err(CoreError::conflict(
                "this public key already attested this manifest with a different signature",
            ));
        }
        let manifest_json = serde_json::to_string(&manifest)
            .map_err(|_| CoreError::internal("manifest cannot be stored"))?;
        let model = ActiveModel {
            repo_id: Set(repo_id),
            release_id: Set(release_id),
            manifest_sha256: Set(manifest_sha256.clone()),
            manifest_json: Set(manifest_json),
            algorithm: Set(request.algorithm.clone()),
            public_key: Set(public_key.clone()),
            signature: Set(signature.clone()),
            submitted_by: Set(actor_id),
            created_at: Set(Utc::now()),
            ..Default::default()
        };
        let created = ops::create(&tx, model).await?;
        Ok((created, true))
    }
    .await;
    match result {
        Ok((row, created)) => {
            tx.commit().await?;
            Ok((attestation_json(&row, &manifest, true), created))
        }
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

/// List stored signatures with a server hint whether each still matches the
/// current manifest. The hint is not trust and not a signature verification.
pub async fn list_attestations(
    db: &DatabaseConnection,
    repo_id: i64,
    release_id: i64,
) -> CoreResult<serde_json::Value> {
    let release = release_ops::find_by_id(db, release_id)
        .await?
        .filter(|release| release.repo_id == repo_id)
        .ok_or_else(|| CoreError::not_found("release not found"))?;
    let assets = release_ops::list_assets(db, release_id).await?;
    let rows = ops::list_by_release(db, release_id).await?;
    let items: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            let current = row_is_current(row, &release, &assets);
            match row_manifest(row) {
                Some(manifest) => attestation_json(row, &manifest, current),
                None => serde_json::json!({
                    "id": row.id,
                    "repo_id": row.repo_id,
                    "release_id": row.release_id,
                    "manifest_sha256": row.manifest_sha256,
                    "manifest": serde_json::Value::Null,
                    "algorithm": row.algorithm,
                    "public_key": row.public_key,
                    "signature": row.signature,
                    "submitted_by": row.submitted_by,
                    "created_at": row.created_at,
                    "current": false,
                    "trust": "not_evaluated",
                }),
            }
        })
        .collect();
    Ok(serde_json::json!({
        "release_id": release.id,
        "tag_name": release.tag_name,
        "attestations": items,
    }))
}

/// Remove attestations together with a deleted release, on the caller's
/// transaction/connection.
pub async fn delete_for_release_conn<C: sea_orm::ConnectionTrait>(
    db: &C,
    release_id: i64,
) -> CoreResult<()> {
    ops::delete_by_release(db, release_id)
        .await
        .map_err(|error| CoreError::internal(anyhow::anyhow!(error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_shape_is_rejected_when_not_canonical() {
        let value = serde_json::json!({
            "schema": MANIFEST_SCHEMA,
            "instance": "https://forge.example",
            "repository_id": 1,
            "release_id": 1,
            "tag_name": "v1",
            "target_commitish": "main",
            "assets": []
        });
        assert!(manifest_from_value(&value).is_err());
    }
}
