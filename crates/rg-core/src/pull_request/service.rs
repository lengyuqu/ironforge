//! Pull request service — PR creation, diff, merge strategies.

use crate::error::{CoreContext, CoreError, CoreResult};
use chrono::Utc;
use sea_orm::{DatabaseConnection, EntityTrait, Set, TransactionTrait};
use std::collections::HashMap;

use rg_db::entities::pull_request::{self, Model as PullRequest};
use rg_db::entities::repository as repo_entity;
use rg_db::ops::{pull_request_ops, user_ops};

// ── PR CRUD ─────────────────────────────────────────────────────────────

/// What opening a pull request would do, found by running the same checks and
/// lookups as [`create_pr`] without writing anything.
#[derive(Debug, Clone)]
pub struct PrPlan {
    /// The number the pull request would get (taken at this moment; a concurrent
    /// creation can claim it first).
    pub number: i64,
    pub head_sha: Option<String>,
    pub base_sha: Option<String>,
    /// Open pull requests already going from this head into this base.
    pub existing_open: Vec<i64>,
}

/// Validate a pull request and resolve what it would point at. Errors are the
/// ones [`create_pr`] returns for the same input.
#[allow(clippy::too_many_arguments)]
pub async fn plan_pr(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    repo_id: i64,
    title: &str,
    head_branch: &str,
    base_branch: &str,
    head_repo_id: Option<i64>,
    milestone_id: Option<i64>,
) -> CoreResult<PrPlan> {
    if title.trim().is_empty() {
        return Err(CoreError::InvalidInput("PR title cannot be empty".into()));
    }
    if head_branch == base_branch {
        return Err(CoreError::InvalidInput(
            "head and base branches cannot be the same".into(),
        ));
    }

    // Milestone must exist and belong to the target repo (A4).
    if let Some(ms_id) = milestone_id {
        let owned = rg_db::ops::milestone_ops::find_by_id(db, ms_id)
            .await?
            .map(|m| m.repo_id == repo_id)
            .unwrap_or(false);
        if !owned {
            return Err(CoreError::InvalidInput(
                "milestone not found in this repository".into(),
            ));
        }
    }

    let number = pull_request_ops::next_number(db, repo_id).await?;

    let target_repo = repo_entity::Entity::find_by_id(repo_id)
        .one(db)
        .await
        .context("failed to find target repository")?
        .context("target repository not found")?;
    let target_namespace = repository_namespace(db, &target_repo).await?;
    let target_path = repo_root.join(format!("{target_namespace}/{}.git", target_repo.name));

    // Resolve head SHA (for same-repo PRs, look up branch; for fork PRs, use the head repo)
    let head_sha = if let Some(head_repo_id) = head_repo_id {
        // For fork PRs, resolve from the fork repo's git data
        let head_repo = repo_entity::Entity::find_by_id(head_repo_id)
            .one(db)
            .await
            .context("failed to find head repository")?
            .context("head repository not found")?;
        let head_namespace = repository_namespace(db, &head_repo).await?;
        let head_path = repo_root.join(format!("{head_namespace}/{}.git", head_repo.name));
        if head_path.exists() {
            get_ref_sha(&head_path, head_branch).ok()
        } else {
            None
        }
    } else if target_path.exists() {
        get_ref_sha(&target_path, head_branch).ok()
    } else {
        None
    };
    let base_sha = if target_path.exists() {
        get_ref_sha(&target_path, base_branch).ok()
    } else {
        None
    };
    let existing_open = pull_request_ops::find_open_by_branches(
        db,
        repo_id,
        head_branch,
        base_branch,
        head_repo_id,
    )
    .await?
    .into_iter()
    .map(|pr| pr.number)
    .collect();

    Ok(PrPlan {
        number,
        head_sha,
        base_sha,
        existing_open,
    })
}

/// Create a new pull request.
///
/// If `head_repo_id` is provided, this is a fork PR (cross-repository).
/// The `head_branch` should contain just the branch name (not `owner:branch` format).
#[allow(clippy::too_many_arguments)]
pub async fn create_pr(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    repo_id: i64,
    author_id: i64,
    title: String,
    body: Option<String>,
    head_branch: String,
    base_branch: String,
    head_repo_id: Option<i64>,
    is_draft: bool,
    milestone_id: Option<i64>,
) -> CoreResult<PullRequest> {
    Ok(create_pr_with_receipt(
        db,
        repo_root,
        repo_id,
        author_id,
        title,
        body,
        head_branch,
        base_branch,
        head_repo_id,
        is_draft,
        milestone_id,
        None,
    )
    .await?
    .0)
}

/// The second return value tells the caller whether to run creation hooks.
#[allow(clippy::too_many_arguments)]
pub async fn create_pr_with_receipt(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    repo_id: i64,
    author_id: i64,
    title: String,
    body: Option<String>,
    head_branch: String,
    base_branch: String,
    head_repo_id: Option<i64>,
    is_draft: bool,
    milestone_id: Option<i64>,
    receipt: Option<&crate::write_receipt::Key>,
) -> CoreResult<(PullRequest, bool)> {
    let guards =
        crate::repo::ref_safety::lock_repositories(&[repo_id, head_repo_id.unwrap_or(repo_id)])
            .await;
    let plan = plan_pr(
        db,
        repo_root,
        repo_id,
        &title,
        &head_branch,
        &base_branch,
        head_repo_id,
        milestone_id,
    )
    .await?;
    if plan.head_sha.is_none() || plan.base_sha.is_none() {
        return Err(CoreError::conflict(
            "pull request head or base branch is unavailable; restore it and retry",
        ));
    }
    let number = plan.number;
    let head_sha = plan.head_sha;
    // The base branch tip when the pull request is opened: the point a replay or
    // an evaluation needs. Kept in the immutable "opened" event, not a column.
    let base_sha = plan.base_sha;

    let model = pull_request::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(title),
        body: Set(body),
        state: Set("open".to_string()),
        is_draft: Set(is_draft),
        auto_merge_enabled: Set(false),
        auto_merge_strategy: Set(None),
        auto_merge_enabled_by_id: Set(None),
        auto_merge_enabled_at: Set(None),
        auto_merge_expected_head_sha: Set(None),
        author_id: Set(author_id),
        reviewer_id: Set(None),
        head_branch: Set(head_branch),
        base_branch: Set(base_branch),
        head_sha: Set(head_sha),
        merge_strategy: Set(None),
        merge_commit_sha: Set(None),
        head_repo_id: Set(head_repo_id),
        milestone_id: Set(milestone_id),
        labels: Set(None),
        created_at: Set(Utc::now()),
        updated_at: Set(Utc::now()),
        closed_at: Set(None),
        merged_at: Set(None),
    };

    // The PR row, its timeline entry, and the `pull_request.opened` log row
    // commit together (#15, step 6): a crash between them must not leave a PR
    // whose opening event is missing.
    let txn = crate::issue::relations::begin_graph_write(db, repo_id).await?;
    if let Some(receipt) = receipt {
        crate::repo::service::discussion_access(&txn, repo_id, author_id).await?;
        if let Some(previous) = receipt.existing(&txn).await? {
            let pr = pull_request_ops::find_by_id(&txn, previous.object_id)
                .await?
                .filter(|pr| pr.repo_id == repo_id && pr.number == previous.object_number)
                .ok_or_else(|| {
                    CoreError::conflict(
                        "the pull request recorded for this recovery ID is unavailable",
                    )
                })?;
            txn.commit().await?;
            return Ok((pr, false));
        }
    }
    let pr = pull_request_ops::create(&txn, model).await?;
    if let Some(receipt) = receipt {
        receipt.record(&txn, pr.id, pr.number).await?;
    }
    rg_db::ops::pr_event_ops::record(
        &txn,
        pr.repo_id,
        pr.id,
        Some(author_id),
        "pull_request_opened",
        pr.body.clone(),
        serde_json::json!({
            "title": pr.title,
            "head_sha": pr.head_sha,
            "head_branch": pr.head_branch,
            "base_branch": pr.base_branch,
            "base_sha": base_sha,
            "head_repo_id": pr.head_repo_id,
            "draft": pr.is_draft
        }),
    )
    .await?;

    let payload = serde_json::json!({
        "id": pr.id,
        "repo_id": pr.repo_id,
        "number": pr.number,
        "title": pr.title,
        "state": pr.state,
        "head_branch": pr.head_branch,
        "base_branch": pr.base_branch,
        "head_repo_id": pr.head_repo_id,
        "author_id": pr.author_id,
    });
    let event_payload = serde_json::json!({
        "event": "pull_request.opened",
        "pull_request": payload,
    });
    // An append failure aborts the transaction: better no PR at all than a PR
    // whose opening event is gone forever.
    crate::webhook::service::record_event_in_txn(
        &txn,
        repo_id,
        "pull_request.opened",
        &event_payload,
    )
    .await?;
    txn.commit()
        .await
        .context("db: commit PR creation transaction")?;
    drop(guards);

    // Delivery is outside the transaction, and failing to deliver it must not
    // fail the creation that already committed.
    if let Err(e) =
        crate::webhook::service::deliver_event(db, repo_id, "pull_request.opened", &event_payload)
            .await
    {
        tracing::warn!("Failed to deliver PR opened webhook: {e}");
    }

    Ok((pr, true))
}

