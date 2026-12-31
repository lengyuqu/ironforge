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
//!   "sha": "9f2c…",              // full commit object ID or unambiguous prefix
//!   "context": "jenkins/my-pipeline",
//!   "state": "success" | "failure" | "pending" | "error",
//!   "description": "Build #42 passed",
//!   "target_url": "https://jenkins.example.com/job/42"
//! }
//! ```
//!
//! A status is stored under the full commit ID resolved in this repository.

use std::path::Path as FsPath;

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
    /// Full commit object ID or an unambiguous hexadecimal prefix of at least four characters.
    #[schema(required = true, value_type = String)]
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

/// Look up an object ID directly so a hexadecimal branch name cannot be
/// mistaken for a commit ID.
fn resolve_commit_id(repo_path: &FsPath, sha: &str) -> anyhow::Result<Option<String>> {
    let repo = gix::open(repo_path)?;
    let width = repo.object_hash().len_in_hex();
    if sha.len() > width {
        return Ok(None);
    }
    let padded = format!("{sha:0<width$}");
    let id = gix::hash::ObjectId::from_hex(padded.as_bytes())?;
    let id = if sha.len() == width {
        id
    } else {
        let prefix = gix::hash::Prefix::new(&id, sha.len())?;
        let Some(Ok(id)) = repo.objects.lookup_prefix(prefix, None)? else {
            return Ok(None);
        };
        id
    };

    Ok(repo
        .try_find_header(id)?
        .filter(|header| header.kind() == gix::object::Kind::Commit)
        .map(|_| id.to_string()))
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

    let sha = body.sha.as_deref().map(str::trim).unwrap_or_default();
    if sha.is_empty() {
        return crate::error::AppError::bad_request(
            "sha is required: a commit status must name the commit it applies to",
        )
        .into_response();
    }
    if !(4..=64).contains(&sha.len()) || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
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

    let storage_owner = match super::ci::resolve_repo_storage_owner(&state, &repo, &owner).await {
        Ok(owner) => owner,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = super::repo_content::validate_owner_repo(&storage_owner, &repo.name) {
        return err.into_response();
    }
    let repo_path = state
        .repo_root
        .join(format!("{storage_owner}/{}.git", repo.name));
    let sha = sha.to_ascii_lowercase();
    let full_sha = match tokio::task::spawn_blocking(move || resolve_commit_id(&repo_path, &sha))
        .await
    {
        Ok(Ok(Some(id))) => id,
        Ok(Ok(None)) => {
            return crate::error::AppError::bad_request(
                "sha must identify a unique commit in this repository",
            )
            .into_response();
        }
        Ok(Err(err)) => {
            tracing::error!(%err, repo_id = repo.id, "failed to resolve external CI commit");
            return crate::error::AppError::internal("repository is unreadable").into_response();
        }
        Err(err) => return crate::error::AppError::from(anyhow::Error::from(err)).into_response(),
    };

    let status = match rg_core::repo::service::store_commit_status(
        &state.db,
        repo.id,
        &full_sha,
        &body.context,
        rg_db::entities::commit_status::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: sea_orm::Set(repo.id),
            sha: sea_orm::Set(full_sha.clone()),
            context: sea_orm::Set(body.context.clone()),
            state: sea_orm::Set(body.state),
            description: sea_orm::Set(body.description),
            target_url: sea_orm::Set(body.target_url),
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
