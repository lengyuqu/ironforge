//! Release service — business logic for releases.

use chrono::Utc;
use sea_orm::{ActiveValue::Set, DatabaseConnection, TransactionTrait};
use std::path::{Path, PathBuf};

use crate::error::{CoreContext, CoreError, CoreResult};

use rg_db::{
    entities::release::{ActiveModel as ReleaseActiveModel, Model as Release},
    entities::release_asset::{ActiveModel as AssetActiveModel, Model as Asset},
};

/// Create a new release with the historical semantics: a target that cannot
/// be resolved is stored verbatim (used by imports, which carry tag names from
/// another host and may not have the tag in the local repository yet).
#[allow(clippy::too_many_arguments)]
pub async fn create_release(
    db: &DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    tag_name: &str,
    title: &str,
    body: Option<&str>,
    target_commitish: &str,
    is_draft: bool,
    is_prerelease: bool,
    repo_path: &std::path::Path,
) -> CoreResult<Release> {
    create_release_with_target(
        db,
        repo_id,
        author_id,
        tag_name,
        title,
        body,
        target_commitish,
        is_draft,
        is_prerelease,
        repo_path,
        false,
    )
    .await
}

/// Create a new release, resolving `target_commitish` (a ref or commit SHA) to
/// the exact commit when the repository has it. An explicit target that does
/// not resolve is refused before anything is written. The stored
/// `target_commitish` becomes that resolved commit SHA so archives and
/// verification stay tied to one tree even if a branch moves later.
#[allow(clippy::too_many_arguments)]
pub async fn create_release_with_target(
    db: &DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    tag_name: &str,
    title: &str,
    body: Option<&str>,
    target_commitish: &str,
    is_draft: bool,
    is_prerelease: bool,
    repo_path: &std::path::Path,
    explicit_target: bool,
) -> CoreResult<Release> {
    // Validate inputs
    if tag_name.is_empty() {
        return Err(CoreError::invalid_input("tag_name cannot be empty"));
    }
    if title.is_empty() {
        return Err(CoreError::invalid_input("title cannot be empty"));
    }

    // Check for duplicate tag
    if rg_db::ops::release_ops::find_by_repo_and_tag(db, repo_id, tag_name)
        .await?
        .is_some()
    {
        return Err(CoreError::conflict(format!(
            "release with tag '{}' already exists",
            tag_name
        )));
    }

    let repo = gix::open(repo_path).ok();
    let stored_target = match repo
        .as_ref()
        .and_then(|repo| resolve_commit_object(repo, target_commitish))
    {
        Some(id) => id.to_string(),
        None => {
            if explicit_target {
                return Err(CoreError::invalid_input(format!(
                    "target '{}' does not resolve to a commit in this repository",
                    target_commitish
                )));
            }
            // An empty repository has no commit to resolve against; keep the
            // historical storage of the requested branch name.
            target_commitish.to_string()
        }
    };

    let now = Utc::now();
    let model = ReleaseActiveModel {
        repo_id: Set(repo_id),
        author_id: Set(author_id),
        tag_name: Set(tag_name.to_string()),
        title: Set(title.to_string()),
        body: Set(body.map(str::to_string)),
        target_commitish: Set(stored_target),
        is_draft: Set(is_draft),
        is_prerelease: Set(is_prerelease),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };

    // Validation and the duplicate-tag check stay outside the transaction: a
    // conflict is a refusal, not a partially written row, and SQLite has no row
    // locks for the check to gain anything from being inside.
    let txn = db.begin().await.context("db: begin release transaction")?;

    let release = rg_db::ops::release_ops::create(&txn, model).await?;

    // The `release.created` log row is written on the **same** transaction as
    // the release (#15, step 5), so the two commit or roll back together: no
    // release without its event. The payload is exactly what
    // `trigger_release_created` published before, only built earlier.
    let payload = serde_json::json!({
        "id": release.id,
        "repo_id": release.repo_id,
        "tag_name": release.tag_name,
        "title": release.title,
        "body": release.body,
        "is_draft": release.is_draft,
        "is_prerelease": release.is_prerelease,
        "author_id": release.author_id,
    });
    let event_payload = serde_json::json!({
        "event": "release.created",
        "release": payload,
    });
    crate::webhook::service::record_event_in_txn(&txn, repo_id, "release.created", &event_payload)
        .await?;

    txn.commit()
        .await
        .context("db: commit release transaction")?;

    // Delivery stays outside the transaction: a receiver must never be woken by
    // an event whose release did not commit, and the log row is already written,
    // so this only finds hooks and spawns.
    if let Err(e) =
        crate::webhook::service::deliver_event(db, repo_id, "release.created", &event_payload).await
    {
        tracing::warn!("Failed to deliver release.created webhook: {e}");
    }

    Ok(release)
}