/// Resolve a head reference in `owner:branch` format to (head_branch, head_repo_id).
///
/// `owner` is a namespace: the target repository's own namespace (its owning
/// user, or its organization) means "a branch of this very repository" and
/// yields `(branch, None)`; any other user or organization must hold a fork of
/// the target under the target's name, which yields `(branch, Some(fork_id))`.
///
/// The target's namespace is compared by *name*, not by `owner_id`. For an
/// organization repository `owner_id` is only the member who created it, so
/// comparing it made `acme:feature` fail ("head owner not found"), and made the
/// creator's own `carol:feature` silently mean the organization's repository
/// even when `carol` held a fork of it.
pub async fn resolve_head_ref(
    db: &DatabaseConnection,
    target_repo_id: i64,
    head_ref: &str,
) -> CoreResult<(String, Option<i64>)> {
    let Some((head_owner, head_branch)) = head_ref.split_once(':') else {
        // Simple branch name — same-repo PR
        return Ok((head_ref.to_string(), None));
    };
    let head_branch = head_branch.to_string();

    let target_repo = repo_entity::Entity::find_by_id(target_repo_id)
        .one(db)
        .await
        .context("failed to find target repository")?
        .ok_or_else(|| CoreError::not_found("target repository not found"))?;

    // Same namespace as the target — just a branch reference with a prefix.
    if head_owner == repository_namespace(db, &target_repo).await? {
        return Ok((head_branch, None));
    }

    // Different namespace — this is a fork PR. Look for the fork there (a user's
    // personal repository, or an organization's), under the target's name.
    let fork_repo =
        crate::repo::service::find_repo_by_owner_name(db, head_owner, &target_repo.name)
            .await?
            // The head named in the request body does not resolve: a client error,
            // not an internal failure.
            .ok_or_else(|| {
                CoreError::invalid_input(format!(
                    "no repository '{}/{}' found for head owner",
                    head_owner, target_repo.name
                ))
            })?;

    // Verify it's actually a fork of the target
    if fork_repo.origin_repo_id != Some(target_repo_id) && fork_repo.id != target_repo_id {
        return Err(CoreError::invalid_input(format!(
            "'{}/{}' is not a fork of the target repository",
            head_owner, target_repo.name
        )));
    }

    Ok((head_branch, Some(fork_repo.id)))
}

pub(super) async fn repository_namespace(
    db: &impl sea_orm::ConnectionTrait,
    repository: &repo_entity::Model,
) -> CoreResult<String> {
    if let Some(org_id) = repository.org_id {
        return rg_db::ops::org_ops::get_org(db, org_id)
            .await?
            .map(|org| org.name)
            .context("repository organization not found");
    }
    user_ops::find_by_id(db, repository.owner_id)
        .await?
        .map(|user| user.username)
        .context("repository owner not found")
}

/// Notify watchers of a PR event.
pub async fn notify_watchers_pr(
    db: &DatabaseConnection,
    repo_id: i64,
    repo_name: &str,
    author_name: &str,
    pr_number: i64,
    pr_title: &str,
    action: &str,
) -> CoreResult<()> {
    crate::notification::notify_watchers(
        db,
        repo_id,
        author_name,
        &format!("PR #{} {} in {}", pr_number, action, repo_name),
        "pull_request",
        Some(format!("{} {}: {}", author_name, action, pr_title)),
    )
    .await
}

/// List PRs for a repo, optionally filtered by state.
pub async fn list_prs(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    state: Option<&str>,
) -> CoreResult<Vec<PullRequest>> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    Ok(pull_request_ops::list_by_repo(db, repo.id, state).await?)
}

/// Paginated list of PRs. Returns (prs, total).
pub async fn list_prs_paginated(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    state: Option<&str>,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<PullRequest>, i64)> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    Ok(pull_request_ops::list_by_repo_paginated(db, repo.id, state, offset, limit).await?)
}

/// Paginated PR list with filters applied before pagination.
pub async fn list_prs_paginated_filtered(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    state: Option<&str>,
    filter: &pull_request_ops::PullListFilter,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<PullRequest>, i64)> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    Ok(pull_request_ops::list_by_repo_filtered(db, repo.id, state, filter, offset, limit).await?)
}

/// Get a single PR.
pub async fn get_pr(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<PullRequest> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    pull_request_ops::find_by_repo_and_number(db, repo.id, number)
        .await?
        .ok_or_else(|| CoreError::not_found("pull request not found"))
}

/// Update PR metadata (title, body, state, draft, milestone).
#[allow(clippy::too_many_arguments)]
pub async fn update_pr(
    db: &DatabaseConnection,
    repo_root: Option<&std::path::Path>,
    owner: &str,
    repo_name: &str,
    number: i64,
    title: Option<String>,
    body: Option<String>,
    state: Option<String>,
    is_draft: Option<bool>,
    milestone_id: Option<Option<i64>>,
    base_branch: Option<String>,
    actor_id: i64,
) -> CoreResult<PullRequest> {
    let existing = get_pr(db, owner, repo_name, number).await?;
    let _guards = if state.as_deref() == Some("open") || base_branch.is_some() {
        crate::repo::ref_safety::lock_repositories(&[
            existing.repo_id,
            existing.head_repo_id.unwrap_or(existing.repo_id),
        ])
        .await
    } else {
        Vec::new()
    };
    let existing = get_pr(db, owner, repo_name, number).await?;
    if state.as_deref() == Some("open") {
        let root = repo_root
            .ok_or_else(|| CoreError::conflict("cannot reopen without repository storage"))?;
        super::reopen::check_refs(db, root, &existing).await?;
    }
    if title
        .as_deref()
        .is_some_and(|title| title.trim().is_empty())
    {
        return Err(CoreError::InvalidInput("PR title cannot be empty".into()));
    }
    let new_base = match base_branch {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::InvalidInput(
                    "base branch cannot be empty".into(),
                ));
            }
            if trimmed == existing.base_branch {
                None
            } else {
                if existing.state != "open" {
                    return Err(CoreError::Conflict(
                        "only an open pull request can change its base branch".into(),
                    ));
                }
                if existing.head_repo_id.is_none() && trimmed == existing.head_branch {
                    return Err(CoreError::InvalidInput(
                        "base branch cannot equal the head branch".into(),
                    ));
                }
                if !valid_branch_name(trimmed) {
                    return Err(CoreError::InvalidInput(format!(
                        "invalid base branch name: '{trimmed}'"
                    )));
                }
                if let Some(root) = repo_root {
                    let repo = resolve_repo(db, owner, repo_name).await?;
                    let namespace = repository_namespace(db, &repo).await?;
                    let path = root.join(format!("{namespace}/{}.git", repo.name));
                    let reference = format!("refs/heads/{trimmed}");
                    let exists = tokio::task::spawn_blocking(move || {
                        rg_git::ops::try_rev_parse(&path, &reference)
                    })
                    .await
                    .map_err(|error| {
                        CoreError::internal(format!("base branch check task failed: {error}"))
                    })??
                    .is_some();
                    if !exists {
                        return Err(CoreError::InvalidInput(format!(
                            "base branch '{trimmed}' does not exist in this repository"
                        )));
                    }
                }
                Some(trimmed.to_string())
            }
        }
    };
    // A non-null milestone must exist and belong to the PR's repo (A4).
    if let Some(Some(id)) = milestone_id {
        let owned = rg_db::ops::milestone_ops::find_by_id(db, id)
            .await?
            .is_some_and(|ms| ms.repo_id == existing.repo_id);
        if !owned {
            return Err(CoreError::InvalidInput(
                "milestone not found in this repository".into(),
            ));
        }
    }
    match state.as_deref() {
        None | Some("open" | "closed") => {}
        Some("merged") => {
            return Err(CoreError::InvalidInput(
                "use the merge endpoint to merge a pull request".into(),
            ));
        }
        Some(state) => {
            return Err(CoreError::InvalidInput(format!(
                "invalid PR state: {state}"
            )));
        }
    }

    // Serialize the transition and its events with state changes such as the
    // merge claim. The row read under the lock supplies the previous state.
    let txn = db
        .begin()
        .await
        .context("db: begin PR update transaction")?;
    let pr = pull_request_ops::find_by_id_for_update(&txn, existing.id)
        .await?
        .ok_or_else(|| CoreError::not_found("pull request not found"))?;
    if is_draft.is_some() && pr.state != "open" {
        return Err(CoreError::InvalidInput(
            "only an open pull request can change draft status".into(),
        ));
    }
    if state.is_some() && !matches!(pr.state.as_str(), "open" | "closed") {
        return Err(CoreError::conflict(format!(
            "cannot change the state of a pull request in '{}' state",
            pr.state
        )));
    }

    let previous_state = pr.state.clone();
    let previous_draft = pr.is_draft;
    let previous_base = pr.base_branch.clone();
    let closed_at = pr.closed_at;
    let mut active: pull_request::ActiveModel = pr.into();
    let now = Utc::now();
    if let Some(title) = title {
        active.title = Set(title);
    }
    if let Some(body) = body {
        active.body = Set(Some(body));
    }
    if let Some(milestone_id) = milestone_id {
        active.milestone_id = Set(milestone_id);
    }
    if let Some(base) = new_base {
        active.base_branch = Set(base);
    }
    if let Some(draft) = is_draft {
        active.is_draft = Set(draft);
    }
    if let Some(state) = state {
        if state == "closed" {
            active.auto_merge_enabled = Set(false);
            active.auto_merge_strategy = Set(None);
            active.auto_merge_enabled_by_id = Set(None);
            active.auto_merge_enabled_at = Set(None);
            active.auto_merge_expected_head_sha = Set(None);
            if closed_at.is_none() {
                active.closed_at = Set(Some(now));
            }
        } else {
            active.closed_at = Set(None);
        }
        active.state = Set(state);
    }
    active.updated_at = Set(now);
    let updated = pull_request_ops::update(&txn, active).await?;
    if previous_draft != updated.is_draft {
        rg_db::ops::pr_event_ops::record(
            &txn,
            updated.repo_id,
            updated.id,
            Some(actor_id),
            if updated.is_draft {
                "pull_request_converted_to_draft"
            } else {
                "pull_request_marked_ready"
            },
            None,
            serde_json::json!({}),
        )
        .await?;
    }
    if previous_base != updated.base_branch {
        rg_db::ops::pr_event_ops::record(
            &txn,
            updated.repo_id,
            updated.id,
            Some(actor_id),
            "pull_request_base_changed",
            None,
            serde_json::json!({"from": previous_base, "to": updated.base_branch}),
        )
        .await?;
    }
    if previous_state != updated.state {
        let event_type = match updated.state.as_str() {
            "open" => "pull_request_reopened",
            "closed" => "pull_request_closed",
            _ => "pull_request_state_changed",
        };
        rg_db::ops::pr_event_ops::record(
            &txn,
            updated.repo_id,
            updated.id,
            Some(actor_id),
            event_type,
            None,
            serde_json::json!({"from": previous_state, "to": updated.state}),
        )
        .await?;
    }

    // Only an open PR that is now closed is a close worth announcing; a title
    // edit writes and delivers nothing.
    let closed_event = if previous_state == "open" && updated.state == "closed" {
        let close_payload = serde_json::json!({
            "id": updated.id,
            "repo_id": updated.repo_id,
            "number": updated.number,
            "title": updated.title,
            "state": updated.state,
        });
        let event_payload = serde_json::json!({
            "event": "pull_request.closed",
            "pull_request": close_payload,
        });
        crate::webhook::service::record_event_in_txn(
            &txn,
            updated.repo_id,
            "pull_request.closed",
            &event_payload,
        )
        .await?;
        Some(event_payload)
    } else {
        None
    };

    txn.commit()
        .await
        .context("db: commit PR update transaction")?;

    // Delivery happens after the commit, and a delivery failure never fails an
    // update that is already durable.
    if let Some(event_payload) = closed_event {
        if let Err(e) = crate::webhook::service::deliver_event(
            db,
            updated.repo_id,
            "pull_request.closed",
            &event_payload,
        )
        .await
        {
            tracing::warn!("Failed to deliver PR closed webhook: {e}");
        }
    }

    Ok(updated)
}

