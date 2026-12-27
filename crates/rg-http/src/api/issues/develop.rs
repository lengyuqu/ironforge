use axum::http::{HeaderMap, StatusCode};
use rg_core::{auth::pat_scope, repo::service};
use rg_db::{entities::repository, ops::repo_ops};
use std::collections::HashMap;

use super::{repo_access, DevelopIssueRequest};
use crate::api::{auth, repo_content};
use crate::{error::AppError, AppState};

pub(super) struct Repositories {
    pub source: repository::Model,
    pub target: repository::Model,
    pub target_owner: String,
    pub actor: i64,
}

fn target_coordinates(branch_repo: &str) -> Result<(&str, &str), AppError> {
    let (owner, name) = branch_repo
        .split_once('/')
        .filter(|(owner, name)| {
            [*owner, *name].iter().all(|part| {
                !part.is_empty()
                    && *part != "."
                    && part
                        .chars()
                        .all(|c| c.is_alphanumeric() || "-._".contains(c))
            })
        })
        .ok_or_else(|| AppError::bad_request("branch_repo must be OWNER/REPO on this server"))?;
    repo_content::validate_owner_repo(owner, name)?;
    Ok((owner, name))
}

pub(super) async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    source: (&str, &str),
    request: &DevelopIssueRequest,
) -> Result<Repositories, AppError> {
    let target = request
        .branch_repo
        .as_deref()
        .map(target_coordinates)
        .transpose()?
        .unwrap_or(source);
    let secret = &state.jwt_secret;
    let claims = auth::extract_claims(headers, secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let actor = auth::validate_session(&state.db, &claims)
        .await
        .ok_or_else(|| AppError::forbidden("session is no longer valid"))?;
    let bearer = auth::extract_bearer_claims(headers, secret);
    if headers.contains_key(crate::api::audit::ACCESS_TOKEN_ID_HEADER) && bearer.is_none() {
        return Err(AppError::forbidden("access token is no longer valid"));
    }
    for credential in [Some(claims), bearer].into_iter().flatten() {
        if auth::validate_session(&state.db, &credential)
            .await
            .is_none()
        {
            return Err(AppError::forbidden("session is no longer valid"));
        }
        if let Some(token) = auth::session_access_token(&state.db, &credential).await? {
            let permitted = token.repo_allowlist.as_deref().is_none_or(|stored| {
                let allow = pat_scope::parse_repo_allowlist(stored);
                [source, target]
                    .into_iter()
                    .all(|(owner, name)| pat_scope::repo_in_allowlist(owner, name, &allow))
            });
            if !permitted || !pat_scope::has_scope(&token.scopes, "repo:write") {
                return Err(AppError::forbidden("access token scope denied"));
            }
        }
    }
    let source_repo = repo_access::resolve_repo(state, source.0, source.1).await?;
    service::require_current_write(&state.db, &source_repo, actor).await?;
    let target_repo = if source == target {
        source_repo.clone()
    } else {
        match repo_access::require_scoped_read(state, headers, target.0, target.1).await {
            Ok(repo) => repo,
            Err(error) if concealed(&error) => {
                return Err(AppError::not_found(
                    "target repository not found or access denied",
                ));
            }
            Err(error) => return Err(error),
        }
    };
    let owner = service::repo_namespace(&state.db, &target_repo).await?;
    if request.branch_repo.is_some() && (owner.as_str(), target_repo.name.as_str()) != target {
        return Err(AppError::not_found("target repository not found"));
    }
    service::require_current_write(&state.db, &target_repo, actor).await?;
    Ok(Repositories {
        source: source_repo,
        target: target_repo,
        target_owner: owner,
        actor,
    })
}

fn concealed(error: &AppError) -> bool {
    matches!(
        error.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    )
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(super) struct LinkedBranch {
    name: String,
    branch_repo: String,
    created_at: chrono::DateTime<chrono::Utc>,
}

pub(super) async fn list(
    state: &AppState,
    headers: &HeaderMap,
    (owner, name, number): (&str, &str, i64),
) -> Result<Vec<LinkedBranch>, AppError> {
    let _lifecycle = service::lock_repository_lifecycle().await;
    let source = repo_access::require_scoped_read(state, headers, owner, name).await?;
    let issue = current_issue(state, source.id, number).await?;
    let rows = rg_core::issue::list_issue_branches(&state.db, issue.id).await?;
    let mut repositories = HashMap::new();
    let mut visible = Vec::with_capacity(rows.len());
    for row in rows {
        if let std::collections::hash_map::Entry::Vacant(entry) = repositories.entry(row.repo_id) {
            let target = readable_repo_name(state, headers, row.repo_id).await?;
            entry.insert(target);
        }
        if let Some(branch_repo) = &repositories[&row.repo_id] {
            visible.push(LinkedBranch {
                name: row.branch_name,
                branch_repo: branch_repo.clone(),
                created_at: row.created_at,
            });
        }
    }
    repo_access::require_scoped_read(state, headers, owner, name).await?;
    current_issue(state, source.id, number).await?;
    Ok(visible)
}

async fn readable_repo_name(
    state: &AppState,
    headers: &HeaderMap,
    repo_id: i64,
) -> Result<Option<String>, AppError> {
    let Some(repo) = repo_ops::find_by_id(&state.db, repo_id).await? else {
        return Ok(None);
    };
    let owner = match service::repo_namespace(&state.db, &repo).await {
        Ok(owner) => owner,
        Err(rg_core::error::CoreError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match repo_access::require_scoped_read(state, headers, &owner, &repo.name).await {
        Ok(current) if current.id == repo_id => Ok(Some(format!("{owner}/{}", repo.name))),
        Ok(_) => Ok(None),
        Err(error) if concealed(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) async fn current_issue(
    state: &AppState,
    repo: i64,
    number: i64,
) -> Result<rg_db::entities::issue::Model, AppError> {
    let issue = rg_core::issue::lifecycle::coordinate(&state.db, repo, number).await?;
    if issue.deleted_at.is_some() {
        return Err(AppError::not_found("issue not found"));
    }
    Ok(issue)
}