/// List releases for a repository.
pub async fn list_releases(
    db: &DatabaseConnection,
    repo_id: i64,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<Release>, i64)> {
    Ok(rg_db::ops::release_ops::list_by_repo(db, repo_id, offset, limit).await?)
}

/// The release `id`, as long as it belongs to `repo_id`.
///
/// Another repository's release reads as missing: an id on its own must not
/// say what a caller may reach, and the route's repository is what was
/// authorized.
async fn release_in_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    release_id: i64,
) -> CoreResult<Release> {
    rg_db::ops::release_ops::find_by_id(db, release_id)
        .await?
        .filter(|release| release.repo_id == repo_id)
        .ok_or_else(|| CoreError::not_found("release not found"))
}

/// The asset `id`, as long as its release belongs to `repo_id`.
async fn asset_in_repo(db: &DatabaseConnection, repo_id: i64, asset_id: i64) -> CoreResult<Asset> {
    let asset = rg_db::ops::release_ops::find_asset_by_id(db, asset_id)
        .await?
        .ok_or_else(|| CoreError::not_found("asset not found"))?;
    release_in_repo(db, repo_id, asset.release_id).await?;
    Ok(asset)
}

/// Get a release by ID, scoped to the repository it must belong to.
pub async fn get_release(db: &DatabaseConnection, repo_id: i64, id: i64) -> CoreResult<Release> {
    release_in_repo(db, repo_id, id).await
}

/// Update a release of `repo_id`.
#[allow(clippy::too_many_arguments)]
pub async fn update_release(
    db: &DatabaseConnection,
    repo_id: i64,
    id: i64,
    title: Option<&str>,
    body: Option<&str>,
    is_draft: Option<bool>,
    is_prerelease: Option<bool>,
) -> CoreResult<Release> {
    let existing = release_in_repo(db, repo_id, id).await?;

    let mut model: ReleaseActiveModel = existing.into();
    if let Some(t) = title {
        model.title = Set(t.to_string());
    }
    if let Some(b) = body {
        model.body = Set(Some(b.to_string()));
    }
    if let Some(d) = is_draft {
        model.is_draft = Set(d);
    }
    if let Some(p) = is_prerelease {
        model.is_prerelease = Set(p);
    }
    model.updated_at = Set(Utc::now());

    Ok(rg_db::ops::release_ops::update(db, model).await?)
}

/// Delete a release of `repo_id`.
pub async fn delete_release(db: &DatabaseConnection, repo_id: i64, id: i64) -> CoreResult<()> {
    // Get release info for webhook before deleting
    let release = release_in_repo(db, repo_id, id).await?;
    let repo_id = release.repo_id;

    rg_db::ops::release_ops::delete_by_id(db, id).await?;

    // Trigger release.deleted webhook
    let payload = serde_json::json!({
        "id": release.id,
        "repo_id": release.repo_id,
        "tag_name": release.tag_name,
        "title": release.title,
    });
    if let Err(e) = crate::webhook::service::trigger_release_deleted(db, repo_id, &payload).await {
        tracing::warn!("Failed to trigger release.deleted webhook: {e}");
    }

    Ok(())
}

/// Upload a release asset to a release of `repo_id` (saves the file and
/// creates the DB record). The blob key carries the route's owner and name,
/// so the release has to be that repository's.
#[allow(clippy::too_many_arguments)]
pub async fn upload_asset(
    db: &DatabaseConnection,
    repo_id: i64,
    release_id: i64,
    storage: &dyn crate::blob_storage::BlobStorage,
    repo_root: &Path,
    owner: &str,
    repo_name: &str,
    filename: &str,
    size: i64,
    content_type: &str,
    uploader_id: i64,
    data: &[u8],
) -> CoreResult<Asset> {
    let _release = release_in_repo(db, repo_id, release_id).await?;

    // Record the integrity digest before persisting the row so the DB record
    // and the stored blob always agree. Exposed to clients on download as
    // `x-checksum-sha256`.
    let sha256 = {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(data);
        hex::encode(hasher.finalize())
    };

    // Create DB record first to get asset ID
    let model = AssetActiveModel {
        release_id: Set(release_id),
        filename: Set(filename.to_string()),
        size: Set(size),
        content_type: Set(content_type.to_string()),
        download_count: Set(0),
        uploader_id: Set(uploader_id),
        created_at: Set(Utc::now()),
        sha256: Set(Some(sha256)),
        ..Default::default()
    };
    let asset = rg_db::ops::release_ops::create_asset(db, model).await?;

    let key = asset_blob_key(owner, repo_name, &asset)?;
    if let Err(error) = storage.put(&key, data).await {
        let _ = rg_db::ops::release_ops::delete_asset_by_id(db, asset.id).await;
        return Err(blob_error(error, "failed to write release asset"));
    }

    // Keep the parameter during the compatibility window: old assets are read
    // from this root, while all new writes use backend-neutral keys.
    let _ = repo_root;

    Ok(asset)
}