// ── Diff ────────────────────────────────────────────────────────────────

/// Diff result for a PR.
#[derive(Debug, serde::Serialize)]
pub struct PrDiff {
    pub base_branch: String,
    pub head_branch: String,
    pub files_changed: Vec<FileDiff>,
    pub stats: DiffStats,
}

#[derive(Debug, serde::Serialize)]
pub struct FileDiff {
    pub path: String,
    pub status: String, // added / modified / deleted / renamed
    pub additions: i64,
    pub deletions: i64,
    pub patch: Option<String>,
    pub lines: Vec<DiffLine>,
    pub patch_omitted: bool,
}

#[derive(Debug, serde::Serialize, PartialEq, Eq)]
pub struct DiffLine {
    /// meta / context / addition / deletion
    pub kind: String,
    pub content: String,
    pub old_line: Option<i64>,
    pub new_line: Option<i64>,
}

#[derive(Debug, serde::Serialize)]
pub struct DiffStats {
    pub total_additions: i64,
    pub total_deletions: i64,
    pub files_changed: i64,
}

#[derive(Debug, serde::Serialize)]
pub struct CompareCommit {
    pub sha: String,
    pub title: String,
}

#[derive(Debug, serde::Serialize)]
pub struct BranchComparison {
    pub base_sha: String,
    pub head_sha: String,
    pub commits: Vec<CompareCommit>,
    pub commits_truncated: bool,
    pub diff: PrDiff,
}

/// Read both branches at a fixed revision and preview the same changes as a PR.
pub fn compare_branches(
    repo_path: &std::path::Path,
    base: &str,
    head: &str,
) -> CoreResult<BranchComparison> {
    const COMMIT_LIMIT: usize = 50;
    let repository = gix::open(repo_path).context("failed to open repository for comparison")?;
    let base_id = comparison_branch(&repository, base)?;
    let head_id = comparison_branch(&repository, head)?;
    let walk = repository
        .rev_walk([head_id])
        .with_hidden([base_id])
        .all()
        .context("failed to walk comparison commits")?;
    let mut commits = Vec::with_capacity(COMMIT_LIMIT);
    let mut commits_truncated = false;
    for entry in walk {
        let id = entry.context("failed to walk comparison commit")?.id;
        if commits.len() == COMMIT_LIMIT {
            commits_truncated = true;
            break;
        }
        let commit = repository
            .find_commit(id)
            .context("failed to read comparison commit")?;
        let message = commit
            .message_raw()
            .context("failed to read commit title")?;
        commits.push(CompareCommit {
            sha: id.to_string(),
            title: message
                .to_string()
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned(),
        });
    }
    Ok(BranchComparison {
        base_sha: base_id.to_string(),
        head_sha: head_id.to_string(),
        commits,
        commits_truncated,
        diff: diff_same_repo_snapshot(repo_path, &repository, base, head, base_id, head_id)?,
    })
}

fn comparison_branch(repository: &gix::Repository, branch: &str) -> CoreResult<gix::ObjectId> {
    let name = format!("refs/heads/{branch}");
    gix::refs::FullName::try_from(name.as_str())
        .map_err(|_| CoreError::invalid_input("invalid branch name"))?;
    Ok(resolve_ref_for_diff(repository, &name)?.detach())
}

/// Compute the diff between base and head branches using `git diff`.
/// Supports cross-repository (fork) PRs.
///
/// Gix tree-diff operations are offloaded to `spawn_blocking` to avoid
/// blocking the tokio async runtime.
pub async fn compute_diff(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<PrDiff> {
    let pr = get_pr(db, owner, repo_name, number).await?;
    let base_repo_path = repo_root.join(format!("{}/{}.git", owner, repo_name));

    if !base_repo_path.exists() {
        return Err(CoreError::internal(format!(
            "repository path does not exist: {:?}",
            base_repo_path
        )));
    }

    // For fork PRs, fetch the head branch into the target repo first
    if let Some(head_repo_id) = pr.head_repo_id {
        let head_repo = repo_entity::Entity::find_by_id(head_repo_id)
            .one(db)
            .await
            .context("failed to find head repository")?
            .context("head repository not found")?;
        let head_owner = user_ops::find_by_id(db, head_repo.owner_id)
            .await?
            .context("head repo owner not found")?;
        let head_repo_path =
            repo_root.join(format!("{}/{}.git", head_owner.username, head_repo.name));

        if head_repo_path.exists() {
            let local_ref = format!("refs/forks/{}/{}", head_owner.username, pr.head_branch);
            let head_tip = format!("refs/heads/{}", pr.head_branch);

            // gix-native fork fetch: copy objects in-process, then point the
            // local fork ref at the head branch tip.
            let fetch_dir = base_repo_path.clone();
            let fetch_tip = head_tip.clone();
            let fetch_source = head_repo_path.clone();
            let fetched_tip = tokio::task::spawn_blocking(move || {
                rg_git::ops::copy_objects_from_source(&fetch_source, &fetch_tip, &fetch_dir)
            })
            .await
            .map_err(|error| CoreError::internal(format!("fork fetch task failed: {error}")))?;
            match fetched_tip {
                Ok(tip) => {
                    if let Err(error) =
                        rg_git::ops::update_ref(&base_repo_path, &local_ref, &tip, "fork fetch")
                    {
                        tracing::warn!("failed to update fork ref (non-fatal): {error}");
                    }
                }
                Err(error) => {
                    tracing::warn!("fetch of fork branch failed (non-fatal): {error}");
                }
            }

            // Compute diff inside spawn_blocking (CPU-intensive gix tree-diff)
            let base_path = base_repo_path.clone();
            let pr_clone = pr.clone();
            let local_ref = local_ref.clone();
            return tokio::task::spawn_blocking(move || {
                compute_cross_repo_diff(&base_path, &pr_clone.base_branch, &local_ref, &pr_clone)
            })
            .await
            .map_err(|e| CoreError::internal(format!("spawn_blocking task failed: {}", e)))?;
        }
    }

    // Same-repo diff — offload to spawn_blocking
    let base_path = base_repo_path.clone();
    let pr_clone = pr.clone();
    tokio::task::spawn_blocking(move || compute_same_repo_diff(&base_path, &pr_clone))
        .await
        .map_err(|e| CoreError::internal(format!("spawn_blocking task failed: {}", e)))?
}

/// Compute diff for same-repo PR.
fn compute_same_repo_diff(repo_path: &std::path::Path, pr: &PullRequest) -> CoreResult<PrDiff> {
    let repository = gix::open(repo_path).context("failed to open repository for PR diff")?;
    let base = comparison_branch(&repository, &pr.base_branch)?;
    let head = comparison_branch(&repository, &pr.head_branch)?;
    diff_same_repo_snapshot(
        repo_path,
        &repository,
        &pr.base_branch,
        &pr.head_branch,
        base,
        head,
    )
}

fn diff_same_repo_snapshot(
    repo_path: &std::path::Path,
    repository: &gix::Repository,
    base_branch: &str,
    head_branch: &str,
    base: gix::ObjectId,
    head: gix::ObjectId,
) -> CoreResult<PrDiff> {
    let merge_base = repository
        .merge_base(base, head)
        .context("failed to compute the common ancestor")?
        .ok_or_else(|| CoreError::invalid_input("branches do not have a common ancestor"))?
        .to_string();
    let head = head.to_string();
    let (mut files, stats) = gix_diff_numstat(repo_path, merge_base.clone(), head.clone())?;
    if !files.is_empty() {
        let patch = super::gix_patch::unified_patch(repo_path, &merge_base, &head)
            .map_err(CoreError::internal)?;
        attach_patches(&mut files, &String::from_utf8_lossy(&patch));
    }
    Ok(PrDiff {
        base_branch: base_branch.to_owned(),
        head_branch: head_branch.to_owned(),
        stats,
        files_changed: files,
    })
}

/// Compute diff for cross-repo (fork) PR using a fetched ref.
fn compute_cross_repo_diff(
    repo_path: &std::path::Path,
    base_branch: &str,
    fork_ref: &str,
    pr: &PullRequest,
) -> CoreResult<PrDiff> {
    // Use gix tree-diff for numstat (files_changed + per-file additions/deletions)
    let (files_changed, stats) = gix_diff_numstat(
        repo_path,
        format!("refs/heads/{}", base_branch),
        fork_ref.to_string(),
    )?;

    // Unified diff patch via gix blob-diff（与 `git diff` 字节级对拍通过，见 gix_patch.rs）
    let patch_bytes = super::gix_patch::unified_patch(repo_path, base_branch, fork_ref)
        .map_err(CoreError::internal)?;
    let patch_text = String::from_utf8_lossy(&patch_bytes);

    let mut files = files_changed;
    attach_patches(&mut files, &patch_text);

    Ok(PrDiff {
        base_branch: pr.base_branch.clone(),
        head_branch: pr.head_branch.clone(),
        stats,
        files_changed: files,
    })
}

fn attach_patches(files: &mut [FileDiff], unified_diff: &str) {
    let patches = split_unified_diff(unified_diff);
    for file in files {
        if let Some(patch) = patches.get(&file.path) {
            file.lines = parse_diff_lines(patch);
            file.patch = Some(patch.clone());
        }
    }
}

fn split_unified_diff(unified_diff: &str) -> HashMap<String, String> {
    let mut patches = HashMap::new();
    let mut current_path: Option<String> = None;
    let mut current_patch = String::new();
    let mut in_hunk = false;

    let flush =
        |path: &mut Option<String>, patch: &mut String, patches: &mut HashMap<String, String>| {
            if let Some(path) = path.take() {
                patches.insert(path, std::mem::take(patch));
            }
        };

    for line in unified_diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            flush(&mut current_path, &mut current_patch, &mut patches);
            in_hunk = false;
            let header = line.trim_end();
            current_path = header
                .split_whitespace()
                .nth(3)
                .map(|path| path.trim_start_matches("b/").trim_matches('"').to_string());
        } else if line.starts_with("@@ ") {
            in_hunk = true;
        } else if let Some(path) = line
            .strip_prefix("+++ ")
            .map(str::trim)
            .filter(|&path| !in_hunk && path != "/dev/null")
        {
            current_path = Some(path.trim_start_matches("b/").trim_matches('"').to_string());
        }
        if current_path.is_some() {
            current_patch.push_str(line);
        }
    }
    flush(&mut current_path, &mut current_patch, &mut patches);
    patches
}

