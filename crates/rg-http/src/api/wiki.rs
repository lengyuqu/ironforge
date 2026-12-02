//! Wiki REST API endpoints.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::api::repo_access::{require_read, require_write};
use crate::error::AppError;
use crate::pagination::{PaginatedResponse, PaginationParams};
use crate::AppState;

// ── Request / Response types ──────────────────────────────────────────────

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateWikiPageRequest {
    pub title: String,
    pub content: String,
    pub message: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateWikiPageRequest {
    /// Opaque version returned by the most recent page read.
    pub expected_version: String,
    pub content: String,
    pub message: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct WikiPageResponse {
    pub id: i64,
    /// Opaque version to send with a subsequent update.
    pub version: String,
    pub title: String,
    pub content: String,
    pub message: Option<String>,
    pub author_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize)]
pub struct WikiPageSummary {
    pub id: i64,
    pub title: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct WikiHistoryQuery {
    #[serde(default)]
    summary: bool,
    #[serde(flatten)]
    pagination: PaginationParams,
}

fn page_to_response(p: &rg_db::entities::wiki_page::Model, version: String) -> WikiPageResponse {
    WikiPageResponse {
        id: p.id,
        version,
        title: p.title.clone(),
        content: p.content.clone(),
        message: p.message.clone(),
        author_id: p.author_id,
        created_at: p.created_at.to_rfc3339(),
        updated_at: p.updated_at.to_rfc3339(),
    }
}

fn page_to_summary(p: &rg_db::entities::wiki_page::Model) -> WikiPageSummary {
    WikiPageSummary {
        id: p.id,
        title: p.title.clone(),
        updated_at: p.updated_at.to_rfc3339(),
    }
}

// ── Handlers ──────────────────────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/wiki",
    tag = "Wiki",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_pages(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo = match require_read(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    match rg_core::wiki::service::list_pages(&state.db, repo.id).await {
        Ok(pages) => {
            let summaries: Vec<WikiPageSummary> = pages.iter().map(page_to_summary).collect();
            (StatusCode::OK, Json(serde_json::json!(summaries))).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/wiki/{title}",
    tag = "Wiki",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("title" = String, Path, description = "title"),
    ),
    responses(
        (status = 200, description = "Success", body = WikiPageResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Page changed during read; retry", body = crate::error::ErrorResponse),
    ),
)]
pub async fn get_page(
    State(state): State<AppState>,
    Path((owner, repo, title)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo = match require_read(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    match rg_core::wiki::service::get_page_with_version(&state.db, repo.id, &title).await {
        Ok(Some((page, version))) => (
            StatusCode::OK,
            Json(serde_json::json!(page_to_response(&page, version))),
        )
            .into_response(),
        Ok(None) => AppError::not_found("page not found").into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/wiki",
    tag = "Wiki",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = CreateWikiPageRequest),
    responses(
        (status = 201, description = "Created", body = WikiPageResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 409, description = "Page already exists", body = crate::error::ErrorResponse),
        (status = 415, description = "Expected application/json content type"),
        (status = 422, description = "Missing or malformed request fields"),
    ),
)]
pub async fn create_page(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<CreateWikiPageRequest>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    // Input validation
    let title = match super::validation::require_valid_text(
        &body.title,
        super::validation::MAX_TITLE_LEN,
        "wiki page title",
    ) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let content = match super::validation::require_valid_text(
        &body.content,
        super::validation::MAX_CONTENT_LEN,
        "wiki page content",
    ) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = super::validation::validate_optional_text(
        &body.message,
        super::validation::MAX_COMMIT_MSG_LEN,
        "commit message",
    ) {
        return e.into_response();
    }

    match rg_core::wiki::service::create_page(
        &state.db,
        repo.id,
        &title,
        &content,
        body.message.as_deref(),
        Some(user_id),
    )
    .await
    {
        Ok(page) => (
            StatusCode::CREATED,
            Json(serde_json::json!(page_to_response(
                &page,
                format!("{}:0", page.id)
            ))),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/wiki/{title}",
    tag = "Wiki",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("title" = String, Path, description = "title"),
    ),
    request_body(content = UpdateWikiPageRequest),
    responses(
        (status = 200, description = "Updated", body = WikiPageResponse),
        (status = 400, description = "Invalid input", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Version conflict; reload page", body = crate::error::ErrorResponse),
        (status = 415, description = "Expected application/json content type"),
        (status = 422, description = "Missing or invalid request fields"),
    ),
)]
pub async fn update_page(
    State(state): State<AppState>,
    Path((owner, repo, title)): Path<(String, String, String)>,
    headers: HeaderMap,
    Json(body): Json<UpdateWikiPageRequest>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    // Input validation
    let content = match super::validation::require_valid_text(
        &body.content,
        super::validation::MAX_CONTENT_LEN,
        "wiki page content",
    ) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = super::validation::validate_optional_text(
        &body.message,
        super::validation::MAX_COMMIT_MSG_LEN,
        "commit message",
    ) {
        return e.into_response();
    }

    match rg_core::wiki::service::update_page(
        &state.db,
        repo.id,
        &title,
        &content,
        body.message.as_deref(),
        Some(user_id),
        &body.expected_version,
    )
    .await
    {
        Ok((page, version)) => (
            StatusCode::OK,
            Json(serde_json::json!(page_to_response(&page, version))),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/wiki/{title}",
    tag = "Wiki",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("title" = String, Path, description = "title"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn delete_page(
    State(state): State<AppState>,
    Path((owner, repo, title)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo, _user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    match rg_core::wiki::service::delete_page(&state.db, repo.id, &title).await {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({"message": "page deleted"})),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/repos/{owner}/{name}/wiki/{title}/history
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/wiki/{title}/history",
    tag = "Wiki",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("title" = String, Path, description = "title"),
        ("summary" = Option<bool>, Query, description = "Return paginated revision metadata"),
        ("page" = Option<u64>, Query, description = "Summary page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per summary page (1-100)"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
    ),
)]
pub async fn list_revisions(
    State(state): State<AppState>,
    Path((owner, repo, title)): Path<(String, String, String)>,
    headers: HeaderMap,
    Query(query): Query<WikiHistoryQuery>,
) -> impl IntoResponse {
    let repo = match require_read(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    if query.summary {
        let pagination = query.pagination.clamp();
        let limit = pagination.limit();
        let offset = (pagination.page - 1).saturating_mul(limit);
        return match rg_core::wiki::service::list_revision_summaries(
            &state.db, repo.id, &title, offset, limit,
        )
        .await
        {
            Ok((entries, total)) => {
                Json(PaginatedResponse::new(entries, &pagination, total)).into_response()
            }
            Err(e) => AppError::from(e).into_response(),
        };
    }

    match rg_core::wiki::service::list_revisions(&state.db, repo.id, &title).await {
        Ok(revisions) => (StatusCode::OK, Json(serde_json::json!(revisions))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/repos/{owner}/{name}/wiki/{title}/revisions/{rev_id}
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/wiki/{title}/revisions/{rev_id}",
    tag = "Wiki",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("title" = String, Path, description = "title"),
        ("rev_id" = i64, Path, description = "revision id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
    ),
)]
pub async fn get_revision(
    State(state): State<AppState>,
    Path((owner, repo, title, rev_id)): Path<(String, String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo = match require_read(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    match rg_core::wiki::service::get_revision(&state.db, repo.id, &title, rev_id).await {
        Ok(Some(rev)) => (StatusCode::OK, Json(serde_json::json!(rev))).into_response(),
        Ok(None) => AppError::not_found("revision not found").into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}
