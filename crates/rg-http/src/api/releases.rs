//! Release REST API.
//!
//! GET    /api/v1/repos/:owner/:name/releases                      — list releases
//! POST   /api/v1/repos/:owner/:name/releases                      — create release
//! GET    /api/v1/repos/:owner/:name/releases/:id                 — get release
//! PATCH  /api/v1/repos/:owner/:name/releases/:id                 — update release
//! DELETE /api/v1/repos/:owner/:name/releases/:id                 — delete release
//! GET    /api/v1/repos/:owner/:name/releases/:release_id/assets   — list assets
//! POST   /api/v1/repos/:owner/:name/releases/:release_id/assets   — upload asset
//! PUT    /api/v1/repos/:owner/:name/releases/:release_id/assets   — replace by expected id
//! GET    /api/v1/repos/:owner/:name/releases/assets/:asset_id     — get or verify asset
//! GET    /api/v1/repos/:owner/:name/releases/assets/:asset_id/download — download asset
//! DELETE /api/v1/repos/:owner/:name/releases/assets/:asset_id     — delete asset

use axum::body::Body;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use utoipa::ToSchema;

use crate::api::auth::extract_claims;
use crate::error::AppError;
use crate::pagination::{PaginatedResponse, PaginationParams};
use crate::AppState;

/// Request body for creating a release.
#[derive(Deserialize, ToSchema)]
pub struct CreateReleaseRequest {
    pub tag_name: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_commitish: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_prerelease: Option<bool>,
    /// Make this the explicit default stable release of the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_latest: Option<bool>,
}

/// Request body for updating a release.
#[derive(Deserialize, ToSchema)]
pub struct UpdateReleaseRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_prerelease: Option<bool>,
    /// Explicit default stable choice: true pins, false clears (falls back to
    /// automatic newest-stable selection), omitted leaves it unchanged unless
    /// the release becomes a draft or pre-release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_latest: Option<bool>,
}

#[derive(serde::Serialize)]
struct ReleasePage {
    #[serde(flatten)]
    page: PaginatedResponse<rg_db::entities::release::Model>,
    effective_latest_id: Option<i64>,
}