pub(super) fn parse_diff_lines(patch: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let mut old_line = None;
    let mut new_line = None;

    for raw_line in patch.lines() {
        if raw_line.starts_with("@@ ") {
            if let Some((old, new)) = parse_hunk_header(raw_line) {
                old_line = Some(old);
                new_line = Some(new);
            }
            lines.push(DiffLine {
                kind: "meta".into(),
                content: raw_line.into(),
                old_line: None,
                new_line: None,
            });
        } else if old_line.is_some() && raw_line.starts_with('+') {
            let line_number = new_line;
            new_line = new_line.map(|line| line + 1);
            lines.push(DiffLine {
                kind: "addition".into(),
                content: raw_line[1..].into(),
                old_line: None,
                new_line: line_number,
            });
        } else if old_line.is_some() && raw_line.starts_with('-') {
            let line_number = old_line;
            old_line = old_line.map(|line| line + 1);
            lines.push(DiffLine {
                kind: "deletion".into(),
                content: raw_line[1..].into(),
                old_line: line_number,
                new_line: None,
            });
        } else if old_line.is_some() && raw_line.starts_with(' ') {
            let previous_old = old_line;
            let previous_new = new_line;
            old_line = old_line.map(|line| line + 1);
            new_line = new_line.map(|line| line + 1);
            lines.push(DiffLine {
                kind: "context".into(),
                content: raw_line[1..].into(),
                old_line: previous_old,
                new_line: previous_new,
            });
        } else {
            lines.push(DiffLine {
                kind: "meta".into(),
                content: raw_line.into(),
                old_line: None,
                new_line: None,
            });
        }
    }
    lines
}

fn parse_hunk_header(header: &str) -> Option<(i64, i64)> {
    let mut fields = header.split_whitespace();
    (fields.next()? == "@@").then_some(())?;
    let old = fields.next()?.strip_prefix('-')?;
    let new = fields.next()?.strip_prefix('+')?;
    Some((parse_range_start(old)?, parse_range_start(new)?))
}

fn parse_range_start(range: &str) -> Option<i64> {
    range.split(',').next()?.parse().ok()
}

/// Resolve a full ref name for a diff, telling "the ref does not exist" (a
/// missing branch the caller can see) apart from a real repository failure.
fn resolve_ref_for_diff<'repo>(
    repo: &'repo gix::Repository,
    name: &str,
) -> CoreResult<gix::Id<'repo>> {
    match repo.rev_parse_single(name) {
        Ok(id) => Ok(id),
        Err(error) => match repo.try_find_reference(name) {
            Ok(None) => Err(CoreError::not_found(format!("ref not found: {name}"))),
            _ => Err(CoreError::internal(format!(
                "failed to resolve {name}: {error}"
            ))),
        },
    }
}

/// Compute per-file diff statistics using gix tree-to-tree diff.
///
/// Replaces `git diff --numstat` with native gix tree-diff + per-blob line counting.
/// Returns file-level additions/deletions/status + aggregated totals.
///
/// On failure (e.g. missing refs), falls back with a generic error — the caller
/// should handle gracefully.
fn gix_diff_numstat(
    repo_path: &std::path::Path,
    old_ref: String,
    new_ref: String,
) -> CoreResult<(Vec<FileDiff>, DiffStats)> {
    use gix::bstr::ByteSlice;

    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;

    let old_id = resolve_ref_for_diff(&repo, &old_ref)?;
    let new_id = resolve_ref_for_diff(&repo, &new_ref)?;

    // If refs point to the same tree, there are no changes
    if old_id == new_id {
        return Ok((
            vec![],
            DiffStats {
                total_additions: 0,
                total_deletions: 0,
                files_changed: 0,
            },
        ));
    }

    let old_tree = old_id
        .object()
        .context("failed to get object for old ref")?
        .peel_to_tree()
        .map_err(|_| CoreError::internal(format!("{} is not a tree-ish", old_ref)))?;
    let new_tree = new_id
        .object()
        .context("failed to get object for new ref")?
        .peel_to_tree()
        .map_err(|_| CoreError::internal(format!("{} is not a tree-ish", new_ref)))?;

    let mut platform = old_tree
        .changes()
        .context("failed to create tree diff platform")?;
    platform.options(|opts| {
        opts.track_rewrites(None);
    });

    let mut files = Vec::new();
    let mut total_additions = 0i64;
    let mut total_deletions = 0i64;

    let mut resource_cache = repo
        .diff_resource_cache(
            gix::diff::blob::pipeline::Mode::ToGit,
            gix::diff::blob::pipeline::WorktreeRoots::default(),
        )
        .context("failed to create diff resource cache")?;

    let file_count;
    {
        let files_ref = &mut files;
        let total_add_ref = &mut total_additions;
        let total_del_ref = &mut total_deletions;

        platform
            .for_each_to_obtain_tree(
                &new_tree,
                // gix 0.90 requires the callback to return `gix::Result<Action>`
                // (`Action = ControlFlow<()>`) instead of an anyhow error.
                |change| -> std::result::Result<gix::object::tree::diff::Action, gix::Error> {
                    if super::gix_patch::is_tree_change(&change) {
                        return Ok(std::ops::ControlFlow::Continue(()));
                    }
                    let location = change.location().to_str_lossy().to_string();

                    let (additions, deletions) = change
                        .diff(&mut resource_cache)
                        .ok()
                        .and_then(|mut p| p.line_counts().ok().flatten())
                        .map(|c| (c.insertions as i64, c.removals as i64))
                        .unwrap_or((0, 0));

                    let status = match &change {
                        gix::object::tree::diff::Change::Addition { .. } => "added",
                        gix::object::tree::diff::Change::Deletion { .. } => "deleted",
                        _ => "modified",
                    };

                    *total_add_ref += additions;
                    *total_del_ref += deletions;

                    files_ref.push(FileDiff {
                        path: location,
                        status: status.to_string(),
                        additions,
                        deletions,
                        patch: None,
                        lines: Vec::new(),
                        patch_omitted: false,
                    });

                    resource_cache.clear_resource_cache_keep_allocation();
                    Ok(std::ops::ControlFlow::Continue(()))
                },
            )
            .map_err(|e| CoreError::internal(format!("tree-diff failed: {e}")))?;

        file_count = files.len() as i64;
    }

    Ok((
        files,
        DiffStats {
            total_additions,
            total_deletions,
            files_changed: file_count,
        },
    ))
}

// ── Merge ───────────────────────────────────────────────────────────────

/// Merge strategy for a PR.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeStrategy {
    Merge,
    Squash,
    Rebase,
}

