//! An upload writes a fresh immutable object before making it visible. The
//! release row serializes publication, including upgrades with duplicate names.
use crate::blob_storage::{BlobKey, BlobStorage, BlobStorageError};
use crate::error::{CoreError, CoreResult};
use chrono::Utc;
use rg_db::entities::release_asset::{ActiveModel, Model as Asset};
use rg_db::ops::release_ops as ops;
use sea_orm::{ActiveValue::Set, DatabaseConnection, TransactionTrait};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn storage_error(error: BlobStorageError) -> CoreError {
    match error {
        BlobStorageError::NotFound(_) => CoreError::not_found("asset content not found"),
        BlobStorageError::InvalidKey(_) => CoreError::invalid_input("invalid release asset key"),
        other => {
            CoreError::Internal(anyhow::Error::new(other).context("release asset storage failure"))
        }
    }
}

fn safe_segment(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

/// A legacy row has a frozen owner/name, independent of the current route.
/// Assets predating blob storage also have a possible local file location.
fn locations(
    asset: &Asset,
    root: &Path,
    owner: &str,
    repo: &str,
) -> CoreResult<(BlobKey, Option<PathBuf>)> {
    let (owner, repo) = match asset.storage_key.as_deref() {
        Some(key) if key.starts_with("releases/") => {
            return Ok((BlobKey::new(key).map_err(storage_error)?, None))
        }
        Some(ns) => ns
            .strip_prefix("legacy/")
            .and_then(|ns| ns.split_once('/'))
            .ok_or_else(|| CoreError::internal("invalid legacy namespace"))?,
        None => (owner, repo),
    };
    if !safe_segment(owner) || !safe_segment(repo) {
        return Err(CoreError::internal("invalid legacy namespace"));
    }
    let rel = asset.release_id.to_string();
    let id = asset.id.to_string();
    let key = BlobKey::from_segments(["releases", owner, repo, &rel, &id, &asset.filename])
        .map_err(storage_error)?;
    let file = safe_segment(&asset.filename).then(|| {
        root.join(owner)
            .join(format!("{repo}.releases"))
            .join("assets")
            .join(id)
            .join(&asset.filename)
    });
    Ok((key, file))
}

fn matches_record(asset: &Asset, bytes: &[u8]) -> bool {
    asset.size == bytes.len() as i64
        && asset
            .sha256
            .as_deref()
            .is_none_or(|sha| sha.eq_ignore_ascii_case(&digest(bytes)))
}

/// Only on a miss for a pre-upgrade row: a rename may already have happened
/// before we could freeze the namespace. Never guess by filename or by repo
/// name. Require both immutable ids, exact encoded name, size and digest.
async fn recover(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    asset: &Asset,
) -> CoreResult<Vec<u8>> {
    let missing = || CoreError::not_found("asset content not found");
    if asset.sha256.is_none() {
        tracing::warn!(
            asset_id = asset.id,
            "cannot recover an unlocated asset without a digest"
        );
        return Err(missing());
    }
    let suffix = BlobKey::from_segments([
        asset.release_id.to_string().as_str(),
        asset.id.to_string().as_str(),
        &asset.filename,
    ])
    .map_err(storage_error)?;
    let suffix = format!("/{suffix}");
    let prefix = BlobKey::new("releases").map_err(storage_error)?;
    let mut found = None;
    for entry in storage.list(Some(&prefix)).await.map_err(storage_error)? {
        let key = entry.key.as_str();
        if entry.size != asset.size as u64
            || !key.starts_with("releases/")
            || key.split('/').count() != 6
            || !key.ends_with(&suffix)
        {
            continue;
        }
        let data = storage.get(&entry.key).await.map_err(storage_error)?;
        if !matches_record(asset, &data) {
            continue;
        }
        if found.is_some() {
            return Err(CoreError::conflict(
                "multiple legacy copies match the asset; operator review required",
            ));
        }
        found = Some((entry.key, data));
    }
    let (key, data) = found.ok_or_else(missing)?;
    ops::pin_recovered_key(db, asset, key.as_str()).await?;
    tracing::info!(
        asset_id = asset.id,
        release_id = asset.release_id,
        "recovered legacy release asset by id and digest"
    );
    Ok(data)
}

async fn read_bytes(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    root: &Path,
    owner: &str,
    repo: &str,
    asset: &Asset,
) -> CoreResult<Vec<u8>> {
    let (key, legacy) = locations(asset, root, owner, repo)?;
    let data = match storage.get(&key).await {
        Ok(data) => data,
        Err(BlobStorageError::NotFound(_))
            if !asset
                .storage_key
                .as_deref()
                .is_some_and(|k| k.starts_with("releases/")) =>
        {
            if let Some(path) = legacy {
                match tokio::fs::read(path).await {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return recover(db, storage, asset).await
                    }
                    Err(e) => {
                        return Err(anyhow::Error::new(e)
                            .context("reading legacy release asset")
                            .into())
                    }
                }
            } else {
                return recover(db, storage, asset).await;
            }
        }
        Err(e) => return Err(storage_error(e)),
    };
    if !matches_record(asset, &data) {
        return Err(CoreError::conflict(
            "asset content does not match its size or digest",
        ));
    }
    Ok(data)
}

async fn discard(storage: &dyn BlobStorage, key: &BlobKey) {
    if let Err(error) = storage.delete(key).await {
        tracing::warn!(%key,%error,"release asset object cleanup failed");
    }
}