/// Download a release asset of `repo_id` (increments download count, returns
/// the file bytes).
pub async fn download_asset(
    db: &DatabaseConnection,
    repo_id: i64,
    asset_id: i64,
    storage: &dyn crate::blob_storage::BlobStorage,
    repo_root: &Path,
    owner: &str,
    repo_name: &str,
) -> CoreResult<(Asset, Vec<u8>)> {
    let asset = asset_in_repo(db, repo_id, asset_id).await?;

    // Increment download count
    rg_db::ops::release_ops::increment_download_count(db, asset_id).await?;

    let key = asset_blob_key(owner, repo_name, &asset)?;
    let data = match storage.get(&key).await {
        Ok(data) => data,
        Err(crate::blob_storage::BlobStorageError::NotFound(_)) => {
            let file_path = asset_file_path(repo_root, owner, repo_name, &asset);
            match tokio::fs::read(&file_path).await {
                Ok(data) => data,
                // Neither the current backend nor the legacy location has the
                // bytes: the asset's content is unavailable. Do not echo the
                // storage path to the client.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tracing::warn!(
                        asset_id,
                        path = %file_path.display(),
                        "release asset content missing from storage"
                    );
                    return Err(CoreError::not_found("asset content not found"));
                }
                Err(error) => return Err(error).context("failed to read legacy release asset"),
            }
        }
        Err(error) => return Err(blob_error(error, "failed to read release asset")),
    };

    Ok((asset, data))
}

/// Get a release asset by ID, scoped to `repo_id` (without incrementing the
/// download count).
pub async fn get_asset(db: &DatabaseConnection, repo_id: i64, asset_id: i64) -> CoreResult<Asset> {
    asset_in_repo(db, repo_id, asset_id).await
}

/// List assets for a release of `repo_id`.
pub async fn list_assets(
    db: &DatabaseConnection,
    repo_id: i64,
    release_id: i64,
) -> CoreResult<Vec<Asset>> {
    release_in_repo(db, repo_id, release_id).await?;
    Ok(rg_db::ops::release_ops::list_assets(db, release_id).await?)
}

/// Delete a release asset of `repo_id` (removes the DB record and the file).
pub async fn delete_asset(
    db: &DatabaseConnection,
    repo_id: i64,
    asset_id: i64,
    storage: &dyn crate::blob_storage::BlobStorage,
    repo_root: &Path,
    owner: &str,
    repo_name: &str,
) -> CoreResult<()> {
    let asset = asset_in_repo(db, repo_id, asset_id).await?;

    let key = asset_blob_key(owner, repo_name, &asset)?;
    if let Err(error) = storage.delete(&key).await {
        tracing::warn!(%key, %error, "failed to remove release asset blob");
    }

    // Remove file from disk (ignore errors if file doesn't exist)
    let file_path = asset_file_path(repo_root, owner, repo_name, &asset);
    if let Err(e) = tokio::fs::remove_file(&file_path).await {
        tracing::warn!("Failed to remove asset file {}: {e}", file_path.display());
    }

    // Remove parent directory if empty
    if let Some(parent) = file_path.parent() {
        if let Err(e) = tokio::fs::remove_dir(parent).await {
            tracing::warn!("Failed to remove asset directory {}: {e}", parent.display());
        }
    }

    // Delete DB record
    rg_db::ops::release_ops::delete_asset_by_id(db, asset_id).await?;

    Ok(())
}

/// Get the storage directory for release assets.
fn asset_storage_dir(repo_root: &Path, owner: &str, repo_name: &str) -> PathBuf {
    repo_root.join(format!("{}/{}.releases/assets", owner, repo_name))
}