impl MergeStrategy {
    pub fn parse(value: &str) -> CoreResult<Self> {
        match value {
            "merge" => Ok(Self::Merge),
            "squash" => Ok(Self::Squash),
            "rebase" => Ok(Self::Rebase),
            _ => Err(CoreError::InvalidInput(
                "invalid merge strategy, use: merge, squash, rebase".into(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

#[derive(Debug, serde::Serialize)]
pub struct AutoMergeOutcome {
    /// disabled / pending / merged / canceled
    pub status: String,
    pub reason: Option<String>,
    pub merge: Option<MergeResult>,
    /// The head commit auto-merge is bound to, or null when unbound.
    pub expected_head_sha: Option<String>,
}

/// Normalize an explicitly bound expected head commit: full 40-hex SHA.
pub fn normalize_expected_head(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 40 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(trimmed.to_ascii_lowercase())
    } else {
        Err(CoreError::InvalidInput(format!(
            "expected head must be a full 40-character commit SHA, got {raw:?}"
        )))
    }
}

pub async fn enable_auto_merge(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    strategy: MergeStrategy,
    actor_id: i64,
) -> CoreResult<PullRequest> {
    enable_auto_merge_with_expected_head(
        db, None, owner, repo_name, number, strategy, actor_id, None,
    )
    .await
}

/// Enable auto-merge, optionally bound to one head commit. When bound, the
/// commit must still be the live head at binding time; a later push cancels
/// the auto-merge instead of merging the new commit.
#[allow(clippy::too_many_arguments)]
pub async fn enable_auto_merge_with_expected_head(
    db: &DatabaseConnection,
    repo_root: Option<&std::path::Path>,
    owner: &str,
    repo_name: &str,
    number: i64,
    strategy: MergeStrategy,
    actor_id: i64,
    expected_head_sha: Option<&str>,
) -> CoreResult<PullRequest> {
    let pr = get_pr(db, owner, repo_name, number).await?;
    if pr.state != "open" {
        return Err(CoreError::conflict(
            "auto-merge can only be enabled for an open pull request",
        ));
    }
    if pr.is_draft {
        return Err(CoreError::conflict(
            "auto-merge cannot be enabled for a draft pull request",
        ));
    }
    if let Some(entry) = rg_db::ops::merge_queue_ops::find_by_pr(db, pr.id).await? {
        if entry.status == "running" {
            return Err(CoreError::Conflict(
                "cannot enable auto-merge while the merge queue is processing this PR".into(),
            ));
        }
        if entry.status == "queued" {
            rg_db::ops::merge_queue_ops::cancel(db, pr.id).await?;
        }
    }
    let bound = match expected_head_sha {
        Some(raw) => {
            let expected = normalize_expected_head(raw)?;
            let root = repo_root.ok_or_else(|| {
                CoreError::internal("repository root is required to bind an expected head")
            })?;
            let live = live_head_sha(db, root, owner, repo_name, &pr).await?;
            if live.as_deref() != Some(expected.as_str()) {
                return Err(CoreError::Conflict(format!(
                    "the head branch is at {live:?}, not at the expected {expected}"
                )));
            }
            Some(expected)
        }
        None => None,
    };
    let mut active: pull_request::ActiveModel = pr.into();
    active.auto_merge_enabled = Set(true);
    active.auto_merge_strategy = Set(Some(strategy.as_str().to_string()));
    active.auto_merge_enabled_by_id = Set(Some(actor_id));
    active.auto_merge_enabled_at = Set(Some(Utc::now()));
    active.auto_merge_expected_head_sha = Set(bound.clone());
    active.updated_at = Set(Utc::now());
    let updated = pull_request_ops::update(db, active).await?;
    rg_db::ops::pr_event_ops::record(
        db,
        updated.repo_id,
        updated.id,
        Some(actor_id),
        "auto_merge_enabled",
        None,
        serde_json::json!({"strategy": strategy.as_str(), "expected_head_sha": bound}),
    )
    .await?;
    Ok(updated)
}

pub async fn disable_auto_merge(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    actor_id: i64,
) -> CoreResult<PullRequest> {
    let pr = get_pr(db, owner, repo_name, number).await?;
    let was_enabled = pr.auto_merge_enabled;
    let mut active: pull_request::ActiveModel = pr.into();
    active.auto_merge_enabled = Set(false);
    active.auto_merge_strategy = Set(None);
    active.auto_merge_enabled_by_id = Set(None);
    active.auto_merge_enabled_at = Set(None);
    active.auto_merge_expected_head_sha = Set(None);
    active.updated_at = Set(Utc::now());
    let updated = pull_request_ops::update(db, active).await?;
    if was_enabled {
        rg_db::ops::pr_event_ops::record(
            db,
            updated.repo_id,
            updated.id,
            Some(actor_id),
            "auto_merge_disabled",
            None,
            serde_json::json!({}),
        )
        .await?;
    }
    Ok(updated)
}

/// Attempt an enabled auto-merge. Unsatisfied protection rules are returned as
/// a pending outcome, while actual Git/DB failures remain errors.
pub async fn try_auto_merge(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<AutoMergeOutcome> {
    try_auto_merge_pinned(db, repo_root, owner, repo_name, number, None).await
}

/// [`try_auto_merge`], pinned to the head commit the caller evaluated.
///
/// Without `expected_head` the head recorded on the pull request at the moment
/// the protection rules were checked is used, so the merge is built from the
/// commit those rules were satisfied by -- not from whatever the branch points
/// at when the merge finally runs.
async fn try_auto_merge_pinned(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    owner: &str,
    repo_name: &str,
    number: i64,
    expected_head: Option<&str>,
) -> CoreResult<AutoMergeOutcome> {
    let pr = get_pr(db, owner, repo_name, number).await?;
    crate::repo::service::ensure_repo_writable(db, pr.repo_id).await?;
    if !pr.auto_merge_enabled {
        return Ok(AutoMergeOutcome {
            status: "disabled".into(),
            reason: None,
            merge: None,
            expected_head_sha: pr.auto_merge_expected_head_sha,
        });
    }
    if pr.state != "open" || pr.is_draft {
        return Ok(AutoMergeOutcome {
            status: "pending".into(),
            reason: Some("pull request is not open and ready for review".into()),
            merge: None,
            expected_head_sha: pr.auto_merge_expected_head_sha,
        });
    }
    // The gates are judged against the stored head, but only after checking that
    // the branch is still there. An unreadable tip is not a stale one: it is
    // reported where the merge itself reads the ref.
    let live_head = live_head_sha(db, repo_root, owner, repo_name, &pr).await?;
    let bound = pr.auto_merge_expected_head_sha.clone();
    if let Some(bound) = &bound {
        if live_head.as_deref() != Some(bound.as_str()) {
            cancel_bound_auto_merge(
                db,
                &pr,
                bound,
                live_head.as_deref(),
                "expected_head_changed",
            )
            .await?;
            return Ok(AutoMergeOutcome {
                status: "canceled".into(),
                reason: Some(format!(
                    "auto-merge was bound to head commit {bound} but the head is now {}; it was canceled and nothing was merged",
                    live_head.as_deref().unwrap_or("gone")
                )),
                merge: None,
                expected_head_sha: Some(bound.clone()),
            });
        }
    }
    let evaluated_head = bound
        .clone()
        .or_else(|| expected_head.map(str::to_string))
        .or_else(|| pr.head_sha.clone());
    match crate::branch_protection::service::check_merge_allowed(
        db,
        pr.repo_id,
        &pr.base_branch,
        pr.id,
        live_head.as_deref(),
    )
    .await
    {
        Ok(()) => {}
        // An unsatisfied protection rule is an expected "not yet" outcome;
        // anything else (database failure, missing PR) is a real error and
        // must not be reported to the client as a protection reason.
        Err(CoreError::Forbidden(reason)) => {
            return Ok(AutoMergeOutcome {
                status: "pending".into(),
                reason: Some(reason),
                merge: None,
                expected_head_sha: bound,
            });
        }
        Err(error) => return Err(error),
    }

    let strategy = MergeStrategy::parse(
        pr.auto_merge_strategy
            .as_deref()
            .context("auto-merge strategy is missing")?,
    )?;
    if !pull_request_ops::claim_auto_merge(db, pr.id).await? {
        return Ok(AutoMergeOutcome {
            status: "pending".into(),
            reason: Some("another automatic merge attempt is already running".into()),
            merge: None,
            expected_head_sha: bound,
        });
    }
    let merge = match merge_pr_expecting_head(
        db,
        repo_root,
        owner,
        repo_name,
        number,
        strategy,
        evaluated_head.as_deref(),
    )
    .await
    {
        Ok(merge) => merge,
        // The branch moved after the rules were checked: not a failure, just
        // not this commit. Auto-merge stays enabled and the next push
        // re-evaluates it.
        Err(MergeError::HeadMoved { current, expected }) => {
            if let Some(bound) = &bound {
                cancel_bound_auto_merge(
                    db,
                    &pr,
                    bound,
                    current.as_deref(),
                    "expected_head_changed",
                )
                .await?;
                tracing::info!(
                    pr_id = pr.id,
                    ?current,
                    %bound,
                    "bound auto-merge canceled: the head branch moved after it was evaluated"
                );
                return Ok(AutoMergeOutcome {
                    status: "canceled".into(),
                    reason: Some(format!(
                        "auto-merge was bound to head commit {bound} but the head moved to {}; it was canceled and nothing was merged",
                        current.as_deref().unwrap_or("gone")
                    )),
                    merge: None,
                    expected_head_sha: Some(bound.clone()),
                });
            }
            if let Err(restore_error) = pull_request_ops::restore_auto_merge(db, pr.id).await {
                tracing::error!(pr_id = pr.id, %restore_error, "failed to restore auto-merge after a moved head");
            }
            tracing::info!(
                pr_id = pr.id,
                ?current,
                %expected,
                "auto-merge skipped: the head branch moved after it was evaluated"
            );
            return Ok(AutoMergeOutcome {
                status: "pending".into(),
                reason: Some(
                    "the head branch moved after the merge was evaluated; it will be re-evaluated on the next push"
                        .into(),
                ),
                merge: None,
                expected_head_sha: None,
            });
        }
        Err(MergeError::Core(error)) => {
            if let Err(restore_error) = pull_request_ops::restore_auto_merge(db, pr.id).await {
                tracing::error!(pr_id = pr.id, %restore_error, "failed to restore auto-merge after merge error");
            }
            return Err(error);
        }
    };
    Ok(AutoMergeOutcome {
        status: "merged".into(),
        reason: None,
        merge: Some(merge),
        expected_head_sha: bound,
    })
}

/// Turn auto-merge off because a bound head commit moved, recording why.
async fn cancel_bound_auto_merge(
    db: &DatabaseConnection,
    pr: &PullRequest,
    bound: &str,
    current: Option<&str>,
    reason_code: &str,
) -> CoreResult<()> {
    let mut active: pull_request::ActiveModel = pr.clone().into();
    active.auto_merge_enabled = Set(false);
    active.auto_merge_strategy = Set(None);
    active.auto_merge_enabled_by_id = Set(None);
    active.auto_merge_enabled_at = Set(None);
    active.auto_merge_expected_head_sha = Set(None);
    active.updated_at = Set(Utc::now());
    let updated = pull_request_ops::update(db, active).await?;
    rg_db::ops::pr_event_ops::record(
        db,
        updated.repo_id,
        updated.id,
        None,
        "auto_merge_canceled",
        None,
        serde_json::json!({
            "reason": reason_code,
            "expected_head_sha": bound,
            "current_sha": current,
        }),
    )
    .await?;
    Ok(())
}

/// Attempt every enabled PR whose source now points at this commit. Used by
/// push and CI-completion hooks for same-repository and fork pull requests.
pub async fn try_auto_merges_for_head_commit(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    source_repo_id: i64,
    commit_sha: &str,
) -> CoreResult<Vec<AutoMergeOutcome>> {
    let prs =
        pull_request_ops::list_auto_merge_for_head_commit(db, source_repo_id, commit_sha).await?;
    let mut outcomes = Vec::with_capacity(prs.len());
    for pr in prs {
        let repository = repo_entity::Entity::find_by_id(pr.repo_id)
            .one(db)
            .await
            .context("failed to find auto-merge target repository")?
            .context("auto-merge target repository not found")?;
        let namespace = repository_namespace(db, &repository).await?;
        match try_auto_merge_pinned(
            db,
            repo_root,
            &namespace,
            &repository.name,
            pr.number,
            Some(commit_sha),
        )
        .await
        {
            Ok(outcome) => outcomes.push(outcome),
            Err(error) => tracing::warn!(pr_id = pr.id, %error, "automatic merge attempt failed"),
        }
    }
    Ok(outcomes)
}

/// Result of a merge operation.
#[derive(Debug, serde::Serialize)]
pub struct MergeResult {
    pub merge_commit_sha: String,
    pub strategy: String,
}

/// Why a merge that was pinned to an expected head commit did not happen.
#[derive(Debug)]
pub enum MergeError {
    /// The head branch is at `current` (`None`: gone), not at the commit the
    /// caller reviewed. Nothing was merged.
    HeadMoved {
        current: Option<String>,
        expected: String,
    },
    Core(CoreError),
}

impl From<CoreError> for MergeError {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

impl From<anyhow::Error> for MergeError {
    fn from(error: anyhow::Error) -> Self {
        Self::Core(CoreError::from(error))
    }
}

impl From<MergeError> for CoreError {
    fn from(error: MergeError) -> Self {
        match error {
            MergeError::Core(core) => core,
            MergeError::HeadMoved { current, expected } => CoreError::Conflict(format!(
                "the head branch is at {current:?}, not at the expected {expected}"
            )),
        }
    }
}

/// Merge a pull request using the specified strategy.
/// Supports cross-repository (fork) PRs by fetching the head branch first.
///
/// Gix merge operations (tree merge, commit creation) are offloaded to
/// `spawn_blocking` to avoid blocking the tokio async runtime.
pub async fn merge_pr(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    owner: &str,
    repo_name: &str,
    number: i64,
    strategy: MergeStrategy,
) -> CoreResult<MergeResult> {
    merge_pr_expecting_head(db, repo_root, owner, repo_name, number, strategy, None)
        .await
        .map_err(CoreError::from)
}

/// [`merge_pr`], optionally pinned to the head commit the caller reviewed.
///
/// With `expected_head`, the merge is built from exactly that commit, and it only
/// happens if the head branch is still there: the check and the merge read the
/// same commit id, so a push that lands after the caller's own check cannot make
/// the server merge something the caller never saw (it fails with
/// [`MergeError::HeadMoved`] instead).
pub async fn merge_pr_expecting_head(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    owner: &str,
    repo_name: &str,
    number: i64,
    strategy: MergeStrategy,
    expected_head: Option<&str>,
) -> Result<MergeResult, MergeError> {
    let mut pr = get_pr(db, owner, repo_name, number).await?;
    crate::repo::service::ensure_repo_writable(db, pr.repo_id)
        .await
        .map_err(MergeError::Core)?;

    if pr.state == "merging"
        && pull_request_ops::recover_stale_merge_claim(
            db,
            pr.id,
            Utc::now() - chrono::Duration::minutes(30),
        )
        .await?
    {
        pr = get_pr(db, owner, repo_name, number).await?;
    }

    // The same gates the merge-readiness preview reports, in the order the merge
    // has always checked them.
    use crate::branch_protection::merge_gates::{draft_gate, state_gate};
    if let Some(refusal) = state_gate(&pr).state_refusal() {
        return Err(refusal.into());
    }
    if let Some(refusal) = draft_gate(&pr).state_refusal() {
        return Err(refusal.into());
    }

    if !pull_request_ops::claim_merge(db, pr.id).await? {
        if let Some(current) = pull_request_ops::find_by_id(db, pr.id).await? {
            if let Some(refusal) = state_gate(&current)
                .state_refusal()
                .or_else(|| draft_gate(&current).state_refusal())
            {
                return Err(refusal.into());
            }
        }
        return Err(
            CoreError::Conflict("another merge attempt is already in progress".into()).into(),
        );
    }

    let result = merge_claimed_pr(
        db,
        repo_root,
        owner,
        repo_name,
        pr.clone(),
        strategy,
        expected_head,
    )
    .await;
    if result.is_err() {
        if let Err(error) = pull_request_ops::restore_merge_claim(db, pr.id).await {
            tracing::error!(pr_id = pr.id, %error, "failed to restore PR merge state");
        }
    }
    result
}

/// The commit the pull request's head branch is at right now (`None` when the
/// branch no longer exists), read from the repository that holds it: the fork
/// for a fork PR, otherwise the target repository. This is the live tip, which
/// can be ahead of the stored `head_sha` until the next sync.
pub async fn live_head_sha(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    owner: &str,
    repo_name: &str,
    pr: &PullRequest,
) -> CoreResult<Option<String>> {
    let head_path = match pr.head_repo_id {
        Some(head_repo_id) => {
            let head_repo = repo_entity::Entity::find_by_id(head_repo_id)
                .one(db)
                .await
                .context("failed to find head repository")?
                .context("head repository not found")?;
            let namespace = repository_namespace(db, &head_repo).await?;
            repo_root.join(format!("{}/{}.git", namespace, head_repo.name))
        }
        None => repo_root.join(format!("{}/{}.git", owner, repo_name)),
    };
    if !head_path.exists() {
        return Ok(None);
    }
    Ok(
        rg_git::ops::try_rev_parse(&head_path, &format!("refs/heads/{}", pr.head_branch))
            .ok()
            .flatten(),
    )
}

/// Publish `refs/pull/<number>/head` for `pr` in the repository the pull request
/// targets, pointing at `head_sha`.
///
/// For a fork pull request the head branch lives in the fork, so its objects are
/// copied into the target repository first; otherwise the ref would dangle (or,
/// as it once did, be written into the fork under the target's pull-request
/// number). The ref keeps the head reachable after the head branch is deleted.
pub async fn publish_head_ref(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    pr: &PullRequest,
    head_sha: &str,
) -> CoreResult<()> {
    let target = repo_entity::Entity::find_by_id(pr.repo_id)
        .one(db)
        .await
        .context("failed to find target repository")?
        .context("target repository not found")?;
    let namespace = repository_namespace(db, &target).await?;
    let target_path = repo_root.join(format!("{}/{}.git", namespace, target.name));
    let fork_source = match pr.head_repo_id {
        Some(head_repo_id) => {
            let head_repo = repo_entity::Entity::find_by_id(head_repo_id)
                .one(db)
                .await
                .context("failed to find head repository")?
                .context("head repository not found")?;
            let namespace = repository_namespace(db, &head_repo).await?;
            Some(repo_root.join(format!("{}/{}.git", namespace, head_repo.name)))
        }
        None => None,
    };
    let refname = format!("refs/pull/{}/head", pr.number);
    let sha = head_sha.to_string();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        if let Some(source) = fork_source {
            rg_git::ops::copy_objects_from_source(&source, &sha, &target_path)?;
        }
        rg_git::ops::update_ref(&target_path, &refname, &sha, "pull request head")
    })
    .await
    .map_err(|error| anyhow::anyhow!("publishing the pull-request head was interrupted: {error}"))?
    .map_err(CoreError::from)?;
    Ok(())
}

async fn merge_claimed_pr(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    owner: &str,
    repo_name: &str,
    pr: PullRequest,
    strategy: MergeStrategy,
    expected_head: Option<&str>,
) -> Result<MergeResult, MergeError> {
    let repo_path = repo_root.join(format!("{}/{}.git", owner, repo_name));
    if !repo_path.exists() {
        return Err(CoreError::internal(format!(
            "repository path does not exist: {:?}",
            repo_path
        ))
        .into());
    }

    // For fork PRs, fetch head branch into target repo
    if let Some(head_repo_id) = pr.head_repo_id {
        let head_repo = repo_entity::Entity::find_by_id(head_repo_id)
            .one(db)
            .await
            .context("failed to find head repository")?
            .context("head repository not found")?;
        let head_namespace = repository_namespace(db, &head_repo).await?;
        let head_repo_path = repo_root.join(format!("{}/{}.git", head_namespace, head_repo.name));

        if head_repo_path.exists() {
            ensure_branch_exists(&head_repo_path, &pr.head_branch, "head")?;
            let local_ref = format!("refs/forks/{}/{}", head_namespace, pr.head_branch);
            let head_tip = format!("refs/heads/{}", pr.head_branch);

            // gix-native fork fetch: copy objects in-process, then point the
            // local fork ref at the head branch tip.
            let fetch_dir = repo_path.clone();
            let fetch_tip = head_tip.clone();
            let fetch_source = head_repo_path.clone();
            let fetched_tip = tokio::task::spawn_blocking(move || {
                rg_git::ops::copy_objects_from_source(&fetch_source, &fetch_tip, &fetch_dir)
            })
            .await
            .map_err(|error| CoreError::internal(format!("fork fetch task failed: {error}")))?;
            match fetched_tip {
                Ok(tip) => {
                    // The merge below is built from this ref, i.e. from `tip`, so
                    // checking it here is checking what gets merged.
                    if let Some(expected) = expected_head {
                        if tip != expected {
                            return Err(MergeError::HeadMoved {
                                current: Some(tip),
                                expected: expected.to_string(),
                            });
                        }
                    }
                    rg_git::ops::update_ref(&repo_path, &local_ref, &tip, "fork fetch").map_err(
                        |error| CoreError::internal(format!("failed to update fork ref: {error}")),
                    )?;
                }
                Err(error) => {
                    return Err(CoreError::internal(format!(
                        "failed to fetch fork branch: {error}"
                    ))
                    .into());
                }
            }

            // Merge and cleanup in spawn_blocking (CPU-intensive gix merge)
            let merge_ref = format!("refs/forks/{}/{}", head_namespace, pr.head_branch);
            let merge_commit_sha = {
                let repo_path = repo_path.clone();
                let pr = pr.clone();
                let merge_ref = merge_ref.clone();
                tokio::task::spawn_blocking(move || -> CoreResult<String> {
                    ensure_branch_exists(&repo_path, &pr.base_branch, "base")?;
                    let sha = merge_from_ref(&repo_path, &pr, &merge_ref, strategy)?;
                    // Clean up fetched ref
                    if let Err(e) = gix_delete_ref(&repo_path, &merge_ref) {
                        tracing::warn!("failed to clean up fork ref '{}': {}", merge_ref, e);
                    }
                    Ok(sha)
                })
                .await
                .map_err(|e| CoreError::internal(format!("spawn_blocking task failed: {}", e)))??
            };

            return Ok(update_pr_merged(db, pr, merge_commit_sha, strategy).await?);
        }
    }

    // Same-repo merge — offload gix merge operations to spawn_blocking
    let expected = expected_head.map(str::to_string);
    let merge_commit_sha = {
        let repo_path = repo_path.clone();
        let pr = pr.clone();
        tokio::task::spawn_blocking(move || -> Result<String, MergeError> {
            // Pinned to a reviewed commit: the head must still be exactly there,
            // and the merge is then built from that commit id, not from the branch
            // name, so a push that lands a moment later is not merged either.
            if let Some(expected) = expected {
                let current = rg_git::ops::try_rev_parse(
                    &repo_path,
                    &format!("refs/heads/{}", pr.head_branch),
                )
                .map_err(CoreError::from)?;
                if current.as_deref() != Some(expected.as_str()) {
                    return Err(MergeError::HeadMoved { current, expected });
                }
                // Every strategy writes the result to the base branch now, so
                // its absence is a state conflict, not an internal failure.
                ensure_branch_exists(&repo_path, &pr.base_branch, "base")?;
                return Ok(merge_from_ref(&repo_path, &pr, &expected, strategy)?);
            }
            // The head branch may have been deleted after the PR was opened;
            // that is a state conflict, not a server fault.
            ensure_branch_exists(&repo_path, &pr.head_branch, "head")?;
            ensure_branch_exists(&repo_path, &pr.base_branch, "base")?;
            Ok(match strategy {
                MergeStrategy::Merge => do_merge_commit(&repo_path, &pr),
                MergeStrategy::Squash => do_squash_merge(&repo_path, &pr),
                MergeStrategy::Rebase => do_rebase_merge(&repo_path, &pr),
            }?)
        })
        .await
        .map_err(|e| CoreError::internal(format!("spawn_blocking task failed: {}", e)))??
    };

    Ok(update_pr_merged(db, pr, merge_commit_sha, strategy).await?)
}

/// Fail with a state conflict when `refs/heads/<branch>` no longer exists.
///
/// A PR keeps pointing at its branches by name, so a deleted head (or base)
/// branch is something the caller can act on, not an internal failure.
fn ensure_branch_exists(repo_path: &std::path::Path, branch: &str, role: &str) -> CoreResult<()> {
    match rg_git::ops::try_rev_parse(repo_path, &format!("refs/heads/{branch}"))? {
        Some(_) => Ok(()),
        None => Err(CoreError::conflict(format!(
            "{role} branch '{branch}' no longer exists"
        ))),
    }
}

/// Merge from an arbitrary ref (used for fork PRs).
/// All strategies use gix native implementations.
fn merge_from_ref(
    repo_path: &std::path::Path,
    pr: &PullRequest,
    merge_ref: &str,
    strategy: MergeStrategy,
) -> CoreResult<String> {
    match strategy {
        MergeStrategy::Merge => {
            let merge_msg = format!("Merge pull request #{} from {}", pr.number, pr.head_branch);
            gix_merge_no_ff(repo_path, &pr.base_branch, merge_ref, &merge_msg)
        }
        MergeStrategy::Squash => {
            let squash_msg = format!(
                "Squash merge pull request #{} from {}",
                pr.number, pr.head_branch
            );
            gix_squash_merge(repo_path, &pr.base_branch, merge_ref, &squash_msg)
        }
        MergeStrategy::Rebase => {
            match rg_git::ops::rebase_merge(repo_path, &pr.base_branch, merge_ref) {
                Ok(rg_git::ops::RebaseOutcome::Rebased(sha)) => Ok(sha),
                Ok(rg_git::ops::RebaseOutcome::Conflict(message)) => Err(CoreError::conflict(
                    format!("rebase merge failed: {message}"),
                )),
                Ok(rg_git::ops::RebaseOutcome::BaseAdvanced) => Err(CoreError::Conflict(
                    "base branch advanced while rebasing".to_string(),
                )),
                Err(error) => Err(CoreError::internal(format!("rebase merge failed: {error}"))),
            }
        }
    }
}

/// Update PR state after successful merge.
///
/// The PR state update, its audit event and the `pull_request.merged` webhook
/// log row are written in one transaction, so a partial failure can never leave
/// a PR marked `merged` without its event (or vice versa). Delivery happens only
/// after the transaction commits — it is an external side effect and its failure
/// is non-fatal by design (#15, step 4).
async fn update_pr_merged(
    db: &DatabaseConnection,
    mut pr: PullRequest,
    merge_commit_sha: String,
    strategy: MergeStrategy,
) -> CoreResult<MergeResult> {
    pr.state = "merged".to_string();
    pr.merge_strategy = Some(format!("{:?}", strategy).to_lowercase());
    pr.merge_commit_sha = Some(merge_commit_sha.clone());
    pr.merged_at = Some(Utc::now());
    pr.closed_at = Some(Utc::now());
    pr.updated_at = Utc::now();

    let final_state = pr.state.clone();
    let final_strategy = pr.merge_strategy.clone();
    let final_commit_sha = pr.merge_commit_sha.clone();
    let final_merged_at = pr.merged_at;
    let final_closed_at = pr.closed_at;
    let final_updated_at = pr.updated_at;
    let mut active: pull_request::ActiveModel = pr.into();
    active.state = Set(final_state);
    active.merge_strategy = Set(final_strategy);
    active.merge_commit_sha = Set(final_commit_sha);
    active.auto_merge_enabled = Set(false);
    active.auto_merge_expected_head_sha = Set(None);
    active.merged_at = Set(final_merged_at);
    active.closed_at = Set(final_closed_at);
    active.updated_at = Set(final_updated_at);

    let txn = db.begin().await.context("db: begin PR merge transaction")?;
    let merged_pr = pull_request_ops::update(&txn, active).await?;
    rg_db::ops::pr_event_ops::record(
        &txn,
        merged_pr.repo_id,
        merged_pr.id,
        None,
        "pull_request_merged",
        None,
        serde_json::json!({
            "strategy": merged_pr.merge_strategy,
            "commit_sha": merge_commit_sha
        }),
    )
    .await?;

    // The webhook event is written on the **same** transaction as the PR state
    // change (#15, step 4), so the two commit or roll back together: no merged
    // PR without its event. The payload is exactly what `trigger_pr_merged`
    // published before, only built earlier; `merged_pr` comes from the update
    // above, so nothing here depends on the commit.
    let merge_payload = serde_json::json!({
        "id": merged_pr.id,
        "repo_id": merged_pr.repo_id,
        "number": merged_pr.number,
        "title": merged_pr.title,
        "merge_commit_sha": merge_commit_sha,
        "strategy": format!("{:?}", strategy).to_lowercase(),
    });
    let merge_event_payload = serde_json::json!({
        "event": "pull_request.merged",
        "pull_request": merge_payload,
    });
    crate::webhook::service::record_event_in_txn(
        &txn,
        merged_pr.repo_id,
        "pull_request.merged",
        &merge_event_payload,
    )
    .await?;

    txn.commit()
        .await
        .context("db: commit PR merge transaction")?;

    // Delivery stays outside the transaction: a receiver must never be woken by
    // an event whose merge did not commit, and the log row is already written,
    // so this only finds hooks and spawns.
    if let Err(e) = crate::webhook::service::deliver_event(
        db,
        merged_pr.repo_id,
        "pull_request.merged",
        &merge_event_payload,
    )
    .await
    {
        tracing::warn!("Failed to deliver PR merged webhook: {e}");
    }

    Ok(MergeResult {
        merge_commit_sha,
        strategy: format!("{:?}", strategy).to_lowercase(),
    })
}

fn do_merge_commit(repo_path: &std::path::Path, pr: &PullRequest) -> CoreResult<String> {
    let merge_msg = format!("Merge pull request #{} from {}", pr.number, pr.head_branch);
    gix_merge_no_ff(repo_path, &pr.base_branch, &pr.head_branch, &merge_msg)
}

fn do_squash_merge(repo_path: &std::path::Path, pr: &PullRequest) -> CoreResult<String> {
    let squash_msg = format!(
        "Squash merge pull request #{} from {}",
        pr.number, pr.head_branch
    );
    gix_squash_merge(repo_path, &pr.base_branch, &pr.head_branch, &squash_msg)
}

fn do_rebase_merge(repo_path: &std::path::Path, pr: &PullRequest) -> CoreResult<String> {
    match rg_git::ops::rebase_merge(repo_path, &pr.base_branch, &pr.head_branch) {
        Ok(rg_git::ops::RebaseOutcome::Rebased(sha)) => Ok(sha),
        Ok(rg_git::ops::RebaseOutcome::Conflict(message)) => Err(CoreError::conflict(format!(
            "rebase merge failed: {message}"
        ))),
        Ok(rg_git::ops::RebaseOutcome::BaseAdvanced) => Err(CoreError::Conflict(
            "base branch advanced while rebasing".to_string(),
        )),
        Err(error) => Err(CoreError::internal(format!("rebase merge failed: {error}"))),
    }
}

/// Set HEAD to point to a branch (equivalent to `git checkout <branch>` in a bare repo).
/// Uses gix to update the HEAD symbolic reference.
#[allow(dead_code)]
fn gix_set_head_to_branch(repo_path: &std::path::Path, branch: &str) -> CoreResult<()> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;
    gix_set_head_to_branch_with_repo(&repo, branch)
}

/// Same as `gix_set_head_to_branch` but takes an already-open `Repository`.
fn gix_set_head_to_branch_with_repo(repo: &gix::Repository, branch: &str) -> CoreResult<()> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
    use gix::refs::{FullName, Target};

    let branch_ref: FullName = format!("refs/heads/{}", branch)
        .try_into()
        .map_err(|e| CoreError::internal(format!("invalid branch reference: {}", e)))?;
    let head_name: FullName = "HEAD"
        .try_into()
        .map_err(|e| CoreError::internal(format!("invalid HEAD reference: {}", e)))?;

    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "checkout".into(),
            },
            expected: PreviousValue::Any,
            new: Target::Symbolic(branch_ref),
        },
        name: head_name,
        deref: false,
    })
    .map_err(|e| {
        CoreError::internal(format!(
            "failed to set HEAD to refs/heads/{}: {}",
            branch, e
        ))
    })?;

    Ok(())
}