/// List releases. The response includes effective_latest_id across all pages,
/// or null if no published stable release exists. Each row's is_latest flag
/// records explicit selection only.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_releases(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(params): Query<PaginationParams>,
) -> impl IntoResponse {
    let pagination = params.clamp();
    let offset = pagination.offset();
    let limit = pagination.limit();

    let repo = match super::repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    let effective_latest_id =
        match rg_db::ops::release_ops::effective_latest_id(&state.db, repo.id).await {
            Ok(id) => id,
            Err(error) => {
                return AppError::from(rg_core::error::CoreError::from(error)).into_response()
            }
        };
    match rg_core::release::service::list_releases(&state.db, repo.id, offset, limit).await {
        Ok((releases, total)) => (
            StatusCode::OK,
            Json(ReleasePage {
                page: PaginatedResponse::new(releases, &pagination, total as u64),
                effective_latest_id,
            }),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// POST /api/v1/repos/:owner/:name/releases
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/releases",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn create_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<CreateReleaseRequest>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };

    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,

        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response();
        }
    };

    // Find repo
    let repo = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &name).await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return AppError::not_found("repository not found").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    };

    // Check write permission
    match rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id)).await {
        Ok(true) => {}
        Ok(false) => {
            return AppError::forbidden("permission denied").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    }

    // H-02: Validate owner/name before constructing repository path
    if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
        return AppError::bad_request(e.to_string()).into_response();
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&name) {
        return AppError::bad_request(e.to_string()).into_response();
    }

    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, name));
    let _ref_order = rg_git::ref_updates::RefUpdateGuard::acquire(&repo_path).await;
    use rg_core::release::service::TargetKind;
    let (target, kind) = match body.target_commitish.as_deref() {
        Some(target) => (target, TargetKind::Explicit),
        None => (repo.default_branch.as_str(), TargetKind::DefaultBranch),
    };

    match rg_core::release::service::create_release_with_target(
        &state.db,
        repo.id,
        user_id,
        &body.tag_name,
        &body.title,
        body.body.as_deref(),
        target,
        body.is_draft.unwrap_or(false),
        body.is_prerelease.unwrap_or(false),
        &repo_path,
        kind,
        body.is_latest.unwrap_or(false),
    )
    .await
    {
        Ok(release) => (StatusCode::CREATED, Json(serde_json::json!(release))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/git/tags/:tag
///
/// Tag source facts used by release verification and `--notes-from-tag`:
/// the peeled commit, whether the tag is annotated, and its note text.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/git/tags/{tag}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("tag" = String, Path, description = "tag name"),
    ),
    responses(
        (status = 200, description = "Tag source", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Tag not found", body = serde_json::Value),
    ),
)]
pub async fn get_tag_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, tag)): Path<(String, String, String)>,
) -> impl IntoResponse {
    if let Err(e) = super::repo_access::require_read(&state, &headers, &owner, &name).await {
        return e.into_response();
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
        return AppError::bad_request(e.to_string()).into_response();
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&name) {
        return AppError::bad_request(e.to_string()).into_response();
    }
    let repo_path = state.repo_root.join(format!("{owner}/{name}.git"));
    match rg_core::release::service::tag_source(&repo_path, &tag) {
        Ok(value) => (StatusCode::OK, Json(value)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/releases/:id
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/{id}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let repo = match super::repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    match rg_core::release::service::get_release(&state.db, repo.id, id).await {
        Ok(release) => (StatusCode::OK, Json(serde_json::json!(release))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
pub struct ReleaseByTagQuery {
    #[serde(default)]
    published_only: bool,
}

/// GET /api/v1/repos/:owner/:name/releases/tags/{tag}
///
/// Clients need a by-tag lookup that does not page through every release
/// (the client design doc listed this as an upstream need).
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/tags/{tag}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("tag" = String, Path, description = "release tag"),
        ("published_only" = Option<bool>, Query, description = "Resolve only published releases"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
    ),
)]
pub async fn get_release_by_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, tag)): Path<(String, String, String)>,
    Query(query): Query<ReleaseByTagQuery>,
) -> impl IntoResponse {
    let repo = match super::repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    match rg_db::ops::release_ops::find_by_repo_and_tag(&state.db, repo.id, &tag).await {
        Ok(Some(release)) if !query.published_only || !release.is_draft => {
            (StatusCode::OK, Json(serde_json::json!(release))).into_response()
        }
        Ok(_) => AppError::not_found(format!("release with tag '{tag}' not found")).into_response(),
        Err(e) => {
            tracing::error!(%e, "handler error");
            AppError::from(e).into_response()
        }
    }
}