/// Get the file path for a specific asset.
fn asset_file_path(repo_root: &Path, owner: &str, repo_name: &str, asset: &Asset) -> PathBuf {
    asset_storage_dir(repo_root, owner, repo_name)
        .join(asset.id.to_string())
        .join(&asset.filename)
}

/// Classify a blob-storage failure: an invalid key is a caller mistake (for
/// example an empty filename), everything else is an internal storage fault.
fn blob_error(error: crate::blob_storage::BlobStorageError, context: &str) -> CoreError {
    match error {
        crate::blob_storage::BlobStorageError::InvalidKey(_) => {
            CoreError::invalid_input("invalid release asset name")
        }
        other => CoreError::Internal(anyhow::Error::new(other).context(context.to_string())),
    }
}

fn asset_blob_key(
    owner: &str,
    repo_name: &str,
    asset: &Asset,
) -> CoreResult<crate::blob_storage::BlobKey> {
    let release_id = asset.release_id.to_string();
    let asset_id = asset.id.to_string();
    crate::blob_storage::BlobKey::from_segments([
        "releases",
        owner,
        repo_name,
        &release_id,
        &asset_id,
        &asset.filename,
    ])
    .map_err(|error| blob_error(error, "failed to build release asset key"))
}

// ─── Target resolution, tag source and generated notes ───────────────────

fn resolve_commit_object(repo: &gix::Repository, spec: &str) -> Option<gix::ObjectId> {
    if spec.is_empty() {
        return None;
    }
    let mut candidates = vec![spec.to_string()];
    if !spec.starts_with("refs/") {
        candidates.push(format!("refs/heads/{spec}"));
        candidates.push(format!("refs/tags/{spec}"));
    }
    for candidate in candidates {
        let Ok(id) = repo.rev_parse_single(candidate.as_str()) else {
            continue;
        };
        let Ok(object) = repo.find_object(id) else {
            continue;
        };
        let Ok(commit) = object.peel_to_commit() else {
            continue;
        };
        return Some(commit.id);
    }
    None
}

fn message_after_headers(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    match text.split_once("\n\n") {
        Some((_, message)) => message.trim_end().to_string(),
        None => String::new(),
    }
}

/// Resolve a stored release target (a commit SHA or a ref) to a commit SHA.
pub fn resolve_release_target(repo_path: &Path, target: &str) -> CoreResult<String> {
    let repo = gix::open(repo_path)
        .map_err(|e| CoreError::internal(format!("failed to open repository: {e}")))?;
    resolve_commit_object(&repo, target)
        .map(|id| id.to_string())
        .ok_or_else(|| {
            CoreError::not_found(format!(
                "release target '{}' does not resolve to a commit",
                target
            ))
        })
}

/// Inspect one tag: whether it is annotated, the commit it peels to, and the
/// note text (annotation message, or commit message for a lightweight tag).
pub fn tag_source(repo_path: &Path, tag: &str) -> CoreResult<serde_json::Value> {
    if tag.is_empty() {
        return Err(CoreError::invalid_input("tag name cannot be empty"));
    }
    let repo = gix::open(repo_path)
        .map_err(|e| CoreError::internal(format!("failed to open repository: {e}")))?;
    let full = format!("refs/tags/{tag}");
    let id = repo
        .rev_parse_single(full.as_str())
        .map_err(|_| CoreError::not_found(format!("tag '{}' not found in repository", tag)))?;
    let object = repo
        .find_object(id)
        .map_err(|e| CoreError::internal(format!("failed to read tag object: {e}")))?;
    let raw = object.data.clone();
    let annotated = object.try_into_tag().is_ok();
    let peeled = repo
        .find_object(id)
        .ok()
        .and_then(|object| object.peel_to_commit().ok())
        .ok_or_else(|| {
            CoreError::invalid_input(format!("tag '{}' does not point to a commit", tag))
        })?;
    let commit_sha = peeled.id.to_string();
    let message = if annotated {
        message_after_headers(&raw)
    } else {
        let commit_raw = repo
            .find_object(peeled.id)
            .map(|object| object.data.clone())
            .unwrap_or_default();
        let parsed = message_after_headers(&commit_raw);
        if parsed.is_empty() {
            peeled
                .message_raw()
                .map(|message| String::from_utf8_lossy(message).trim_end().to_string())
                .unwrap_or_default()
        } else {
            parsed
        }
    };
    Ok(serde_json::json!({
        "tag": tag,
        "object_sha": id.to_string(),
        "commit_sha": commit_sha,
        "annotated": annotated,
        "message": message,
    }))
}