/// Fast-forward a branch to point to another branch's commit (equivalent to `git merge --ff-only`).
/// Uses gix to update the base branch reference.
#[allow(dead_code)]
fn gix_fast_forward(
    repo_path: &std::path::Path,
    base_branch: &str,
    head_branch: &str,
) -> CoreResult<()> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;
    gix_fast_forward_with_repo(&repo, base_branch, head_branch)
}

/// Same as `gix_fast_forward` but takes an already-open `Repository`.
fn gix_fast_forward_with_repo(
    repo: &gix::Repository,
    base_branch: &str,
    head_branch: &str,
) -> CoreResult<()> {
    let head_ref_str = format!("refs/heads/{}", head_branch);
    let base_ref_str = format!("refs/heads/{}", base_branch);

    // Resolve head branch commit
    let head_id = repo
        .rev_parse_single(head_ref_str.as_str())
        .map_err(|e| CoreError::internal(format!("failed to resolve {}: {}", head_ref_str, e)))?;

    // Update base branch to point to head's commit
    repo.reference(
        base_ref_str.as_str(),
        head_id.detach(),
        gix::refs::transaction::PreviousValue::Any,
        "fast-forward merge",
    )
    .map_err(|e| CoreError::internal(format!("fast-forward failed: {}", e)))?;

    Ok(())
}

