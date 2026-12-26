//! Release service — business logic for releases.

use chrono::Utc;
use sea_orm::{ActiveValue::Set, DatabaseConnection};
use std::path::Path;

use crate::error::{CoreContext, CoreError, CoreResult};

use crate::repo::refs::resolve_ref_commit;
use rg_db::{
    entities::release::{ActiveModel as ReleaseActiveModel, Model as Release},
    entities::release_asset::Model as Asset,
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
        TargetKind::Imported,
        false,
    )
    .await
}

/// Only explicit user input requires a resolvable target. Imports and
/// releases on an unborn default branch retain their historical text.
#[derive(Debug, Clone, Copy)]
pub enum TargetKind {
    Imported,
    DefaultBranch,
    Explicit,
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
    kind: TargetKind,
    is_latest: bool,
) -> CoreResult<Release> {
    // Validate inputs
    if tag_name.is_empty() {
        return Err(CoreError::invalid_input("tag_name cannot be empty"));
    }
    if title.is_empty() {
        return Err(CoreError::invalid_input("title cannot be empty"));
    }
    if is_latest && (is_draft || is_prerelease) {
        return Err(CoreError::invalid_input(
            "an explicit latest release must be published and stable (not draft or prerelease)",
        ));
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

    let target_ref = match kind {
        TargetKind::DefaultBranch => format!("refs/heads/{target_commitish}"),
        _ => target_commitish.to_owned(),
    };
    let stored_target = match gix::open(repo_path) {
        Ok(repo) => match resolve_ref_commit(&repo, &target_ref) {
            Ok(id) => id.to_string(),
            Err(_) if matches!(kind, TargetKind::Imported) => target_commitish.to_owned(),
            Err(CoreError::NotFound(_)) if matches!(kind, TargetKind::DefaultBranch) => {
                target_commitish.to_owned()
            }
            Err(CoreError::NotFound(_)) => {
                return Err(CoreError::invalid_input(format!(
                    "target '{target_commitish}' does not resolve to a commit in this repository"
                )))
            }
            Err(error) => return Err(error),
        },
        Err(_) if matches!(kind, TargetKind::Imported) => target_commitish.to_owned(),
        Err(error) => {
            return Err(CoreError::internal(format!(
                "failed to open repository: {error}"
            )))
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
        latest_repo_id: Set(if is_latest { Some(repo_id) } else { None }),
        ..Default::default()
    };

    // Serialize creation with target edits and tag cleanup.
    let txn = begin_locked_release(db, repo_id).await?;
    if rg_db::ops::release_ops::find_by_repo_and_tag(&txn, repo_id, tag_name)
        .await?
        .is_some()
    {
        return Err(CoreError::conflict(format!(
            "release with tag '{tag_name}' already exists"
        )));
    }
    if is_latest {
        rg_db::ops::release_ops::clear_latest_in_repo(&txn, repo_id, None).await?;
    }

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

pub async fn begin_locked_release(
    db: &DatabaseConnection,
    repo_id: i64,
) -> CoreResult<sea_orm::DatabaseTransaction> {
    rg_db::ops::release_ops::begin_locked(db, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))
}

/// The release `id`, as long as it belongs to `repo_id`.
///
/// Another repository's release reads as missing: an id on its own must not
/// say what a caller may reach, and the route's repository is what was
/// authorized.
pub async fn release_in_repo<C: sea_orm::ConnectionTrait>(
    db: &C,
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
///
/// `is_latest` is the explicit default-stable choice: `Some(true)` pins this
/// release as the repository's explicit default (refused for drafts and
/// pre-releases), `Some(false)` clears it, `None` leaves it unchanged unless
/// the update turns the release into a draft or pre-release, which clears the
/// marker so selection falls back to automatic newest-stable ordering.
#[allow(clippy::too_many_arguments)]
pub async fn update_release(
    db: &DatabaseConnection,
    repo_id: i64,
    id: i64,
    title: Option<&str>,
    body: Option<&str>,
    is_draft: Option<bool>,
    is_prerelease: Option<bool>,
    is_latest: Option<bool>,
) -> CoreResult<Release> {
    let tx = begin_locked_release(db, repo_id).await?;
    let existing = release_in_repo(&tx, repo_id, id).await?;
    let (updated, published) = update_release_in_tx(
        &tx,
        existing,
        title,
        body,
        is_draft,
        is_prerelease,
        is_latest,
        None,
    )
    .await?;
    tx.commit().await.context("db: commit release update")?;
    notify_published(db, &updated, published).await;
    Ok(updated)
}

/// Change release metadata inside the repository's release transaction.
#[allow(clippy::too_many_arguments)]
pub async fn update_release_in_tx(
    tx: &sea_orm::DatabaseTransaction,
    existing: Release,
    title: Option<&str>,
    body: Option<&str>,
    is_draft: Option<bool>,
    is_prerelease: Option<bool>,
    is_latest: Option<bool>,
    target: Option<String>,
) -> CoreResult<(Release, bool)> {
    let effective_draft = is_draft.unwrap_or(existing.is_draft);
    let effective_pre = is_prerelease.unwrap_or(existing.is_prerelease);
    if is_latest == Some(true) && (effective_draft || effective_pre) {
        return Err(CoreError::invalid_input(
            "an explicit latest release must be published and stable (not draft or prerelease)",
        ));
    }

    let published = existing.is_draft && is_draft == Some(false);
    let (repo_id, id) = (existing.repo_id, existing.id);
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
    if let Some(target) = target {
        model.target_commitish = Set(target);
    }
    if is_latest == Some(true) {
        rg_db::ops::release_ops::clear_latest_in_repo(tx, repo_id, Some(id)).await?;
        model.latest_repo_id = Set(Some(repo_id));
    } else if is_latest == Some(false) || effective_draft || effective_pre {
        model.latest_repo_id = Set(None);
    }
    model.updated_at = Set(Utc::now());
    let updated = rg_db::ops::release_ops::update(tx, model).await?;
    Ok((updated, published))
}

pub async fn notify_published(db: &DatabaseConnection, updated: &Release, published: bool) {
    if published {
        let payload = serde_json::json!({
            "id": updated.id,
            "repo_id": updated.repo_id,
            "tag_name": updated.tag_name,
            "title": updated.title,
            "is_draft": updated.is_draft,
            "is_prerelease": updated.is_prerelease,
            "author_id": updated.author_id,
        });
        let event_payload = serde_json::json!({
            "event": "release.published",
            "release": payload,
        });
        if let Err(e) = crate::webhook::service::trigger_event(
            db,
            updated.repo_id,
            "release.published",
            &event_payload,
        )
        .await
        {
            tracing::warn!("Failed to record release.published event: {e}");
        }
    }
}

/// Delete a release of `repo_id`.
pub async fn delete_release(db: &DatabaseConnection, repo_id: i64, id: i64) -> CoreResult<()> {
    let tx = begin_locked_release(db, repo_id).await?;
    let release = lock_release(&tx, repo_id, id).await?;
    delete_release_in_tx(&tx, id).await?;
    tx.commit().await.context("db: commit release delete")?;
    notify_deleted(db, &release).await;
    Ok(())
}

/// Lock the release row before checking or changing proof-bound data. Proof
/// submission takes the same lock.
pub async fn lock_release(
    tx: &sea_orm::DatabaseTransaction,
    repo_id: i64,
    id: i64,
) -> CoreResult<Release> {
    if !rg_db::ops::release_ops::lock_release(tx, repo_id, id).await? {
        return Err(CoreError::not_found("release not found"));
    }
    release_in_repo(tx, repo_id, id).await
}

pub async fn delete_release_in_tx(tx: &sea_orm::DatabaseTransaction, id: i64) -> CoreResult<()> {
    super::attestation::delete_for_release_conn(tx, id).await?;
    rg_db::ops::release_ops::delete_by_id(tx, id).await?;
    Ok(())
}

pub async fn notify_deleted(db: &DatabaseConnection, release: &Release) {
    let repo_id = release.repo_id;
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
}

pub use super::assets::{delete_asset, read_asset, upload_asset};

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

// ─── Target resolution, tag source and generated notes ───────────────────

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
    resolve_ref_commit(&repo, target).map(|id| id.to_string())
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
    let missing = || CoreError::not_found(format!("tag '{tag}' not found in repository"));
    let name = gix::refs::FullName::try_from(full.as_str()).map_err(|_| missing())?;
    let id = repo
        .try_find_reference(name.as_ref())
        .map_err(|error| CoreError::internal(format!("failed to read tag reference: {error}")))?
        .and_then(|reference| reference.try_id().map(|id| id.detach()))
        .ok_or_else(missing)?;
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
