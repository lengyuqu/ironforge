//! Repository autolink management.
//!
//! An autolink maps a short prefix (for example `TN-`) to an external URL
//! template (`https://tracker.example/{number}`). The configuration lives in a
//! JSON document inside the repository's bare directory so it moves and is
//! backed up with the repository itself; it is not part of Git object storage
//! and does not alter link parsing anywhere in existing content.
//!
//! Routes:
//! - `GET    /api/v1/repos/{owner}/{name}/autolinks`
//! - `POST   /api/v1/repos/{owner}/{name}/autolinks`
//! - `GET    /api/v1/repos/{owner}/{name}/autolinks/{id}`
//! - `PATCH  /api/v1/repos/{owner}/{name}/autolinks/{id}`
//! - `DELETE /api/v1/repos/{owner}/{name}/autolinks/{id}`

use std::path::{Path, PathBuf};

use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::ToSchema;

use super::repo_content::{dry_run_requested, existing_repo_path, validate_owner_repo};
use crate::api::repo_access::{require_admin, require_read};
use crate::error::AppError;
use crate::AppState;

/// Name of the configuration file inside the bare repository directory.
const AUTOLINK_FILE: &str = "ironforge-autolinks.json";
const MAX_AUTOLINKS: usize = 50;
const MAX_PREFIX_LEN: usize = 50;
const MAX_TEMPLATE_LEN: usize = 2048;
/// Placeholder replaced with the matched number when opening the link.
pub(crate) const URL_PLACEHOLDER: &str = "{number}";

static AUTOLINK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One configured autolink rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Autolink {
    pub id: i64,
    pub key_prefix: String,
    pub url_template: String,
    #[serde(default)]
    pub is_alphanumeric: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AutolinkStore {
    #[serde(default)]
    next_id: i64,
    #[serde(default)]
    autolinks: Vec<Autolink>,
}

fn store_path(repo_path: &Path) -> PathBuf {
    repo_path.join(AUTOLINK_FILE)
}

fn read_store(repo_path: &Path) -> Result<AutolinkStore, AppError> {
    let path = store_path(repo_path);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AutolinkStore {
                next_id: 1,
                autolinks: Vec::new(),
            });
        }
        Err(error) => {
            return Err(AppError::internal(format!(
                "failed to read autolink settings: {error}"
            )));
        }
    };
    let mut store: AutolinkStore = serde_json::from_slice(&bytes).map_err(|error| {
        // Never silently replace a damaged config with an empty one.
        AppError::internal(format!("autolink settings are unreadable: {error}"))
    })?;
    let highest = store
        .autolinks
        .iter()
        .map(|rule| rule.id)
        .max()
        .unwrap_or(0);
    store.next_id = store.next_id.max(highest + 1).max(1);
    Ok(store)
}

fn write_store(repo_path: &Path, store: &AutolinkStore) -> Result<(), AppError> {
    let path = store_path(repo_path);
    let bytes = serde_json::to_vec_pretty(store)
        .map_err(|error| AppError::internal(format!("failed to encode autolinks: {error}")))?;
    // Write to a unique sibling then rename so a crash never leaves a
    // half-written configuration file behind.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temp = repo_path.join(format!(
        ".{AUTOLINK_FILE}.{}.{nonce}.tmp",
        std::process::id()
    ));
    std::fs::write(&temp, &bytes).map_err(|error| {
        AppError::internal(format!("failed to write autolink settings: {error}"))
    })?;
    if let Err(error) = std::fs::rename(&temp, &path) {
        let _ = std::fs::remove_file(&temp);
        return Err(AppError::internal(format!(
            "failed to replace autolink settings: {error}"
        )));
    }
    Ok(())
}

/// Validate and trim an autolink prefix.
pub(crate) fn validate_prefix(prefix: &str) -> Result<String, AppError> {
    let prefix = prefix.trim();
    if prefix.is_empty() || prefix.len() > MAX_PREFIX_LEN {
        return Err(AppError::bad_request(
            "key_prefix must be 1-50 characters long",
        ));
    }
    if !prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(AppError::bad_request(
            "key_prefix may contain only ASCII letters, digits, '-' or '_'",
        ));
    }
    if !prefix
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        return Err(AppError::bad_request(
            "key_prefix must start with an ASCII letter or digit",
        ));
    }
    Ok(prefix.to_string())
}