#[allow(dead_code)]
fn get_head_sha(repo_path: &std::path::Path) -> CoreResult<String> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;
    get_head_sha_with_repo(&repo)
}

/// Same as `get_head_sha` but takes an already-open `Repository`.
fn get_head_sha_with_repo(repo: &gix::Repository) -> CoreResult<String> {
    let head_id = repo
        .rev_parse_single("HEAD")
        .map_err(|e| CoreError::internal(format!("failed to parse HEAD: {}", e)))?;
    Ok(head_id.to_string())
}

/// Resolve a branch reference to its SHA using gix.
pub(super) fn get_ref_sha(repo_path: &std::path::Path, branch: &str) -> CoreResult<String> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;
    let ref_str = format!("refs/heads/{}", branch);
    let id = repo
        .rev_parse_single(ref_str.as_str())
        .map_err(|e| CoreError::internal(format!("failed to resolve {}: {}", ref_str, e)))?;
    Ok(id.to_string())
}

// ── Gix merge helpers ───────────────────────────────────────────────────

/// Delete a reference using gix (replaces `git update-ref -d <ref>`).
fn gix_delete_ref(repo_path: &std::path::Path, ref_name: &str) -> CoreResult<()> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;

    use gix::refs::transaction::{Change, PreviousValue, RefEdit, RefLog};
    use gix::refs::FullName;

    let full_name: FullName = ref_name
        .try_into()
        .map_err(|e| CoreError::internal(format!("invalid ref name '{}': {}", ref_name, e)))?;

    repo.edit_reference(RefEdit {
        change: Change::Delete {
            expected: PreviousValue::Any,
            log: RefLog::AndReference,
        },
        name: full_name,
        deref: false,
    })
    .map_err(|e| CoreError::internal(format!("failed to delete ref '{}': {}", ref_name, e)))?;

    Ok(())
}

