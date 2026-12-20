//! External CI/CD webhook receiver.
//!
//! Receives webhook events from Jenkins, GitHub Actions, or any generic CI/CD
//! system and re-publishes them as commit status updates.
//!
//! POST /api/v1/repos/{owner}/{name}/webhooks/external/ci
//!
//! Expected JSON body:
//! ```json
//! {
//!   "sha": "9f2c…",              // commit the status belongs to (optional)
//!   "context": "jenkins/my-pipeline",
//!   "state": "success" | "failure" | "pending" | "error",
//!   "description": "Build #42 passed",
//!   "target_url": "https://jenkins.example.com/job/42"
//! }
//! ```
//!
//! `sha` is optional only for callers that cannot know it: a status without a
//! commit cannot be shown on any commit, so omitting it stores a row that no
//! view will ever read.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;

#[derive(Debug, Deserialize, ToSchema)]
pub struct ExternalCiWebhook {
    /// Commit the status applies to. Without it the status cannot be attached
    /// to a commit at all.
    #[serde(default)]
    pub sha: Option<String>,
    pub context: String,
    pub state: String, // "success", "failure", "pending", "error"
    pub description: Option<String>,
    pub target_url: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExternalCiResponse {
    pub id: i64,
    pub status: String,
}

/// POST /api/v1/repos/{owner}/{name}/webhooks/external/ci
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/webhooks/external/ci",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
    ),
    request_body = ExternalCiWebhook,
    responses(
        (status = 200, description = "Commit status created", body = ExternalCiResponse),
        (status = 400, description = "Invalid state or input"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Repository not found"),
    ),
)]
pub async fn external_ci_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<ExternalCiWebhook>,
) -> impl IntoResponse {
    // Authenticate
    let Some(user_id) = crate::api::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return crate::error::AppError::unauthorized("authentication required").into_response();
    };

    // Validate state
    let valid_states = ["success", "failure", "pending", "error"];
    if !valid_states.contains(&body.state.as_str()) {
        return crate::error::AppError::bad_request(format!(
            "invalid state '{}': must be one of {:?}",
            body.state, valid_states
        ))
        .into_response();
    }

    // A commit status is only meaningful against a commit. The status used to
    // be stored with an empty `sha`, which no commit view can ever match, so
    // every external CI result was silently invisible.
    //
    // The value must be a **full** object id. An abbreviation is accepted by
    // every Git client but cannot be looked up here: statuses are read by
    // exact match, so a stored `abc123` would be invisible to every view. It is
    // therefore resolved to the full id below, before anything is written.
    let raw_sha = body.sha.as_deref().map(str::trim).unwrap_or_default();
    if raw_sha.is_empty() {
        return crate::error::AppError::bad_request(
            "sha is required: a commit status must name the commit it applies to",
        )
        .into_response();
    }
    // Object ids are lowercase hex; an upper-case id is the same id, and storing
    // it as sent would make the status unreachable by the lower-case lookups.
    let sha = raw_sha.to_ascii_lowercase();
    if !(4..=64).contains(&sha.len()) || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return crate::error::AppError::bad_request(
            "sha must be a hexadecimal object id (4 to 64 characters)",
        )
        .into_response();
    }

    // Resolve repo
    let repo = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &name).await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return crate::error::AppError::not_found("repository not found").into_response()
        }
        Err(e) => return crate::error::AppError::internal(e.to_string()).into_response(),
    };

    // Posting a commit status mutates repository state. Without this check any
    // authenticated user could forge CI results for any repository by name.
    let can_write = rg_core::repo::service::can_write_repo(&state.db, &repo, Some(user_id))
        .await
        .unwrap_or(false);
    if !can_write {
        return crate::error::AppError::forbidden(
            "write access to the repository is required to publish commit statuses",
        )
        .into_response();
    }

    // Resolve the (possibly abbreviated) id to the full object id of a commit
    // in this repository. Two things follow: a status can always be found by the
    // full id a commit view uses, and a status naming a commit the repository
    // does not have is refused instead of stored and forgotten.
    let repo_path = state.repo_root.join(format!("{owner}/{name}.git"));
    let full_sha = match rg_git::ops::try_rev_parse(&repo_path, &format!("{sha}^{{commit}}")) {
        Ok(Some(full)) => full,
        Ok(None) => {
            return crate::error::AppError::bad_request(format!(
                "sha '{raw_sha}' does not name a commit in this repository; \
                 send the full 40-character commit id"
            ))
            .into_response()
        }
        Err(e) => {
            tracing::error!(%e, path = %repo_path.display(), "failed to read repository");
            return crate::error::AppError::internal("repository is unreadable").into_response();
        }
    };

    // Clone fields before moving into ActiveModel
    let context = body.context.clone();
    let state_val = body.state.clone();
    let description = body.description.clone();
    let target_url = body.target_url.clone();

    let status = match rg_db::ops::commit_status_ops::create_or_update(
        &state.db,
        repo.id,
        &full_sha,
        &body.context,
        rg_db::entities::commit_status::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: sea_orm::Set(repo.id),
            sha: sea_orm::Set(full_sha.clone()),
            context: sea_orm::Set(context),
            state: sea_orm::Set(state_val),
            description: sea_orm::Set(description),
            target_url: sea_orm::Set(target_url),
            creator_id: sea_orm::Set(user_id),
            created_at: sea_orm::Set(chrono::Utc::now()),
            updated_at: sea_orm::Set(chrono::Utc::now()),
        },
    )
    .await
    {
        Ok(s) => s,
        Err(e) => return crate::error::AppError::internal(e.to_string()).into_response(),
    };

    (
        StatusCode::OK,
        Json(ExternalCiResponse {
            id: status.id,
            status: status.state,
        }),
    )
        .into_response()
}