/// Accept only an absolute http(s) template with a `{number}` placeholder and
/// no embedded credentials, whitespace or non-placeholder braces.
pub(crate) fn validate_template(template: &str) -> Result<String, AppError> {
    let template = template.trim();
    if template.is_empty() || template.len() > MAX_TEMPLATE_LEN {
        return Err(AppError::bad_request(
            "url_template must be 1-2048 characters long",
        ));
    }
    if template
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(AppError::bad_request(
            "url_template must not contain whitespace or control characters",
        ));
    }
    if template.contains(['<', '>', '"', '\'', '\\']) {
        return Err(AppError::bad_request(
            "url_template contains characters not allowed in a URL template",
        ));
    }
    if !template.contains(URL_PLACEHOLDER) {
        return Err(AppError::bad_request(
            "url_template must contain the {number} placeholder",
        ));
    }
    let sample = template.replace(URL_PLACEHOLDER, "123");
    if sample.contains(['{', '}']) {
        return Err(AppError::bad_request(
            "url_template may only use the {number} placeholder",
        ));
    }
    let rest = sample
        .strip_prefix("https://")
        .or_else(|| sample.strip_prefix("http://"))
        .ok_or_else(|| {
            AppError::bad_request("url_template must be an absolute http:// or https:// URL")
        })?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err(AppError::bad_request("url_template must include a host"));
    }
    if authority.contains('@') {
        return Err(AppError::bad_request(
            "url_template must not contain credentials or a user component",
        ));
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        // IPv6 literal: [addr] or [addr]:port
        rest.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return Err(AppError::bad_request("url_template host is invalid"));
    }
    Ok(template.to_string())
}

fn duplicate_prefix(store: &AutolinkStore, prefix: &str, except: Option<i64>) -> bool {
    store
        .autolinks
        .iter()
        .any(|rule| Some(rule.id) != except && rule.key_prefix.eq_ignore_ascii_case(prefix))
}

fn repo_dir(state: &AppState, owner: &str, name: &str) -> Result<PathBuf, AppError> {
    validate_owner_repo(owner, name)?;
    existing_repo_path(state, owner, name)
}