/// Identity recorded on merge and squash commits that IronForge itself creates.
///
/// Passed explicitly rather than read from git config: a server without a
/// global `user.name` / `user.email` (a fresh container, a CI runner) would
/// otherwise fail every merge with "committer identity not configured". It
/// matches the committer `rg_git::ops::rebase_merge` already uses.
const SERVER_COMMIT_NAME: &str = "IronForge";
const SERVER_COMMIT_EMAIL: &str = "noreply@ironforge.local";

fn commit_as_server(
    repo: &gix::Repository,
    what: &str,
    update_ref: &str,
    message: &str,
    tree: gix::ObjectId,
    parents: Vec<gix::ObjectId>,
) -> CoreResult<gix::ObjectId> {
    // `SignatureRef.time` is the raw git timestamp string (`<seconds> <offset>`).
    let stamp = format!("{} +0000", gix::date::Time::now_utc().seconds);
    let signature = gix::actor::SignatureRef {
        name: SERVER_COMMIT_NAME.as_bytes().into(),
        email: SERVER_COMMIT_EMAIL.as_bytes().into(),
        time: stamp.as_str(),
    };
    repo.commit_as(signature, signature, update_ref, message, tree, parents)
        .map(|id| id.detach())
        .map_err(|e| CoreError::internal(format!("failed to create {what}: {e}")))
}

/// Perform a `--no-ff` merge using gix merge_commits API.
/// Creates a merge commit with two parents (`base_branch`'s tip + `head_ref`)
/// and advances `base_branch` to it. The repository `HEAD` is irrelevant: a
/// pull request is merged into *its* base branch, which is not necessarily the
/// default branch.
fn gix_merge_no_ff(
    repo_path: &std::path::Path,
    base_branch: &str,
    head_ref: &str,
    message: &str,
) -> CoreResult<String> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;

    let base_ref = format!("refs/heads/{base_branch}");
    let our_commit = repo
        .rev_parse_single(base_ref.as_str())
        .map_err(|e| CoreError::internal(format!("failed to resolve {}: {}", base_ref, e)))?;
    let their_commit = repo
        .rev_parse_single(head_ref)
        .with_context(|| format!("failed to resolve merge ref '{}'", head_ref))?;

    let (merged_tree_id, _conflicts) =
        gix_merge_commits_to_tree(&repo, our_commit, their_commit, head_ref)?;

    // Create merge commit (two parents) on the base branch.
    let commit_id = commit_as_server(
        &repo,
        "merge commit",
        base_ref.as_str(),
        message,
        merged_tree_id.detach(),
        vec![our_commit.detach(), their_commit.detach()],
    )?;

    Ok(commit_id.to_string())
}

/// Perform a squash merge: merge commits, then create a single-parent commit
/// on `base_branch` (not on the repository `HEAD`).
fn gix_squash_merge(
    repo_path: &std::path::Path,
    base_branch: &str,
    head_ref: &str,
    message: &str,
) -> CoreResult<String> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;

    let base_ref = format!("refs/heads/{base_branch}");
    let our_commit = repo
        .rev_parse_single(base_ref.as_str())
        .map_err(|e| CoreError::internal(format!("failed to resolve {}: {}", base_ref, e)))?;
    let their_commit = repo
        .rev_parse_single(head_ref)
        .with_context(|| format!("failed to resolve merge ref '{}'", head_ref))?;

    let (merged_tree_id, _conflicts) =
        gix_merge_commits_to_tree(&repo, our_commit, their_commit, head_ref)?;

    // Squash merge: single-parent commit on the base branch.
    let commit_id = commit_as_server(
        &repo,
        "squash commit",
        base_ref.as_str(),
        message,
        merged_tree_id.detach(),
        vec![our_commit.detach()],
    )?;

    Ok(commit_id.to_string())
}

/// Core merge logic: merge two commits and return the merged tree id + conflicts.
fn gix_merge_commits_to_tree<'repo>(
    repo: &'repo gix::Repository,
    our_commit: gix::Id<'repo>,
    their_commit: gix::Id<'repo>,
    their_label: &str,
) -> CoreResult<(gix::Id<'repo>, Vec<gix::merge::tree::Conflict>)> {
    use gix::merge::blob::builtin_driver::text::Labels;

    let labels = Labels {
        current: Some("HEAD".into()),
        other: Some(their_label.into()),
        ancestor: None, // auto-determined from merge-base
    };

    let options: gix::merge::commit::Options = repo
        .tree_merge_options()
        .map_err(|e| CoreError::internal(format!("failed to get tree merge options: {}", e)))?
        .into();

    let mut outcome = repo
        .merge_commits(our_commit, their_commit, labels, options)
        .map_err(|e| CoreError::internal(format!("merge failed: {}", e)))?;

    // Check for unresolved conflicts
    let conflicts = outcome.tree_merge.conflicts;
    if !conflicts.is_empty() {
        tracing::warn!("merge has {} conflict(s)", conflicts.len());
        return Err(CoreError::Conflict(format!(
            "merge conflict detected: {} files with conflicts",
            conflicts.len()
        )));
    }

    // Write the merged tree to the object database
    let tree_id = outcome
        .tree_merge
        .tree
        .write()
        .map_err(|e| CoreError::internal(format!("failed to write merged tree: {}", e)))?;

    Ok((tree_id, conflicts))
}

// ── Helpers ─────────────────────────────────────────────────────────────

/// Conservative check of a branch name before asking Git about it.
fn valid_branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("//")
        && !name.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
}

async fn resolve_repo(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
) -> CoreResult<rg_db::entities::repository::Model> {
    // Resolve through the shared helper so organization repositories
    // (`acme/widget`) work, not only personal ones: this used to look the owner
    // up as a *user*, which made every org URL fail with "owner not found" and
    // left the creator's personal URL as the only way in.
    crate::repo::service::find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))
}

#[cfg(test)]
mod diff_tests {
    use super::*;

    #[test]
    fn splits_patch_by_file_and_parses_line_numbers() {
        let diff = concat!(
            "diff --git a/src/a.rs b/src/a.rs\n",
            "index 111..222 100644\n",
            "--- a/src/a.rs\n",
            "+++ b/src/a.rs\n",
            "@@ -2,2 +2,3 @@\n",
            " same\n",
            "-old\n",
            "+new\n",
            "+extra\n",
            "diff --git a/README.md b/README.md\n",
            "--- a/README.md\n",
            "+++ b/README.md\n",
            "@@ -1 +1 @@\n",
            "-before\n",
            "+after\n",
        );
        let patches = split_unified_diff(diff);
        assert_eq!(patches.len(), 2);
        let lines = parse_diff_lines(&patches["src/a.rs"]);
        assert!(lines.iter().any(|line| {
            line.kind == "deletion" && line.old_line == Some(3) && line.content == "old"
        }));
        assert!(lines.iter().any(|line| {
            line.kind == "addition" && line.new_line == Some(4) && line.content == "extra"
        }));
    }
}
