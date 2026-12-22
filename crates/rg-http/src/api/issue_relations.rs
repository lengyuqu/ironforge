//! Same-repository issue hierarchy and blocking dependencies.
use super::repo_access;
use crate::{error::AppError, AppState};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use rg_core::issue::relations::{self, Change, Relations};
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetParent {
    /// Repository-local parent issue number.
    parent: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddDependency {
    /// Number of the issue that blocks this one.
    depends_on: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    expected_updated_at: Option<chrono::DateTime<chrono::Utc>>,
}

async fn write(
    state: &AppState,
    headers: &HeaderMap,
    target: (String, String, i64),
    version: Version,
    action: Change,
) -> Result<Json<Relations>, AppError> {
    let (owner, name, number) = target;
    let (repo, actor) = repo_access::require_write(state, headers, &owner, &name).await?;
    Ok(Json(
        relations::mutate(
            &state.db,
            repo.id,
            number,
            actor,
            action,
            version.expected_updated_at,
        )
        .await?,
    ))
}

/// List parent, children, blockers and blocked issues.
#[utoipa::path(
    get, path = "/repos/{owner}/{name}/issues/{number}/relations", tag = "Issues",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("number" = i64, Path, description = "Issue number"),
    ),
    responses(
        (status = 200, description = "Current parent, children, blocks, blocked_by, and updated_at", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Access denied or archived repository"),
        (status = 404, description = "Repository or issue not found"),
    )
)]
pub async fn list_relations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<Json<Relations>, AppError> {
    let repo = repo_access::require_read(&state, &headers, &owner, &name).await?;
    if repo.archived {
        return Err(AppError::forbidden("repository is archived"));
    }
    Ok(Json(relations::list(&state.db, repo.id, number).await?))
}

/// Set or replace the single parent.
#[utoipa::path(
    put, path = "/repos/{owner}/{name}/issues/{number}/parent", tag = "Issues",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("number" = i64, Path, description = "Issue number"),
        ("expected_updated_at" = Option<String>, Query, description = "Reject a stale issue version (RFC 3339)"),
    ),
    request_body = SetParent,
    responses(
        (status = 200, description = "Current parent, children, blocks, blocked_by, and updated_at", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Access denied or archived repository"),
        (status = 404, description = "Repository or issue not found"),
        (status = 400, description = "Invalid relationship"),
        (status = 409, description = "Cycle or stale version"),
    )
)]
pub async fn set_parent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<(String, String, i64)>,
    Query(version): Query<Version>,
    Json(body): Json<SetParent>,
) -> Result<Json<Relations>, AppError> {
    write(
        &state,
        &headers,
        target,
        version,
        Change::SetParent(body.parent),
    )
    .await
}

/// Clear the parent.
#[utoipa::path(
    delete, path = "/repos/{owner}/{name}/issues/{number}/parent", tag = "Issues",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("number" = i64, Path, description = "Issue number"),
        ("expected_updated_at" = Option<String>, Query, description = "Reject a stale issue version (RFC 3339)"),
    ),
    responses(
        (status = 200, description = "Current parent, children, blocks, blocked_by, and updated_at", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Access denied or archived repository"),
        (status = 404, description = "Repository or issue not found"),
        (status = 400, description = "Invalid relationship"),
        (status = 409, description = "Cycle or stale version"),
    )
)]
pub async fn clear_parent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<(String, String, i64)>,
    Query(version): Query<Version>,
) -> Result<Json<Relations>, AppError> {
    write(&state, &headers, target, version, Change::ClearParent).await
}

/// Mark an issue as blocked by another issue.
#[utoipa::path(
    post, path = "/repos/{owner}/{name}/issues/{number}/dependencies", tag = "Issues",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("number" = i64, Path, description = "Issue number"),
        ("expected_updated_at" = Option<String>, Query, description = "Reject a stale issue version (RFC 3339)"),
    ),
    request_body = AddDependency,
    responses(
        (status = 200, description = "Current parent, children, blocks, blocked_by, and updated_at", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Access denied or archived repository"),
        (status = 404, description = "Repository or issue not found"),
        (status = 400, description = "Invalid relationship"),
        (status = 409, description = "Cycle or stale version"),
    )
)]
pub async fn add_dependency(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<(String, String, i64)>,
    Query(version): Query<Version>,
    Json(body): Json<AddDependency>,
) -> Result<Json<Relations>, AppError> {
    write(
        &state,
        &headers,
        target,
        version,
        Change::AddDependency(body.depends_on),
    )
    .await
}

/// Remove one blocking dependency.
#[utoipa::path(
    delete, path = "/repos/{owner}/{name}/issues/{number}/dependencies/{issue_number}", tag = "Issues",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("number" = i64, Path, description = "Issue number"),
        ("issue_number" = i64, Path, description = "Blocker issue number"),
        ("expected_updated_at" = Option<String>, Query, description = "Reject a stale issue version (RFC 3339)"),
    ),
    responses(
        (status = 200, description = "Current parent, children, blocks, blocked_by, and updated_at", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Access denied or archived repository"),
        (status = 404, description = "Repository or issue not found"),
        (status = 400, description = "Invalid relationship"),
        (status = 409, description = "Cycle or stale version"),
    )
)]
pub async fn remove_dependency(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, number, issue_number)): Path<(String, String, i64, i64)>,
    Query(version): Query<Version>,
) -> Result<Json<Relations>, AppError> {
    write(
        &state,
        &headers,
        (owner, name, number),
        version,
        Change::RemoveDependency(issue_number),
    )
    .await
}
