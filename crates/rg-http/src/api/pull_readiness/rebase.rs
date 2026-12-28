use axum::http::HeaderMap;
use axum::Json;
use rg_core::auth::pat_scope::{has_scope, parse_repo_allowlist, repo_in_allowlist};
use rg_core::pull_request::update_branch::{rebase_branch, RebaseRequest};
use rg_core::pull_request::{get_pr, normalize_expected_head};
use rg_db::entities::pull_request;
use rg_git::ref_updates::RefUpdateGuard;
use serde_json::{json, Value};

use super::{update_error, UpdateBranchRequest};
use crate::api::auth::{
    ensure_token_may_write_branch, extract_bearer_claims, extract_claims, session_access_token,
};
use crate::api::repo_content::{
    announce_branch_move, dry_run_requested, resolve_and_check_write_access,
};
use crate::error::AppError;
use crate::AppState;

pub(super) async fn run(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    pr: pull_request::Model,
    request: UpdateBranchRequest,
) -> Result<Json<Value>, AppError> {
    let dry_run = dry_run_requested(headers, request.dry_run);
    let expected_head = normalize_expected_head(&request.expected_head_sha)?;
    let expected_base = request
        .expected_base_sha
        .as_deref()
        .map(normalize_expected_head)
        .transpose()?;
    if (!dry_run || request.maintainer_edit) && expected_base.is_none() {
        return Err(AppError::bad_request(
            "rebasing requires expected_base_sha; read the PR merge readiness first",
        ));
    }

    let source_id = pr.head_repo_id.unwrap_or(pr.repo_id);
    let (source_owner, source_name) =
        rg_core::repo::service::repo_owner_and_name_by_id(&state.db, source_id)
            .await?
            .ok_or_else(|| AppError::not_found("source repository not found"))?;
    let path = |owner: &str, repo: &str| state.repo_root.join(owner).join(format!("{repo}.git"));
    let (base_owner, base_name) =
        rg_core::repo::service::repo_owner_and_name_by_id(&state.db, pr.repo_id)
            .await?
            .ok_or_else(|| AppError::not_found("base repository not found"))?;
    let base_path = path(&base_owner, &base_name);
    let source_path = path(&source_owner, &source_name);
    if source_id != pr.repo_id
        && source_path
            .canonicalize()
            .ok()
            .zip(base_path.canonicalize().ok())
            .is_some_and(|(source, base)| source == base)
    {
        return Err(AppError::conflict(
            "source and base repository paths overlap",
        ));
    }
    let (mut source_order, base_order) = if source_id == pr.repo_id {
        (RefUpdateGuard::acquire(&source_path).await, None)
    } else if source_id < pr.repo_id {
        let source = RefUpdateGuard::acquire(&source_path).await;
        (source, Some(RefUpdateGuard::acquire(&base_path).await))
    } else {
        let base = RefUpdateGuard::acquire(&base_path).await;
        (RefUpdateGuard::acquire(&source_path).await, Some(base))
    };
    // Match branch deletion and receive-pack: ref guard, then lifecycle guard.
    let safety = rg_core::repo::ref_safety::lock_repositories(&[pr.repo_id, source_id]).await;
    let (target_repo, user) = resolve_and_check_write_access(state, headers, owner, name).await?;
    let source_repo = if request.maintainer_edit {
        crate::api::repo_access::resolve_repo(state, &source_owner, &source_name).await?
    } else {
        resolve_and_check_write_access(state, headers, &source_owner, &source_name)
            .await?
            .0
    };
    let live_pr = get_pr(&state.db, owner, name, pr.number).await?;
    if target_repo.id != pr.repo_id
        || source_repo.id != source_id
        || live_pr.id != pr.id
        || live_pr.base_branch != pr.base_branch
        || live_pr.head_branch != pr.head_branch
        || live_pr.head_repo_id != pr.head_repo_id
    {
        return Err(AppError::conflict(
            "pull request repository or branches changed during the rebase preflight",
        ));
    }

    if request.maintainer_edit {
        crate::api::fork_pr_edit::require(state, &live_pr, &target_repo, &source_repo, user.id)
            .await?;
        crate::api::fork_pr_edit::check_credentials(
            state,
            headers,
            user.id,
            &live_pr.head_branch,
            &[(&base_owner, &base_name), (&source_owner, &source_name)],
        )
        .await?;
        super::super::repo_refs::check_draft_reference(state, source_id, &live_pr.head_branch)
            .await?;
    } else {
        for claims in [
            extract_claims(headers, &state.jwt_secret),
            extract_bearer_claims(headers, &state.jwt_secret),
        ]
        .into_iter()
        .flatten()
        {
            ensure_token_may_write_branch(&state.db, &claims, &live_pr.head_branch).await?;
            if let Some(token) = session_access_token(&state.db, &claims).await? {
                if !has_scope(&token.scopes, "repo:write")
                    || token.repo_allowlist.as_deref().is_some_and(|stored| {
                        let allow = parse_repo_allowlist(stored);
                        !repo_in_allowlist(&base_owner, &base_name, &allow)
                            || !repo_in_allowlist(&source_owner, &source_name, &allow)
                    })
                {
                    return Err(AppError::forbidden(
                        "access token must grant write scope to both PR repositories",
                    ));
                }
            }
        }
    }

    let outcome = rebase_branch(
        &state.db,
        &live_pr,
        RebaseRequest {
            base_path: &base_path,
            source_path: &source_path,
            source_repo_id: source_id,
            actor_id: user.id,
            expected_head: &expected_head,
            expected_base: expected_base.as_deref(),
            dry_run,
        },
    )
    .await
    .map_err(update_error)?;
    let advanced = outcome.before != outcome.after;
    if advanced && !dry_run {
        announce_branch_move(
            &mut source_order,
            state,
            &source_owner,
            &source_name,
            source_path,
            &live_pr.head_branch,
            Some(outcome.before.clone()),
            &outcome.after,
            user.id,
        );
    }
    drop((safety, source_order, base_order));
    if advanced && !dry_run {
        crate::api::audit::record_write(
            &state.db,
            user.id,
            "pull_request.update_branch",
            "pull_request",
            Some(live_pr.id),
            &format!("{owner}/{name}#{}", live_pr.number),
            headers,
            json!({
                "number": live_pr.number,
                "repo_id": live_pr.repo_id,
                "head_repo_id": source_id,
                "head_branch": live_pr.head_branch,
                "base_branch": live_pr.base_branch,
                "base_sha": outcome.base,
                "before": outcome.before,
                "after": outcome.after,
                "strategy": "rebase",
                "maintainer_edit": request.maintainer_edit,
            }),
        )
        .await;
    }
    Ok(Json(json!({
        "outcome": match (advanced, dry_run) {
            (false, _) => "already_up_to_date",
            (true, true) => "would_update",
            (true, false) => "updated",
        },
        "strategy": "rebase",
        "maintainer_edit": request.maintainer_edit,
        "dry_run": dry_run,
        "head_branch": live_pr.head_branch,
        "head_sha_before": outcome.before,
        "head_sha_after": if advanced && dry_run { None } else { Some(outcome.after) },
        "base_sha": outcome.base,
        "created_commits": if dry_run { 0 } else { outcome.created_commits },
        "would_create_commits": dry_run.then_some(outcome.created_commits),
        "merge_commit_sha": null,
    })))
}
