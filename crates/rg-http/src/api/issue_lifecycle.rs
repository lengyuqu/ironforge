//! Administrator views and mutations for soft-deleted issues.

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use rg_core::issue::lifecycle;
use rg_db::entities::issue;
use serde::{Deserialize, Serialize};

use crate::{
    error::AppError,
    pagination::{PaginatedResponse, PaginationParams},
    AppState,
};

#[derive(Serialize, utoipa::ToSchema)]
pub struct IssueLifecycle {
    id: i64,
    repo_id: i64,
    number: i64,
    title: String,
    issue_type: Option<String>,
    state: String,
    updated_at: String,
    deleted_at: Option<String>,
}

impl From<issue::Model> for IssueLifecycle {
    fn from(row: issue::Model) -> Self {
        Self {
            id: row.id,
            repo_id: row.repo_id,
            number: row.number,
            title: row.title,
            issue_type: row.issue_type,
            state: row.state,
            updated_at: row.updated_at.to_rfc3339(),
            deleted_at: row.deleted_at.map(|time| time.to_rfc3339()),
        }
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ChangeRequest {
    expected_issue_id: i64,
    /// Current RFC 3339 updated_at from the lifecycle lookup.
    expected_updated_at: String,
    deleted: bool,
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/deleted",
    tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("page" = u64, Query), ("per_page" = u64, Query)),
    responses((status = 200, description = "Deleted issues", body = PaginatedResponse<IssueLifecycle>),
              (status = 403, description = "Repository admin required")),
)]
pub async fn list_deleted(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Query(pagination): Query<PaginationParams>,
) -> Result<impl IntoResponse, AppError> {
    let (repo, _) = super::repo_access::require_admin(&state, &headers, &owner, &name).await?;
    let pagination = pagination.clamp();
    let offset = pagination
        .page
        .saturating_sub(1)
        .saturating_mul(pagination.per_page);
    let (rows, total) =
        lifecycle::list_deleted(&state.db, repo.id, offset, pagination.limit()).await?;
    Ok(private_response(PaginatedResponse::new(
        rows.into_iter().map(IssueLifecycle::from).collect(),
        &pagination,
        total,
    )))
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/{number}/lifecycle",
    tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, description = "Current issue identity and deletion state", body = IssueLifecycle),
              (status = 403, description = "Repository admin required"),
              (status = 404, description = "No current issue at this coordinate")),
)]
pub async fn get(
    State(state): State<AppState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let (repo, _) = super::repo_access::require_admin(&state, &headers, &owner, &name).await?;
    Ok(private_response(IssueLifecycle::from(
        lifecycle::coordinate(&state.db, repo.id, number).await?,
    )))
}

#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/issues/{number}/lifecycle",
    tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = ChangeRequest,
    responses((status = 200, description = "Issue lifecycle state", body = IssueLifecycle),
              (status = 403, description = "Repository admin required or archived repository"),
              (status = 404, description = "No current issue at this coordinate"),
              (status = 409, description = "Issue identity or version conflict")),
)]
pub async fn set(
    State(state): State<AppState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(request): Json<ChangeRequest>,
) -> Result<impl IntoResponse, AppError> {
    let (repo, id) = super::repo_access::require_admin(&state, &headers, &owner, &name).await?;
    let expected_updated_at = DateTime::parse_from_rfc3339(&request.expected_updated_at)
        .map_err(|_| AppError::bad_request("expected_updated_at must be an RFC 3339 timestamp"))?
        .with_timezone(&Utc);
    let (ip_address, user_agent) = super::audit::extract_ip_and_ua(&headers);
    let actor = lifecycle::Actor {
        id,
        ip_address,
        user_agent,
        access_token_id: super::auth::extract_claims(&headers, &state.jwt_secret)
            .and_then(|claims| claims.tid),
    };
    let change = lifecycle::Change {
        issue_id: request.expected_issue_id,
        expected_updated_at,
        deleted: request.deleted,
    };
    Ok(private_response(IssueLifecycle::from(
        lifecycle::change(&state.db, repo.id, number, actor, change).await?,
    )))
}

fn private_response<T: Serialize>(value: T) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(value))
}
