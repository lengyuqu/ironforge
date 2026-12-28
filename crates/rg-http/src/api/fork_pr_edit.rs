//! PR-scoped fork authorization. It has no effect on Git transport grants.

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use rg_core::{
    agent::{owner_cap, OwnerCap},
    auth::pat_scope,
    repo::service as repos,
};
use rg_db::{
    entities::{fork_pr_edit_grant as grant, pull_request, repository},
    ops::repo_ops,
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{auth, repo_access};
use crate::{error::AppError, AppState};

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantRequest {
    enabled: bool,
    expected_version: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct GrantResponse {
    pub maintainer_can_modify: bool,
    pub maintainer_edit_version: i64,
}

fn matches(
    grant: &grant::Model,
    pr: &pull_request::Model,
    base: &repository::Model,
    source: &repository::Model,
) -> bool {
    grant.source_repo_id == source.id
        && grant.source_owner_id == source.owner_id
        && grant.source_org_id == source.org_id
        && grant.target_owner_id == base.owner_id
        && grant.target_org_id == base.org_id
        && grant.head_branch == pr.head_branch
        && grant.base_branch == pr.base_branch
        && pr.head_branch != source.default_branch
        && source.origin_repo_id == Some(base.id)
        && !source.archived
        && !base.archived
        && pr.state == "open"
}

pub(super) async fn setting(
    state: &AppState,
    pr: &pull_request::Model,
    base: &repository::Model,
) -> Result<GrantResponse, AppError> {
    let row = grant::Entity::find_by_id(pr.id).one(&state.db).await?;
    let mut maintainer_can_modify = false;
    if let Some(grant) = &row {
        if grant.enabled {
            if let Some(source) = repo_ops::find_by_id(&state.db, grant.source_repo_id).await? {
                maintainer_can_modify = matches(grant, pr, base, &source)
                    && repos::can_admin_repo(&state.db, &source, Some(grant.granted_by)).await?;
            }
        }
    }
    Ok(GrantResponse {
        maintainer_can_modify,
        maintainer_edit_version: row.map_or(0, |row| row.version),
    })
}

pub(super) async fn require(
    state: &AppState,
    pr: &pull_request::Model,
    base: &repository::Model,
    source: &repository::Model,
    actor: i64,
) -> Result<(), AppError> {
    if source.id == base.id
        || pr.head_repo_id != Some(source.id)
        || owner_cap(&state.db, actor).await? != OwnerCap::None
    {
        return Err(AppError::forbidden(
            "fork maintainer editing is unavailable for this actor or repository",
        ));
    }
    repos::require_current_write(&state.db, base, actor).await?;
    repos::require_current_read(&state.db, source, actor).await?;
    if let Some(grant) = grant::Entity::find_by_id(pr.id).one(&state.db).await? {
        if grant.enabled
            && matches(&grant, pr, base, source)
            && repos::can_admin_repo(&state.db, source, Some(grant.granted_by)).await?
        {
            return Ok(());
        }
    }
    Err(AppError::forbidden(
        "the fork has not granted maintainer editing for this pull request",
    ))
}

/// Every credential sent for a delegated update must remain valid, grant write
/// on both named repositories, and cover the branch that may be changed.
pub(super) async fn check_credentials(
    state: &AppState,
    headers: &HeaderMap,
    actor: i64,
    branch: &str,
    repos: &[(&str, &str)],
) -> Result<(), AppError> {
    if headers.contains_key(super::audit::ACCESS_TOKEN_ID_HEADER)
        && auth::extract_bearer_claims(headers, &state.jwt_secret).is_none()
    {
        return Err(AppError::forbidden("access token is no longer valid"));
    }
    for claims in [
        auth::extract_claims(headers, &state.jwt_secret),
        auth::extract_bearer_claims(headers, &state.jwt_secret),
    ]
    .into_iter()
    .flatten()
    {
        if claims.sub.parse::<i64>().ok() != Some(actor)
            || auth::validate_session(&state.db, &claims).await.is_none()
        {
            return Err(AppError::forbidden(
                "session is no longer valid for this actor",
            ));
        }
        auth::ensure_token_may_write_branch(&state.db, &claims, branch).await?;
        if let Some(token) = auth::session_access_token(&state.db, &claims).await? {
            if !pat_scope::has_scope(&token.scopes, "repo:write")
                || token.repo_allowlist.as_deref().is_some_and(|stored| {
                    let allow = pat_scope::parse_repo_allowlist(stored);
                    repos
                        .iter()
                        .any(|(owner, name)| !pat_scope::repo_in_allowlist(owner, name, &allow))
                })
            {
                return Err(AppError::forbidden(
                    "access token must grant write scope to both PR repositories",
                ));
            }
        }
    }
    Ok(())
}

#[utoipa::path(patch, path = "/repos/{owner}/{name}/pulls/{number}/maintainer-edit", tag = "Pull Requests",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = GrantRequest, responses((status = 200, body = GrantResponse), (status = 403), (status = 404), (status = 409)))]
pub async fn update(
    State(state): State<AppState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(body): Json<GrantRequest>,
) -> Result<Json<GrantResponse>, AppError> {
    let (base, actor) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &name).await?;
    let original = rg_core::pull_request::get_pr(&state.db, &owner, &name, number).await?;
    let source_id = original
        .head_repo_id
        .filter(|id| *id != base.id)
        .ok_or_else(|| AppError::bad_request("maintainer editing requires a fork pull request"))?;
    let _safety = rg_core::repo::ref_safety::lock_repositories(&[base.id, source_id]).await;
    let (current_base, _) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &name).await?;
    let pr = rg_core::pull_request::get_pr(&state.db, &owner, &name, number).await?;
    if pr.id != original.id
        || pr.repo_id != base.id
        || current_base.id != base.id
        || pr.head_repo_id != Some(source_id)
        || pr.head_branch != original.head_branch
        || pr.base_branch != original.base_branch
    {
        return Err(AppError::conflict(
            "pull request changed; reload before editing the grant",
        ));
    }
    let source = repo_ops::find_by_id(&state.db, source_id)
        .await?
        .ok_or_else(|| AppError::not_found("fork repository not found"))?;
    if !repos::can_admin_repo(&state.db, &source, Some(actor)).await? {
        return Err(AppError::forbidden(
            "fork repository administrator required",
        ));
    }
    let (source_owner, source_name) = repos::repo_owner_and_name_by_id(&state.db, source_id)
        .await?
        .ok_or_else(|| AppError::not_found("fork repository not found"))?;
    check_credentials(
        &state,
        &headers,
        actor,
        &pr.head_branch,
        &[(&owner, &name), (&source_owner, &source_name)],
    )
    .await?;
    if body.enabled
        && (pr.state != "open"
            || source.archived
            || current_base.archived
            || source.origin_repo_id != Some(base.id)
            || pr.head_branch == source.default_branch)
    {
        return Err(AppError::conflict(
            "grant requires an open fork pull request with a non-default source branch",
        ));
    }
    let prior = grant::Entity::find_by_id(pr.id).one(&state.db).await?;
    let version = prior.as_ref().map_or(0, |row| row.version);
    if body.expected_version != version {
        return Err(AppError::conflict(
            "maintainer editing changed; reload before saving",
        ));
    }
    if prior.as_ref().is_none_or(|row| !row.enabled) && !body.enabled
        || prior.as_ref().is_some_and(|row| {
            row.enabled
                && body.enabled
                && row.granted_by == actor
                && matches(row, &pr, &current_base, &source)
        })
    {
        return Ok(Json(GrantResponse {
            maintainer_can_modify: body.enabled,
            maintainer_edit_version: version,
        }));
    }
    let next = grant::ActiveModel {
        pr_id: Set(pr.id),
        version: Set(version + 1),
        enabled: Set(body.enabled),
        source_repo_id: Set(source.id),
        source_owner_id: Set(source.owner_id),
        source_org_id: Set(source.org_id),
        target_owner_id: Set(current_base.owner_id),
        target_org_id: Set(current_base.org_id),
        head_branch: Set(pr.head_branch.clone()),
        base_branch: Set(pr.base_branch.clone()),
        granted_by: Set(actor),
    };
    // The repository lifecycle guard serializes settings and delegated moves.
    // A conditional update also rejects stale writes at the storage boundary.
    if prior.is_some() {
        use sea_orm::{ColumnTrait, QueryFilter};
        let result = grant::Entity::update_many()
            .set(next)
            .filter(grant::Column::PrId.eq(pr.id))
            .filter(grant::Column::Version.eq(version))
            .exec(&state.db)
            .await?;
        if result.rows_affected != 1 {
            return Err(AppError::conflict(
                "maintainer editing changed; reload before saving",
            ));
        }
    } else {
        next.insert(&state.db).await?;
    }
    super::audit::record_write(
        &state.db,
        actor,
        "pull_request.maintainer_edit",
        "pull_request",
        Some(pr.id),
        &format!("{owner}/{name}#{number}"),
        &headers,
        json!({
            "repo_id": base.id, "head_repo_id": source_id, "head_branch": pr.head_branch,
            "enabled": body.enabled, "version": version + 1,
        }),
    )
    .await;
    Ok(Json(GrantResponse {
        maintainer_can_modify: body.enabled,
        maintainer_edit_version: version + 1,
    }))
}