/// PATCH /api/v1/repos/:owner/:name/releases/:id
#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/releases/{id}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn update_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
    Json(body): Json<UpdateReleaseRequest>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };

    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,

        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response();
        }
    };

    // Check write permission
    match rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id)).await {
        Ok(true) => {}
        Ok(false) => {
            return AppError::forbidden("permission denied").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    }
    let repo = match super::repo_access::resolve_repo(&state, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    match rg_core::release::service::update_release(
        &state.db,
        repo.id,
        id,
        body.title.as_deref(),
        body.body.as_deref(),
        body.is_draft,
        body.is_prerelease,
        body.is_latest,
    )
    .await
    {
        Ok(release) => (StatusCode::OK, Json(serde_json::json!(release))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// DELETE /api/v1/repos/:owner/:name/releases/:id
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/releases/{id}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn delete_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };

    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,

        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response();
        }
    };

    // Check write permission
    match rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id)).await {
        Ok(true) => {}
        Ok(false) => {
            return AppError::forbidden("permission denied").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    }
    let repo = match super::repo_access::resolve_repo(&state, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    match rg_core::release::service::delete_release(&state.db, repo.id, id).await {
        Ok(()) => (
            StatusCode::NO_CONTENT,
            Json(serde_json::json!({ "deleted": true })),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Request body for generating release notes (read-only preview).
#[derive(Deserialize, ToSchema)]
pub struct GenerateNotesBody {
    pub tag_name: String,
    #[serde(default)]
    pub target_commitish: Option<String>,
    #[serde(default)]
    pub previous_tag_name: Option<String>,
}

/// POST /api/v1/repos/:owner/:name/releases/generate-notes
///
/// Generates release notes for `previous..target` without writing anything.
/// With no previous release the whole history reachable from the target is
/// listed. Drafts are never used as the previous release; an explicit
/// `previous_tag_name` must name an existing tag.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/releases/generate-notes",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Generated release notes", body = serde_json::Value),
        (status = 400, description = "Invalid target or tag", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required", body = serde_json::Value),
        (status = 404, description = "Repository or tag not found", body = serde_json::Value),
    ),
)]
pub async fn generate_release_notes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<GenerateNotesBody>,
) -> impl IntoResponse {
    let (repo, _user) =
        match super::repo_access::require_write(&state, &headers, &owner, &name).await {
            Ok(pair) => pair,
            Err(error) => return error.into_response(),
        };
    if let Err(error) = rg_core::platform::validate_repo_path(&owner) {
        return AppError::bad_request(error.to_string()).into_response();
    }
    if let Err(error) = rg_core::platform::validate_repo_path(&name) {
        return AppError::bad_request(error.to_string()).into_response();
    }
    if body.tag_name.trim().is_empty() {
        return AppError::bad_request("tag_name cannot be empty").into_response();
    }
    let repo_path = state.repo_root.join(format!("{owner}/{name}.git"));
    let request = rg_core::release::notes::GenerateNotesRequest {
        repo_id: repo.id,
        repo_path: &repo_path,
        tag_name: &body.tag_name,
        target_commitish: body.target_commitish.as_deref(),
        default_branch: &repo.default_branch,
        previous_tag_name: body.previous_tag_name.as_deref(),
    };
    match rg_core::release::notes::generate_notes(&state.db, request).await {
        Ok(notes) => (StatusCode::OK, Json(serde_json::json!(notes))).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

// ─── Release Assets ────────────────────────────────────────────────────────

/// GET /api/v1/repos/:owner/:name/releases/:release_id/assets
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/{release_id}/assets",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("release_id" = i64, Path, description = "release_id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_assets(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, release_id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let repo = match super::repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    match rg_core::release::service::list_assets(&state.db, repo.id, release_id).await {
        Ok(assets) => (StatusCode::OK, Json(serde_json::json!(assets))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// POST /api/v1/repos/:owner/:name/releases/:release_id/assets
///
/// Upload a release asset. The request body is the raw file content.
/// Required headers:
///   - `Content-Disposition`: `attachment; filename*=UTF-8''...`
///   - `Content-Type`: MIME type of the file (used as asset content_type)
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/releases/{release_id}/assets",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("release_id" = i64, Path, description = "release_id"),
    ),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 409, description = "Name already used for different content or ambiguous"),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn upload_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, release_id)): Path<(String, String, i64)>,
    body: Body,
) -> impl IntoResponse {
    write_asset(state, headers, owner, name, release_id, body, None).await
}

/// Create or atomically replace an asset. Using PUT instead of a POST option
/// prevents old servers from silently appending a duplicate.
#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/releases/{release_id}/assets",
    tag = "Releases",
    params(
        ("owner" = String, Path),("name" = String, Path),("release_id" = i64, Path),
        ("x-expected-asset-id" = i64, Header, description = "Existing asset id, or zero to require absence"),
    ),
    responses(
        (status = 201, description = "Stored asset", body = serde_json::Value),
        (status = 400, description = "Invalid asset or missing expected id"),
        (status = 403, description = "Write access required"),
        (status = 409, description = "Stale or ambiguous asset"),
    )
)]
pub async fn replace_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, release_id)): Path<(String, String, i64)>,
    body: Body,
) -> impl IntoResponse {
    let Some(id) = headers
        .get("x-expected-asset-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|id| *id >= 0)
    else {
        return AppError::bad_request("x-expected-asset-id must be a nonnegative integer")
            .into_response();
    };
    write_asset(state, headers, owner, name, release_id, body, Some(id)).await
}

async fn write_asset(
    state: AppState,
    headers: HeaderMap,
    owner: String,
    name: String,
    release_id: i64,
    body: Body,
    expected: Option<i64>,
) -> axum::response::Response {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };

    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,

        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response();
        }
    };

    // Check write permission
    match rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id)).await {
        Ok(true) => {}
        Ok(false) => {
            return AppError::forbidden("permission denied").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    }
    let repo = match super::repo_access::resolve_repo(&state, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    let filename = headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_filename_from_disposition)
        .or_else(|| {
            headers
                .get("x-asset-filename")
                .and_then(|v| v.to_str().ok())
                .map(String::from)
        });

    let filename = match filename {
        Some(f) if !f.is_empty() => f,
        _ => {
            return AppError::bad_request("missing required asset filename").into_response();
        }
    };

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();

    // Collect body bytes
    let bytes = match axum::body::to_bytes(body, 512 * 1024 * 1024).await {
        // 512 MB max
        Ok(b) => b,
        Err(e) => {
            tracing::debug!(error = %e, "failed to read release asset upload body");
            return AppError::bad_request("failed to read request body").into_response();
        }
    };

    let size = bytes.len() as i64;

    match rg_core::release::service::upload_asset(
        &state.db,
        repo.id,
        release_id,
        state.blob_storage.as_ref(),
        &state.repo_root,
        &owner,
        &name,
        &filename,
        size,
        &content_type,
        user_id,
        &bytes,
        expected,
    )
    .await
    {
        Ok(asset) => (StatusCode::CREATED, Json(serde_json::json!(asset))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

fn parse_filename_from_disposition(disposition: &str) -> Option<String> {
    for part in disposition.split(';') {
        let part = part.trim();
        if let Some(val) = part.strip_prefix("filename*=") {
            if let Some(idx) = val.find("''") {
                let encoded = &val[idx + 2..];
                if let Ok(decoded) = percent_decode(encoded) {
                    return Some(decoded);
                }
            }
        }
        if let Some(val) = part.strip_prefix("filename=") {
            return Some(val.trim_matches('"').to_string());
        }
    }
    None
}

fn percent_decode(s: &str) -> Result<String, ()> {
    let mut result = Vec::with_capacity(s.len());
    let mut chars = s.bytes();
    while let Some(b) = chars.next() {
        if b == b'%' {
            let hi = chars.next().ok_or(())?;
            let lo = chars.next().ok_or(())?;
            let hi = hex_val(hi)?;
            let lo = hex_val(lo)?;
            result.push((hi << 4) | lo);
        } else {
            result.push(b);
        }
    }
    String::from_utf8(result).map_err(|_| ())
}

fn hex_val(b: u8) -> Result<u8, ()> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(()),
    }
}

#[derive(Deserialize)]
pub struct AssetQuery {
    #[serde(default)]
    pub verify: bool,
}

/// GET /api/v1/repos/:owner/:name/releases/assets/:asset_id
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/assets/{asset_id}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("asset_id" = i64, Path, description = "asset_id"),
        ("verify" = Option<bool>, Query, description = "Read and hash stored bytes without counting a download"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AssetQuery>,
    Path((owner, name, asset_id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let repo = match super::repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    if query.verify {
        use sha2::{Digest, Sha256};
        return match rg_core::release::service::read_asset(
            &state.db,
            repo.id,
            asset_id,
            state.blob_storage.as_ref(),
            &state.repo_root,
            &owner,
            &name,
            false,
        )
        .await
        {
            Ok((asset, bytes)) => Json(serde_json::json!({
                "id": asset.id,
                "release_id": asset.release_id,
                "filename": asset.filename,
                "content_size": bytes.len(),
                "content_sha256": hex::encode(Sha256::digest(&bytes)),
            }))
            .into_response(),
            Err(e) => AppError::from(e).into_response(),
        };
    }

    match rg_core::release::service::get_asset(&state.db, repo.id, asset_id).await {
        Ok(asset) => (StatusCode::OK, Json(serde_json::json!(asset))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/releases/assets/:asset_id/download
///
/// Downloads the release asset file and increments the download count.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/assets/{asset_id}/download",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("asset_id" = i64, Path, description = "asset_id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn download_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, asset_id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    // Verify repo exists
    let repo = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &name).await
    {
        Ok(Some(repo)) => repo,
        Ok(None) => {
            return AppError::not_found("repository not found").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    };

    let actor_id = crate::api::auth::extract_user_id(&headers, &state.jwt_secret);
    match rg_core::repo::service::can_read_repo(&state.db, &repo, actor_id).await {
        Ok(true) => {}
        Ok(false) if repo.is_private && actor_id.is_none() => {
            return AppError::unauthorized("authentication required").into_response();
        }
        Ok(false) => {
            return AppError::forbidden("access denied").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    }

    match rg_core::release::service::read_asset(
        &state.db,
        repo.id,
        asset_id,
        state.blob_storage.as_ref(),
        &state.repo_root,
        &owner,
        &name,
        true,
    )
    .await
    {
        Ok((asset, data)) => {
            let content_disposition = format!("attachment; filename=\"{}\"", asset.filename);
            let content_length = asset.size.to_string();
            let mut response = (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, asset.content_type.as_str()),
                    (header::CONTENT_DISPOSITION, content_disposition.as_str()),
                    (header::CONTENT_LENGTH, content_length.as_str()),
                ],
                data,
            )
                .into_response();

            // Integrity digest: lets a client verify that the bytes it
            // received match what was uploaded. Absent on assets stored before
            // digests were recorded — that means "unverifiable", not "corrupt".
            if let Some(sha256) = asset.sha256.as_deref() {
                if let Ok(value) = axum::http::HeaderValue::from_str(sha256) {
                    response.headers_mut().insert(
                        axum::http::HeaderName::from_static("x-checksum-sha256"),
                        value,
                    );
                }
            }

            response
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// DELETE /api/v1/repos/:owner/:name/releases/assets/:asset_id
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/releases/assets/{asset_id}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("asset_id" = i64, Path, description = "asset_id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn delete_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, asset_id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };

    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,

        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response();
        }
    };

    // Check write permission
    match rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id)).await {
        Ok(true) => {}
        Ok(false) => {
            return AppError::forbidden("permission denied").into_response();
        }
        Err(e) => {
            return AppError::from(e).into_response();
        }
    }
    let repo = match super::repo_access::resolve_repo(&state, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    match rg_core::release::service::delete_asset(
        &state.db,
        repo.id,
        asset_id,
        state.blob_storage.as_ref(),
        &state.repo_root,
        &owner,
        &name,
    )
    .await
    {
        Ok(()) => (
            StatusCode::NO_CONTENT,
            Json(serde_json::json!({ "deleted": true })),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// ─── Detached publisher attestations ───────────────────────────────────

/// Request body for submitting a detached Ed25519 signature over a manifest.
#[derive(Deserialize, ToSchema)]
pub struct SubmitAttestationRequest {
    /// Version 1 manifest exported by `ifg release manifest` (or built by an
    /// external tool following the documented schema).
    pub manifest: serde_json::Value,
    /// Only `ed25519` is supported.
    pub algorithm: String,
    /// Standard base64 of the raw 32-byte Ed25519 public key.
    pub public_key: String,
    /// Standard base64 of the 64-byte signature over the exact signing bytes.
    pub signature: String,
}

/// GET /api/v1/repos/:owner/:name/releases/:release_id/attestations
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/{release_id}/attestations",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("release_id" = i64, Path, description = "release_id"),
    ),
    responses(
        (status = 200, description = "Stored attestations with a current-manifest hint", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "Release not found", body = serde_json::Value),
    ),
)]
pub async fn list_attestations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, release_id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let repo = match super::repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    match rg_core::release::attestation::list_attestations(&state.db, repo.id, release_id).await {
        Ok(value) => (StatusCode::OK, Json(value)).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

/// POST /api/v1/repos/:owner/:name/releases/:release_id/attestations
///
/// Stores a detached publisher signature. The server verifies the signature
/// and that the manifest still matches the release and its assets, but it does
/// not decide publisher trust: clients verify against their own trusted keys.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/releases/{release_id}/attestations",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("release_id" = i64, Path, description = "release_id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Attestation stored", body = serde_json::Value),
        (status = 200, description = "Identical attestation already stored", body = serde_json::Value),
        (status = 400, description = "Malformed manifest, key or signature", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required", body = serde_json::Value),
        (status = 404, description = "Release not found", body = serde_json::Value),
        (status = 409, description = "Manifest no longer matches the release or conflicting signature", body = serde_json::Value),
    ),
)]
pub async fn submit_attestation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, release_id)): Path<(String, String, i64)>,
    Json(body): Json<SubmitAttestationRequest>,
) -> impl IntoResponse {
    let (repo, user_id) =
        match super::repo_access::require_write(&state, &headers, &owner, &name).await {
            Ok(pair) => pair,
            Err(error) => return error.into_response(),
        };
    let request = rg_core::release::attestation::SubmitAttestation {
        manifest: body.manifest,
        algorithm: body.algorithm,
        public_key: body.public_key,
        signature: body.signature,
    };
    match rg_core::release::attestation::submit_attestation(
        &state.db, repo.id, release_id, user_id, request,
    )
    .await
    {
        Ok((value, created)) => {
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (status, Json(value)).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}