async fn load_for_read(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<Vec<Autolink>, AppError> {
    require_read(state, headers, owner, name)
        .await
        .map(|_| ())?;
    let dir = repo_dir(state, owner, name)?;
    let store = tokio::task::spawn_blocking(move || {
        let _guard = AUTOLINK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        read_store(&dir)
    })
    .await
    .map_err(|error| AppError::internal(format!("autolink task failed: {error}")))??;
    Ok(store.autolinks)
}

async fn admin_dir(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<PathBuf, AppError> {
    let (repo, _) = require_admin(state, headers, owner, name).await?;
    if repo.archived {
        return Err(AppError::forbidden(
            "repository is archived; unarchive it before changing settings",
        ));
    }
    repo_dir(state, owner, name)
}

/// Request body for creating an autolink.
#[derive(Deserialize, ToSchema)]
pub struct CreateAutolinkRequest {
    pub key_prefix: String,
    pub url_template: String,
    #[serde(default)]
    pub is_alphanumeric: Option<bool>,
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// Request body for updating an autolink. Unset fields keep their value.
#[derive(Deserialize, ToSchema)]
pub struct UpdateAutolinkRequest {
    #[serde(default)]
    pub key_prefix: Option<String>,
    #[serde(default)]
    pub url_template: Option<String>,
    #[serde(default)]
    pub is_alphanumeric: Option<bool>,
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Deserialize)]
pub struct DeleteAutolinkQuery {
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/autolinks",
    tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses(
        (status = 200, description = "Autolink rules", body = Vec<Autolink>),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Repository not found"),
    )
)]
pub async fn list_autolinks(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((owner, name)): AxumPath<(String, String)>,
) -> Result<Json<Vec<Autolink>>, AppError> {
    Ok(Json(load_for_read(&state, &headers, &owner, &name).await?))
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/autolinks/{id}",
    tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = i64, Path)),
    responses(
        (status = 200, description = "Autolink rule", body = Autolink),
        (status = 404, description = "Autolink not found"),
    )
)]
pub async fn get_autolink(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((owner, name, id)): AxumPath<(String, String, i64)>,
) -> Result<Json<Autolink>, AppError> {
    let rules = load_for_read(&state, &headers, &owner, &name).await?;
    rules
        .into_iter()
        .find(|rule| rule.id == id)
        .map(Json)
        .ok_or_else(|| AppError::not_found("autolink not found"))
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/autolinks",
    tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = CreateAutolinkRequest,
    responses(
        (status = 201, description = "Autolink created", body = Autolink),
        (status = 200, description = "Dry-run preview"),
        (status = 400, description = "Invalid input"),
        (status = 403, description = "Repository admin required"),
        (status = 409, description = "Prefix already in use"),
    )
)]
pub async fn create_autolink(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((owner, name)): AxumPath<(String, String)>,
    Json(body): Json<CreateAutolinkRequest>,
) -> Result<impl IntoResponse, AppError> {
    let prefix = validate_prefix(&body.key_prefix)?;
    let template = validate_template(&body.url_template)?;
    let dry_run = dry_run_requested(&headers, body.dry_run);
    let dir = admin_dir(&state, &headers, &owner, &name).await?;
    let result = tokio::task::spawn_blocking(move || -> Result<(bool, Value), AppError> {
        let _guard = AUTOLINK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut store = read_store(&dir)?;
        if duplicate_prefix(&store, &prefix, None) {
            return Err(AppError::conflict(
                "an autolink with this key prefix already exists",
            ));
        }
        if store.autolinks.len() >= MAX_AUTOLINKS {
            return Err(AppError::bad_request(format!(
                "a repository may have at most {MAX_AUTOLINKS} autolinks"
            )));
        }
        let candidate = Autolink {
            id: if dry_run { 0 } else { store.next_id },
            key_prefix: prefix,
            url_template: template,
            is_alphanumeric: body.is_alphanumeric.unwrap_or(false),
        };
        if dry_run {
            return Ok((true, json!({ "dry_run": true, "would_create": candidate })));
        }
        store.next_id += 1;
        store.autolinks.push(candidate.clone());
        write_store(&dir, &store)?;
        Ok((false, json!(candidate)))
    })
    .await
    .map_err(|error| AppError::internal(format!("autolink task failed: {error}")))??;
    let status = if result.0 {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(result.1)))
}

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/autolinks/{id}",
    tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = i64, Path)),
    request_body = UpdateAutolinkRequest,
    responses(
        (status = 200, description = "Autolink updated or previewed", body = Autolink),
        (status = 400, description = "Invalid input"),
        (status = 404, description = "Autolink not found"),
        (status = 409, description = "Prefix already in use"),
    )
)]
pub async fn update_autolink(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((owner, name, id)): AxumPath<(String, String, i64)>,
    Json(body): Json<UpdateAutolinkRequest>,
) -> Result<Json<Value>, AppError> {
    if body.key_prefix.is_none() && body.url_template.is_none() && body.is_alphanumeric.is_none() {
        return Err(AppError::bad_request(
            "provide at least one field to change",
        ));
    }
    let prefix = body
        .key_prefix
        .as_deref()
        .map(validate_prefix)
        .transpose()?;
    let template = body
        .url_template
        .as_deref()
        .map(validate_template)
        .transpose()?;
    let dry_run = dry_run_requested(&headers, body.dry_run);
    let dir = admin_dir(&state, &headers, &owner, &name).await?;
    let value = tokio::task::spawn_blocking(move || -> Result<Value, AppError> {
        let _guard = AUTOLINK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut store = read_store(&dir)?;
        let Some(index) = store.autolinks.iter().position(|rule| rule.id == id) else {
            return Err(AppError::not_found("autolink not found"));
        };
        let mut updated = store.autolinks[index].clone();
        if let Some(prefix) = prefix {
            if duplicate_prefix(&store, &prefix, Some(id)) {
                return Err(AppError::conflict(
                    "an autolink with this key prefix already exists",
                ));
            }
            updated.key_prefix = prefix;
        }
        if let Some(template) = template {
            updated.url_template = template;
        }
        if let Some(is_alphanumeric) = body.is_alphanumeric {
            updated.is_alphanumeric = is_alphanumeric;
        }
        if dry_run {
            return Ok(json!({ "dry_run": true, "would_update": updated }));
        }
        store.autolinks[index] = updated.clone();
        write_store(&dir, &store)?;
        Ok(json!(updated))
    })
    .await
    .map_err(|error| AppError::internal(format!("autolink task failed: {error}")))??;
    Ok(Json(value))
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/autolinks/{id}",
    tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = i64, Path), ("dry_run" = Option<bool>, Query)),
    responses(
        (status = 200, description = "Autolink deleted or previewed", body = serde_json::Value),
        (status = 404, description = "Autolink not found"),
    )
)]
pub async fn delete_autolink(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((owner, name, id)): AxumPath<(String, String, i64)>,
    Query(query): Query<DeleteAutolinkQuery>,
) -> Result<Json<Value>, AppError> {
    let dry_run = dry_run_requested(&headers, query.dry_run);
    let dir = admin_dir(&state, &headers, &owner, &name).await?;
    let value = tokio::task::spawn_blocking(move || -> Result<Value, AppError> {
        let _guard = AUTOLINK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut store = read_store(&dir)?;
        let Some(index) = store.autolinks.iter().position(|rule| rule.id == id) else {
            return Err(AppError::not_found("autolink not found"));
        };
        if dry_run {
            let rule = &store.autolinks[index];
            return Ok(json!({ "dry_run": true, "would_delete": rule }));
        }
        let removed = store.autolinks.remove(index);
        write_store(&dir, &store)?;
        Ok(json!({ "id": removed.id, "deleted": true }))
    })
    .await
    .map_err(|error| AppError::internal(format!("autolink task failed: {error}")))??;
    Ok(Json(value))
}
