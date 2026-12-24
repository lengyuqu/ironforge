//! Pull-request labels and assignees: incremental add/remove endpoints.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::repo_access::require_authenticated_read;
use crate::error::AppError;
use crate::AppState;

#[derive(Deserialize, ToSchema)]
pub struct LabelsRequest {
    /// Label names to add; each must exist in this repository.
    pub labels: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct AssigneesRequest {
    /// Usernames to assign; each must be an active user with read access.
    pub assignees: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct LabelsResponse {
    pub labels: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct AssigneesResponse {
    pub assignees: Vec<String>,
}

#[derive(Deserialize, Default)]
pub struct EmptyQuery {}

async fn require_pr_manager(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo: &str,
    number: i64,
) -> Result<
    (
        rg_db::entities::repository::Model,
        i64,
        rg_db::entities::pull_request::Model,
    ),
    AppError,
> {
    let (repo_model, actor_id) = require_authenticated_read(state, headers, owner, repo).await?;
    let pr = rg_core::pull_request::get_pr(&state.db, owner, repo, number)
        .await
        .map_err(|_| AppError::not_found("pull request not found"))?;
    let can_write = rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(actor_id))
        .await
        .unwrap_or(false);
    if pr.author_id != actor_id && !can_write {
        return Err(AppError::forbidden(
            "only the PR author or a repository writer may manage pull request metadata",
        ));
    }
    if repo_model.archived {
        return Err(AppError::forbidden("repository is archived"));
    }
    Ok((repo_model, actor_id, pr))
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/labels",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Labels applied to the pull request", body = LabelsResponse),
        (status = 404, description = "Pull request not found", body = serde_json::Value),
    )
)]
pub async fn list_pr_labels(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(error) = super::repo_access::require_read(&state, &headers, &owner, &repo).await {
        return error.into_response();
    }
    match rg_core::pull_request::list_labels(&state.db, &owner, &repo, number).await {
        Ok(labels) => (StatusCode::OK, Json(LabelsResponse { labels })).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/labels",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body = LabelsRequest,
    responses(
        (status = 200, description = "Labels after adding", body = LabelsResponse),
        (status = 400, description = "Unknown or invalid label", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    )
)]
pub async fn add_pr_labels(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<LabelsRequest>,
) -> impl IntoResponse {
    let (_, actor_id, _) = match require_pr_manager(&state, &headers, &owner, &repo, number).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::add_labels(&state.db, &owner, &repo, number, actor_id, req.labels)
        .await
    {
        Ok(labels) => (StatusCode::OK, Json(LabelsResponse { labels })).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pulls/{number}/labels/{label}",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
        ("label" = String, Path, description = "label name"),
    ),
    responses(
        (status = 200, description = "Labels after removing", body = LabelsResponse),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    )
)]
pub async fn remove_pr_label(
    State(state): State<AppState>,
    Path((owner, repo, number, label)): Path<(String, String, i64, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (_, actor_id, _) = match require_pr_manager(&state, &headers, &owner, &repo, number).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::remove_label(&state.db, &owner, &repo, number, actor_id, &label)
        .await
    {
        Ok(labels) => (StatusCode::OK, Json(LabelsResponse { labels })).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/assignees",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Assignee usernames", body = AssigneesResponse),
        (status = 404, description = "Pull request not found", body = serde_json::Value),
    )
)]
pub async fn list_pr_assignees(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(error) = super::repo_access::require_read(&state, &headers, &owner, &repo).await {
        return error.into_response();
    }
    match rg_core::pull_request::list_assignees(&state.db, &owner, &repo, number).await {
        Ok(assignees) => (StatusCode::OK, Json(AssigneesResponse { assignees })).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/assignees",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body = AssigneesRequest,
    responses(
        (status = 200, description = "Assignees after adding", body = AssigneesResponse),
        (status = 400, description = "Unknown assignee or no access", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    )
)]
pub async fn add_pr_assignees(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<AssigneesRequest>,
) -> impl IntoResponse {
    let (_, actor_id, _) = match require_pr_manager(&state, &headers, &owner, &repo, number).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::add_assignees(
        &state.db,
        &owner,
        &repo,
        number,
        actor_id,
        req.assignees,
    )
    .await
    {
        Ok(assignees) => (StatusCode::OK, Json(AssigneesResponse { assignees })).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pulls/{number}/assignees/{username}",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
        ("username" = String, Path, description = "username"),
    ),
    responses(
        (status = 200, description = "Assignees after removing", body = AssigneesResponse),
        (status = 404, description = "Unknown assignee", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    )
)]
pub async fn remove_pr_assignee(
    State(state): State<AppState>,
    Path((owner, repo, number, username)): Path<(String, String, i64, String)>,
    headers: HeaderMap,
    Query(_query): Query<EmptyQuery>,
) -> impl IntoResponse {
    let (_, actor_id, _) = match require_pr_manager(&state, &headers, &owner, &repo, number).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::remove_assignee(
        &state.db, &owner, &repo, number, actor_id, &username,
    )
    .await
    {
        Ok(assignees) => (StatusCode::OK, Json(AssigneesResponse { assignees })).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}