async fn retire(storage: &dyn BlobStorage, root: &Path, owner: &str, repo: &str, asset: &Asset) {
    match locations(asset, root, owner, repo) {
        Ok((key, legacy)) => {
            discard(storage, &key).await;
            if let Some(path) = legacy {
                if let Err(error) = tokio::fs::remove_file(path).await {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(%error,asset_id=asset.id,"legacy asset cleanup failed");
                    }
                }
            }
        }
        Err(error) => {
            tracing::warn!(%error,asset_id=asset.id,"cannot locate retired release asset")
        }
    }
}

/// expected_id is absent on ordinary POST. PUT uses 0 to require absence or
/// a positive asset id for compare-and-swap. A replacement gets a new id.
#[allow(clippy::too_many_arguments)]
pub async fn upload_asset(
    db: &DatabaseConnection,
    repo_id: i64,
    release_id: i64,
    storage: &dyn BlobStorage,
    root: &Path,
    owner: &str,
    repo: &str,
    filename: &str,
    size: i64,
    content_type: &str,
    uploader_id: i64,
    data: &[u8],
    expected_id: Option<i64>,
) -> CoreResult<Asset> {
    super::service::get_release(db, repo_id, release_id).await?;
    if !safe_segment(filename) || filename.len() > 255 || size != data.len() as i64 {
        return Err(CoreError::invalid_input("invalid asset filename or size"));
    }
    let hash = digest(data);
    let key = BlobKey::new(format!(
        "releases/v2/{repo_id}/{release_id}/{}",
        uuid::Uuid::new_v4()
    ))
    .map_err(storage_error)?;
    // A successful PUT alone is not proof that the staged object is readable.
    // Check the stored bytes before publishing any reference or retiring data.
    let stage = async {
        let stored = storage.put(&key, data).await.map_err(storage_error)?;
        if stored.size != size as u64 || storage.get(&key).await.map_err(storage_error)? != data {
            return Err(CoreError::internal("incomplete asset write"));
        }
        Ok(())
    }
    .await;
    if let Err(error) = stage {
        discard(storage, &key).await;
        return Err(error);
    }
    // Keep storage I/O outside the transaction. Never delete a staged blob on
    // an ambiguous commit error: the transaction may have committed remotely.
    let publish: CoreResult<_> = async {
        let tx = db.begin().await?;
        if !ops::lock_release(&tx, repo_id, release_id).await? {
            return Err(CoreError::not_found("release not found"));
        }
        let mut old = ops::assets_named(&tx, release_id, filename).await?;
        if old.len() > 1 {
            return Err(CoreError::conflict(
                "ambiguous asset name; remove duplicates by asset id first",
            ));
        }
        let old = old.pop();
        if let Some(previous) = &old {
            if expected_id != Some(previous.id)
                && previous.sha256.as_deref() == Some(hash.as_str())
                && previous.size == size
            {
                tx.rollback().await?;
                return Ok((previous.clone(), None, None));
            }
            if expected_id != Some(previous.id) {
                return Err(CoreError::conflict(
                    "asset exists or changed; refresh before replacing it",
                ));
            }
            ops::delete_asset_by_id(&tx, previous.id).await?;
        } else if expected_id.is_some_and(|id| id != 0) {
            return Err(CoreError::conflict("asset changed before replacement"));
        }
        let model = ActiveModel {
            release_id: Set(release_id),
            filename: Set(filename.to_owned()),
            size: Set(size),
            content_type: Set(content_type.to_owned()),
            download_count: Set(0),
            uploader_id: Set(uploader_id),
            created_at: Set(Utc::now()),
            sha256: Set(Some(hash)),
            storage_key: Set(Some(key.as_str().to_owned())),
            name_key: Set(Some(digest(filename.as_bytes()))),
            ..Default::default()
        };
        let asset = ops::create_asset(&tx, model).await?;
        Ok((asset, Some(tx), old))
    }
    .await;
    match publish {
        Ok((asset, Some(tx), old)) => {
            tx.commit().await?;
            if let Some(old) = old {
                retire(storage, root, owner, repo, &old).await;
            }
            Ok(asset)
        }
        Ok((existing, None, _)) => {
            discard(storage, &key).await;
            read_bytes(db, storage, root, owner, repo, &existing).await?;
            Ok(existing)
        }
        Err(error) => {
            discard(storage, &key).await;
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn read_asset(
    db: &DatabaseConnection,
    repo_id: i64,
    asset_id: i64,
    storage: &dyn BlobStorage,
    root: &Path,
    owner: &str,
    repo: &str,
    count_download: bool,
) -> CoreResult<(Asset, Vec<u8>)> {
    let asset = super::service::get_asset(db, repo_id, asset_id).await?;
    let data = read_bytes(db, storage, root, owner, repo, &asset).await?;
    if count_download {
        ops::increment_download_count(db, asset_id).await?;
    }
    Ok((asset, data))
}

pub async fn delete_asset(
    db: &DatabaseConnection,
    repo_id: i64,
    asset_id: i64,
    storage: &dyn BlobStorage,
    root: &Path,
    owner: &str,
    repo: &str,
) -> CoreResult<()> {
    let asset = super::service::get_asset(db, repo_id, asset_id).await?;
    ops::delete_asset_by_id(db, asset_id).await?;
    retire(storage, root, owner, repo, &asset).await;
    Ok(())
}
