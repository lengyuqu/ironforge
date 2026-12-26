//! User-facing CI cache management: list and delete the archives runners
//! upload for one repository.
//!
//! Cache archives are addressed by a hash of the cache key. Their files live at
//! `{repo_root}/_ci_cache/{repo_id}/{key_hash}.tar`; the same path and key hash
//! are used by the runner upload/download handlers and internal runner.
//!
//! Every management call requires repository admin (and parse only session/JWT
//! user tokens, never a runner token). Listing reconciles metadata with the
//! archive files: expired rows and rows whose file disappeared are removed, and
//! a size drift is corrected from the file. Deletion verifies repository
//! ownership and the stored path before touching the filesystem, under the
//! per-key lock shared with runner reads/writes.

use super::repo_access::require_admin;
use crate::error::AppError;
use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::{Path as FsPath, PathBuf};
use utoipa::ToSchema;

use rg_db::ops::ci_retention_ops;

#[derive(Debug, Serialize, ToSchema)]
pub struct CacheEntryResponse {
    pub id: i64,
    /// SHA-256 of the cache key in lowercase hex.
    pub key_hash: String,
    pub size: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_accessed_at: chrono::DateTime<chrono::Utc>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct CacheInventoryResponse {
    pub inventory_version: u8,
    pub repo_id: i64,
    pub entries: Vec<CacheInventoryEntry>,
}

#[derive(Serialize, ToSchema)]
pub struct CacheInventoryEntry {
    #[serde(flatten)]
    pub entry: CacheEntryResponse,
    /// Null denotes unknown history, otherwise every observed ref.
    pub refs: Option<Vec<String>>,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum CacheListResponse {
    Entries(Vec<CacheEntryResponse>),
    Inventory(CacheInventoryResponse),
}

#[derive(Default, Deserialize)]
pub struct CacheListQuery {
    #[serde(default)]
    inventory: bool,
    #[serde(rename = "ref")]
    reference: Option<String>,
}

pub(crate) fn cache_root(state: &AppState) -> PathBuf {
    state.repo_root.join("_ci_cache")
}

pub(crate) fn cache_key_hash(key: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(key.as_bytes()))
}

pub(crate) fn cache_archive_path(state: &AppState, repo_id: i64, key_hash: &str) -> PathBuf {
    cache_root(state)
        .join(repo_id.to_string())
        .join(format!("{key_hash}.tar"))
}

fn valid_key_hash(key_hash: &str) -> bool {
    key_hash.len() == 64 && key_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Verify that a row's stored path is exactly the managed archive path for its
/// repository and key hash, then remove the file if it exists. Metadata that
/// points anywhere else is refused without touching the filesystem.
pub(crate) async fn remove_entry_archive(
    state: &AppState,
    repo_id: i64,
    entry: &rg_db::entities::ci_cache_entry::Model,
) -> anyhow::Result<()> {
    if !valid_key_hash(&entry.key_hash) {
        anyhow::bail!("cache metadata carries an invalid key hash");
    }
    let expected = cache_archive_path(state, repo_id, &entry.key_hash);
    if FsPath::new(&entry.file_path) != expected {
        anyhow::bail!("cache metadata path does not match managed cache storage");
    }
    match tokio::fs::remove_file(&expected).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn response(entry: rg_db::entities::ci_cache_entry::Model, size: i64) -> CacheEntryResponse {
    CacheEntryResponse {
        id: entry.id,
        key_hash: entry.key_hash,
        size,
        created_at: entry.created_at,
        last_accessed_at: entry.last_accessed_at,
        expires_at: entry.expires_at,
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/actions/caches",
    tag = "CI/CD",
    params(("owner" = String, Path), ("name" = String, Path), ("inventory" = Option<bool>, Query, description = "Return a complete metadata inventory for bulk deletion")),
    responses(
        (status = 200, description = "Cache entries; inventory=true returns the versioned metadata inventory", body = CacheListResponse),
        (status = 401, body = serde_json::Value),
        (status = 403, body = serde_json::Value),
        (status = 404, body = serde_json::Value),
    ),
)]
pub async fn list(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<CacheListQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let entries = match ci_retention_ops::list_by_repo(&state.db, repo.id).await {
        Ok(entries) => entries,
        Err(error) => return AppError::internal(error).into_response(),
    };
    if query.inventory {
        // Do not reconcile or silently omit rows: deletion validates every
        // archive path independently and reports failures to the caller.
        let mut inventory = Vec::with_capacity(entries.len());
        for entry in entries {
            let refs = match ci_retention_ops::cache_refs(&state.db, entry.id).await {
                Ok(refs) if !refs.is_empty() && !refs.iter().any(String::is_empty) => Some(refs),
                Ok(_) => None,
                Err(error) => return AppError::internal(error).into_response(),
            };
            let size = entry.size;
            inventory.push(CacheInventoryEntry {
                entry: response(entry, size),
                refs,
            });
        }
        return (
            StatusCode::OK,
            Json(CacheInventoryResponse {
                inventory_version: 2,
                repo_id: repo.id,
                entries: inventory,
            }),
        )
            .into_response();
    }
    let mut listed = Vec::new();
    let now = chrono::Utc::now();
    for entry in entries {
        let _guard = ci_retention_ops::lock_cache_key(repo.id, &entry.key_hash).await;
        let current = match ci_retention_ops::find_cache_entry_by_id(&state.db, entry.id).await {
            Ok(Some(current)) if current.repo_id == repo.id => current,
            Ok(_) => continue,
            Err(error) => return AppError::internal(error).into_response(),
        };
        if current.expires_at <= now {
            if remove_entry_archive(&state, repo.id, &current)
                .await
                .is_ok()
            {
                if let Err(error) =
                    ci_retention_ops::delete_cache_entry(&state.db, current.id).await
                {
                    tracing::warn!(cache_id = current.id, %error, "failed to drop expired cache metadata");
                }
            }
            continue;
        }
        if !valid_key_hash(&current.key_hash)
            || FsPath::new(&current.file_path)
                != cache_archive_path(&state, repo.id, &current.key_hash)
        {
            tracing::warn!(
                cache_id = current.id,
                "cache metadata path does not match managed storage; not listing"
            );
            continue;
        }
        let path = cache_archive_path(&state, repo.id, &current.key_hash);
        match tokio::fs::metadata(&path).await {
            Ok(metadata) => {
                let size = metadata.len() as i64;
                if size != current.size {
                    if let Err(error) =
                        ci_retention_ops::update_cache_size(&state.db, current.id, size).await
                    {
                        tracing::warn!(cache_id = current.id, %error, "failed to reconcile cache size");
                    }
                }
                listed.push(response(current, size));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Err(error) =
                    ci_retention_ops::delete_cache_entry(&state.db, current.id).await
                {
                    tracing::warn!(cache_id = current.id, %error, "failed to drop stale cache metadata");
                }
            }
            Err(error) => {
                tracing::warn!(cache_id = current.id, %error, "could not stat cache archive; not listing");
            }
        }
    }
    (StatusCode::OK, Json(listed)).into_response()
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/actions/caches/{cache_id}",
    tag = "CI/CD",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("cache_id" = i64, Path),
    ),
    responses(
        (status = 204),
        (status = 401, body = serde_json::Value),
        (status = 403, body = serde_json::Value),
        (status = 404, body = serde_json::Value),
    ),
)]
pub async fn delete(
    State(state): State<AppState>,
    Path((owner, name, cache_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    delete_impl(state, owner, name, cache_id, headers, None).await
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/actions/caches/{cache_id}/ref-exclusive",
    tag = "CI/CD",
    params(("owner" = String, Path), ("name" = String, Path), ("cache_id" = i64, Path), ("ref" = String, Query)),
    responses((status = 204), (status = 400), (status = 401), (status = 403), (status = 404), (status = 409)),
)]
pub async fn delete_exclusive(
    State(state): State<AppState>,
    Path((owner, name, cache_id)): Path<(String, String, i64)>,
    Query(query): Query<CacheListQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(reference) = query.reference else {
        return AppError::bad_request("ref is required").into_response();
    };
    if !(reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/"))
        || reference.ends_with('/')
        || reference.len() > 255
    {
        return AppError::bad_request("a fully qualified branch or tag ref is required")
            .into_response();
    }
    delete_impl(state, owner, name, cache_id, headers, Some(reference)).await
}

async fn delete_impl(
    state: AppState,
    owner: String,
    name: String,
    cache_id: i64,
    headers: HeaderMap,
    reference: Option<String>,
) -> axum::response::Response {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let entry = match ci_retention_ops::find_cache_entry_by_id(&state.db, cache_id).await {
        Ok(Some(entry)) if entry.repo_id == repo.id => entry,
        Ok(_) => return AppError::not_found("cache entry not found").into_response(),
        Err(error) => return AppError::internal(error).into_response(),
    };
    let _guard = ci_retention_ops::lock_cache_key(repo.id, &entry.key_hash).await;
    let current = match ci_retention_ops::find_cache_entry_by_id(&state.db, cache_id).await {
        Ok(Some(current)) if current.repo_id == repo.id => current,
        Ok(_) => return AppError::not_found("cache entry not found").into_response(),
        Err(error) => return AppError::internal(error).into_response(),
    };
    if let Some(reference) = reference.as_deref() {
        let refs = match ci_retention_ops::cache_refs(&state.db, cache_id).await {
            Ok(refs) => refs,
            Err(error) => return AppError::internal(error).into_response(),
        };
        if refs.len() != 1 || refs[0] != reference {
            return AppError::conflict("cache ref ownership changed, is shared, or is unknown")
                .into_response();
        }
    }
    if let Err(error) = remove_entry_archive(&state, repo.id, &current).await {
        tracing::error!(cache_id, %error, "refused to delete cache entry");
        return AppError::internal(error).into_response();
    }
    match ci_retention_ops::delete_cache_entry(&state.db, current.id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}
