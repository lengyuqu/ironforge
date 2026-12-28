//! Team requests use distinct write routes so older clients retain the personal reviewer contract.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use rg_core::review::team_requests;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{error::AppError, AppState};

#[derive(Deserialize, ToSchema)]
pub struct RequestTeamReviewer {
    pub organization: String,
    pub team: String,
}

#[derive(Serialize, ToSchema)]
pub struct TeamReviewerResponse {
    pub team_id: i64,
    pub organization: String,
    pub team: String,
    /// The current ORG/TEAM handle.
    pub handle: String,
    pub requested_by_id: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Current active human team members who can read the repository, excluding the PR author.
    pub eligible_member_count: usize,
}

impl From<team_requests::TeamRequest> for TeamReviewerResponse {
    fn from(value: team_requests::TeamRequest) -> Self {
        Self {
            team_id: value.request.team_id,
            handle: format!("{}/{}", value.organization, value.team),
            organization: value.organization,
            team: value.team,
            requested_by_id: value.request.requested_by_id,
            created_at: value.request.created_at,
            eligible_member_count: value.eligible_member_count,
        }
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/team-reviewers",
    tag = "Reviews",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = RequestTeamReviewer,
    responses(
        (status = 201, description = "Requested a team", body = TeamReviewerResponse),
        (status = 200, description = "The request already exists", body = TeamReviewerResponse),
        (status = 400, description = "Invalid handle or the team does not cover this repository"),
        (status = 403, description = "Repository or discussion is read-only for this actor"),
        (status = 404, description = "Repository, pull request or team not visible"),
        (status = 409, description = "Team name is ambiguous"),
    )
)]
pub async fn request_team_reviewer(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(body): Json<RequestTeamReviewer>,
) -> Result<(StatusCode, Json<TeamReviewerResponse>), AppError> {
    let (repository, actor_id, pr) =
        super::reviews::require_pr_manager(&state, &headers, &owner, &repo, number).await?;
    let change = team_requests::request(
        &state.db,
        repository.id,
        pr.id,
        actor_id,
        &body.organization,
        &body.team,
    )
    .await?;
    let response = TeamReviewerResponse::from(change.request);
    let status = if change.changed {
        super::audit::record_write(
            &state.db,
            actor_id,
            "pull_request.request_team_reviewer",
            "pull_request",
            Some(pr.id),
            &pr.title,
            &headers,
            serde_json::json!({ "repo_id": repository.id, "team_id": response.team_id }),
        )
        .await;
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(response)))
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pulls/{number}/team-reviewers/{organization}/{team}",
    tag = "Reviews",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("organization" = String, Path), ("team" = String, Path)),
    responses(
        (status = 204, description = "The team is no longer requested"),
        (status = 403, description = "Repository or discussion is read-only for this actor"),
        (status = 404, description = "Repository, pull request or team not visible"),
        (status = 409, description = "Team name is ambiguous"),
    )
)]
pub async fn remove_team_reviewer(
    State(state): State<AppState>,
    Path((owner, repo, number, organization, team)): Path<(String, String, i64, String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let (repository, actor_id, pr) =
        super::reviews::require_pr_manager(&state, &headers, &owner, &repo, number).await?;
    if let Some(team_id) = team_requests::remove(
        &state.db,
        repository.id,
        pr.id,
        actor_id,
        &organization,
        &team,
    )
    .await?
    {
        super::audit::record_write(
            &state.db,
            actor_id,
            "pull_request.remove_team_reviewer",
            "pull_request",
            Some(pr.id),
            &pr.title,
            &headers,
            serde_json::json!({ "repo_id": repository.id, "team_id": team_id }),
        )
        .await;
    }
    Ok(StatusCode::NO_CONTENT)
}
