//! Commit history scoped to the revisions of a readable pull request.

use std::path::Path as RepoPath;

use anyhow::Context as _;
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use rg_core::error::{CoreError, CoreResult};
use rg_db::entities::pull_request::Model as PullRequest;
use serde::{Deserialize, Serialize};

use super::repo_access::require_read;
use super::repo_content::{commit_entry, run_blocking, validate_owner_repo, CommitEntry};
use crate::{error::AppError, AppState};

#[derive(Deserialize)]
pub struct PullCommitsQuery {
    offset: Option<usize>,
    limit: Option<usize>,
    snapshot: Option<String>,
}

#[derive(Serialize)]
pub struct PullCommitsPage {
    base_sha: String,
    head_sha: String,
    commits: Vec<CommitEntry>,
    next_offset: Option<usize>,
    /// Fork provenance: where the PR head branch lives (null for same-repo).
    head_repo_id: Option<i64>,
    head_repo_owner: Option<String>,
    head_repo_name: Option<String>,
    is_fork: bool,
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/commits",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("number" = i64, Path, description = "Pull request number"),
        ("offset" = Option<usize>, Query, description = "Number of commits to skip"),
        ("limit" = Option<usize>, Query, description = "Commits per request; 20 by default, at most 50"),
        ("snapshot" = Option<String>, Query, description = "Expected base_sha:head_sha from a previous page"),
    ),
    responses(
        (status = 200, description = "The PR's commits and revision IDs", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Pull request or commit history not found"),
        (status = 409, description = "The revisions changed since the previous page"),
    ),
)]
pub async fn get_pr_commits(
    State(state): State<AppState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Query(query): Query<PullCommitsQuery>,
) -> Result<Json<PullCommitsPage>, AppError> {
    validate_owner_repo(&owner, &name)?;
    let repository = require_read(&state, &headers, &owner, &name).await?;
    let pr =
        rg_db::ops::pull_request_ops::find_by_repo_and_number(&state.db, repository.id, number)
            .await?
            .ok_or_else(|| AppError::not_found("pull request not found"))?;
    let opening_base = rg_db::ops::pr_event_ops::opening_base_sha(&state.db, pr.id).await?;
    let namespace = rg_core::repo::service::repo_namespace(&state.db, &repository).await?;
    let repo_path = state
        .repo_root
        .join(namespace)
        .join(format!("{}.git", repository.name));
    let head_repo_id = pr.head_repo_id;
    let mut page =
        run_blocking(move || list_commits(&repo_path, &pr, opening_base.as_deref(), query)).await?;
    page.head_repo_id = head_repo_id;
    page.is_fork = head_repo_id.is_some();
    if let Some(head_repo_id) = head_repo_id {
        if let Ok(Some((head_owner, head_name))) =
            rg_core::repo::service::repo_owner_and_name_by_id(&state.db, head_repo_id).await
        {
            page.head_repo_owner = Some(head_owner);
            page.head_repo_name = Some(head_name);
        }
    }
    Ok(Json(page))
}

fn list_commits(
    repo_path: &RepoPath,
    pr: &PullRequest,
    opening_base: Option<&str>,
    query: PullCommitsQuery,
) -> CoreResult<PullCommitsPage> {
    let repo =
        gix::open(repo_path).context("failed to open repository for pull-request history")?;
    let stored_commit = |sha: &str| {
        let id = gix::ObjectId::from_hex(sha.as_bytes()).ok()?;
        repo.find_commit(id).ok().map(|_| id)
    };
    let resolve = |reference: String| {
        repo.rev_parse_single(format!("{reference}^{{commit}}").as_str())
            .ok()
            .map(|id| id.detach())
    };
    // Fork histories are read from the objects published with the PR in the
    // target repository. A read of the PR never follows the fork's live branch.
    let head = pr
        .head_sha
        .as_deref()
        .and_then(stored_commit)
        .or_else(|| resolve(format!("refs/pull/{}/head", pr.number)))
        .or_else(|| {
            (pr.head_sha.is_none() && pr.head_repo_id.is_none() && pr.state == "open")
                .then(|| resolve(format!("refs/heads/{}", pr.head_branch)))
                .flatten()
        })
        .ok_or_else(|| CoreError::not_found("pull-request head history is unavailable"))?;
    let current_base = || resolve(format!("refs/heads/{}", pr.base_branch));
    let recorded_base = || opening_base.and_then(stored_commit);
    let base = if pr.state == "open" {
        current_base().or_else(recorded_base)
    } else {
        merge_base_before_integration(&repo, pr)
            .or_else(recorded_base)
            .or_else(current_base)
    }
    .ok_or_else(|| CoreError::not_found("pull-request base history is unavailable"))?;

    let base_sha = base.to_string();
    let head_sha = head.to_string();
    if query
        .snapshot
        .is_some_and(|expected| expected != format!("{base_sha}:{head_sha}"))
    {
        return Err(CoreError::conflict(
            "pull-request revisions changed; reload the commits",
        ));
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 50);
    let offset = query.offset.unwrap_or(0);
    let walk = repo
        .rev_walk([head])
        .with_hidden([base])
        .all()
        .context("failed to walk pull-request history")?;
    let mut commits = Vec::with_capacity(limit);
    let mut next_offset = None;
    for (index, entry) in walk.enumerate() {
        let id = entry.context("failed to read pull-request history")?.id;
        if index < offset {
            continue;
        }
        if commits.len() == limit {
            next_offset = offset.checked_add(limit);
            break;
        }
        let commit = repo
            .find_commit(id)
            .context("failed to read pull-request commit")?;
        commits.push(commit_entry(&commit));
    }
    Ok(PullCommitsPage {
        base_sha,
        head_sha,
        commits,
        next_offset,
        head_repo_id: pr.head_repo_id,
        head_repo_owner: None,
        head_repo_name: None,
        is_fork: pr.head_repo_id.is_some(),
    })
}

fn merge_base_before_integration(
    repo: &gix::Repository,
    pr: &PullRequest,
) -> Option<gix::ObjectId> {
    let merge = gix::ObjectId::from_hex(pr.merge_commit_sha.as_deref()?.as_bytes()).ok()?;
    let commit = repo.find_commit(merge).ok()?;
    let mut parents = commit.parent_ids();
    let first = parents.next()?.detach();
    match pr.merge_strategy.as_deref() {
        Some("squash") => Some(first),
        Some("merge") if parents.next().is_some() => Some(first),
        // For rebase or a fast-forward, the first parent may itself be a PR
        // commit. The opening event supplies the previous base instead.
        _ => None,
    }
}
