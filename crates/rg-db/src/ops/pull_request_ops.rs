//! Database operations for pull requests.

use anyhow::{Context, Result};
use sea_orm::sea_query::Expr;
use sea_orm::*;

use crate::entities::pull_request::{self, ActiveModel, Entity as PrEntity, Model as PullRequest};

/// Find a PR by database ID.
pub async fn find_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<PullRequest>> {
    PrEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find PR by id")
}

/// Lock a pull request before reading its current state in a write transaction.
pub async fn find_by_id_for_update(
    txn: &DatabaseTransaction,
    id: i64,
) -> Result<Option<PullRequest>> {
    // A write-first transaction also works on SQLite, where upgrading a
    // read snapshot after another writer commits can return SQLITE_BUSY.
    PrEntity::update_many()
        .col_expr(
            pull_request::Column::UpdatedAt,
            Expr::col(pull_request::Column::UpdatedAt),
        )
        .filter(pull_request::Column::Id.eq(id))
        .exec(txn)
        .await
        .context("db: lock PR for update")?;
    // MySQL's consistent snapshot can predate the row lock. A locking read
    // after the update observes the current row rather than that snapshot.
    let mut query = PrEntity::find_by_id(id);
    if ConnectionTrait::get_database_backend(txn) != DatabaseBackend::Sqlite {
        query = query.lock_exclusive();
    }
    query.one(txn).await.context("db: read locked PR")
}

/// Find a PR by (repo_id, number).
pub async fn find_by_repo_and_number(
    db: &DatabaseConnection,
    repo_id: i64,
    number: i64,
) -> Result<Option<PullRequest>> {
    PrEntity::find()
        .filter(pull_request::Column::RepoId.eq(repo_id))
        .filter(pull_request::Column::Number.eq(number))
        .one(db)
        .await
        .context("db: find PR by repo and number")
}

/// List PRs for a repo, optionally filtered by state.
pub async fn list_by_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    state: Option<&str>,
) -> Result<Vec<PullRequest>> {
    let mut query = PrEntity::find().filter(pull_request::Column::RepoId.eq(repo_id));
    if let Some(s) = state {
        if !super::state_means_every_state(s) {
            query = query.filter(pull_request::Column::State.eq(s));
        }
    }
    query
        .order_by_desc(pull_request::Column::CreatedAt)
        .all(db)
        .await
        .context("db: list PRs by repo")
}

/// Paginated list of PRs for a repo. Returns (data, total).
pub async fn list_by_repo_paginated(
    db: &DatabaseConnection,
    repo_id: i64,
    state: Option<&str>,
    offset: u64,
    limit: u64,
) -> Result<(Vec<PullRequest>, i64)> {
    let mut base = PrEntity::find().filter(pull_request::Column::RepoId.eq(repo_id));
    if let Some(s) = state {
        if !super::state_means_every_state(s) {
            base = base.filter(pull_request::Column::State.eq(s));
        }
    }
    let query = base.order_by_desc(pull_request::Column::CreatedAt);

    let total = query
        .clone()
        .count(db)
        .await
        .context("db: count PRs by repo")? as i64;
    let prs = query
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list PRs by repo (paginated)")?;

    Ok((prs, total))
}

/// Filters applied to a repository's pull-request list before pagination.
/// Every field is optional; unset fields do not restrict the result.
#[derive(Debug, Default, Clone)]
pub struct PullListFilter {
    pub author_id: Option<i64>,
    pub assignee_id: Option<i64>,
    pub base: Option<String>,
    pub head: Option<String>,
    pub draft: Option<bool>,
    /// All of these labels must be present (names compared verbatim).
    pub labels: Vec<String>,
    /// Literal, case-insensitive substring matched in the title or body.
    pub search: Option<String>,
}

fn pr_label_names(raw: &Option<String>) -> Vec<String> {
    match raw.as_deref() {
        Some(text) if !text.trim().is_empty() => serde_json::from_str::<Vec<String>>(text)
            .unwrap_or_else(|_| {
                text.split(',')
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect()
            }),
        _ => Vec::new(),
    }
}

impl PullListFilter {
    pub fn is_empty(&self) -> bool {
        self.author_id.is_none()
            && self.assignee_id.is_none()
            && self.base.is_none()
            && self.head.is_none()
            && self.draft.is_none()
            && self.labels.is_empty()
            && self.search.is_none()
    }
}

/// Paginated PR list with filters applied after repository access was checked
/// and before pagination, so `total` and page boundaries describe the filtered
/// set. Label/search matching happens in Rust to behave identically on SQLite,
/// PostgreSQL and MySQL (no backend-specific JSON or collation semantics).
pub async fn list_by_repo_filtered(
    db: &DatabaseConnection,
    repo_id: i64,
    state: Option<&str>,
    filter: &PullListFilter,
    offset: u64,
    limit: u64,
) -> Result<(Vec<PullRequest>, i64)> {
    let mut query = PrEntity::find().filter(pull_request::Column::RepoId.eq(repo_id));
    if let Some(s) = state {
        if !super::state_means_every_state(s) {
            query = query.filter(pull_request::Column::State.eq(s));
        }
    }
    let mut rows = query
        .order_by_desc(pull_request::Column::CreatedAt)
        .all(db)
        .await
        .context("db: list PRs by repo")?;
    if filter.is_empty() {
        let total = rows.len() as i64;
        let page = rows
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        return Ok((page, total));
    }
    let assigned: Option<std::collections::HashSet<i64>> = match filter.assignee_id {
        Some(user_id) => Some(
            crate::ops::pull_request_assignee_ops::list_pr_ids_by_user(db, user_id)
                .await?
                .into_iter()
                .collect(),
        ),
        None => None,
    };
    let search = filter.search.as_ref().map(|s| s.to_lowercase());
    rows.retain(|pr| {
        if filter.author_id.is_some_and(|id| pr.author_id != id)
            || filter.base.as_deref().is_some_and(|b| pr.base_branch != b)
            || filter.head.as_deref().is_some_and(|b| pr.head_branch != b)
            || filter.draft.is_some_and(|draft| pr.is_draft != draft)
            || assigned.as_ref().is_some_and(|ids| !ids.contains(&pr.id))
        {
            return false;
        }
        if !filter.labels.is_empty() {
            let labels = pr_label_names(&pr.labels);
            if !filter.labels.iter().all(|wanted| labels.contains(wanted)) {
                return false;
            }
        }
        if let Some(needle) = &search {
            let hit = [pr.title.as_str(), pr.body.as_deref().unwrap_or("")]
                .iter()
                .any(|text| text.to_lowercase().contains(needle));
            if !hit {
                return false;
            }
        }
        true
    });
    let total = rows.len() as i64;
    let page = rows
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    Ok((page, total))
}

/// Get the next PR number for a repo (max + 1, or 1 if no PRs).
pub async fn next_number(db: &DatabaseConnection, repo_id: i64) -> Result<i64> {
    let max = PrEntity::find()
        .filter(pull_request::Column::RepoId.eq(repo_id))
        .order_by_desc(pull_request::Column::Number)
        .one(db)
        .await
        .context("db: get max PR number")?;
    Ok(max.map(|m| m.number + 1).unwrap_or(1))
}

/// Create a new PR.
///
/// Generic over the connection so the caller can insert the row and its
/// `pull_request.opened` event in one transaction (#15, step 6).
pub async fn create<C: ConnectionTrait>(db: &C, model: ActiveModel) -> Result<PullRequest> {
    model.insert(db).await.context("db: create PR")
}

/// Update a PR.
pub async fn update<C: ConnectionTrait>(db: &C, model: ActiveModel) -> Result<PullRequest> {
    model.update(db).await.context("db: update PR")
}

/// Delete a PR by id.
pub async fn delete_by_id(db: &DatabaseConnection, id: i64) -> Result<()> {
    PrEntity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete PR")?;
    Ok(())
}

fn head_repository_condition(source_repo_id: i64) -> Condition {
    Condition::any()
        .add(
            Condition::all()
                .add(pull_request::Column::RepoId.eq(source_repo_id))
                .add(pull_request::Column::HeadRepoId.is_null()),
        )
        .add(pull_request::Column::HeadRepoId.eq(source_repo_id))
}

/// Open pull requests that depend on `branch` of repository `repo_id`: those
/// whose head is that branch (in this repository, or in a fork whose source is
/// this repository) and those that target it as their base. A branch with such a
/// pull request must not be deleted out from under it.
pub async fn list_open_using_branch(
    db: &DatabaseConnection,
    repo_id: i64,
    branch: &str,
) -> Result<Vec<PullRequest>> {
    let as_head = PrEntity::find()
        .filter(head_repository_condition(repo_id))
        .filter(pull_request::Column::HeadBranch.eq(branch))
        .filter(pull_request::Column::State.is_in(["open", "merging"]))
        .all(db)
        .await
        .context("db: find open PRs headed at branch")?;
    let as_base = PrEntity::find()
        .filter(pull_request::Column::RepoId.eq(repo_id))
        .filter(pull_request::Column::BaseBranch.eq(branch))
        .filter(pull_request::Column::State.is_in(["open", "merging"]))
        .all(db)
        .await
        .context("db: find open PRs based on branch")?;
    let mut all = as_head;
    for pr in as_base {
        if !all.iter().any(|existing| existing.id == pr.id) {
            all.push(pr);
        }
    }
    all.sort_by_key(|pr| (pr.repo_id, pr.number));
    Ok(all)
}

/// Refresh open PR head SHAs after a branch push, including fork PRs whose
/// source repository is the pushed repository.
pub async fn update_open_head_sha(
    db: &DatabaseConnection,
    source_repo_id: i64,
    head_branch: &str,
    head_sha: &str,
) -> Result<Vec<PullRequest>> {
    let prs = PrEntity::find()
        .filter(head_repository_condition(source_repo_id))
        .filter(pull_request::Column::HeadBranch.eq(head_branch))
        .filter(pull_request::Column::State.eq("open"))
        .all(db)
        .await
        .context("db: find PRs for pushed branch")?;

    let mut updated = Vec::with_capacity(prs.len());
    for pr in prs {
        if pr.head_sha.as_deref() == Some(head_sha) {
            updated.push(pr);
            continue;
        }
        let mut active: ActiveModel = pr.into();
        active.head_sha = Set(Some(head_sha.to_string()));
        active.updated_at = Set(chrono::Utc::now());
        updated.push(active.update(db).await.context("db: refresh PR head SHA")?);
    }
    Ok(updated)
}

/// Advance PR heads only while they still point at the commit that was used
/// to prepare a server-side update. This prevents a later DB write from
/// overwriting a newer concurrent push notification.
pub async fn advance_open_head_sha(
    db: &DatabaseConnection,
    source_repo_id: i64,
    head_branch: &str,
    expected_head_sha: &str,
    new_head_sha: &str,
) -> Result<u64> {
    let result = PrEntity::update_many()
        .col_expr(
            pull_request::Column::HeadSha,
            Expr::value(Some(new_head_sha.to_string())),
        )
        .col_expr(
            pull_request::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(head_repository_condition(source_repo_id))
        .filter(pull_request::Column::HeadBranch.eq(head_branch))
        .filter(pull_request::Column::State.eq("open"))
        .filter(pull_request::Column::HeadSha.eq(expected_head_sha))
        .exec(db)
        .await
        .context("db: advance PR head SHA")?;
    Ok(result.rows_affected)
}

/// Find enabled auto-merge PRs for a source repository commit.
pub async fn list_auto_merge_for_head_commit(
    db: &DatabaseConnection,
    source_repo_id: i64,
    commit_sha: &str,
) -> Result<Vec<PullRequest>> {
    PrEntity::find()
        .filter(head_repository_condition(source_repo_id))
        .filter(pull_request::Column::HeadSha.eq(commit_sha))
        .filter(pull_request::Column::State.eq("open"))
        .filter(pull_request::Column::AutoMergeEnabled.eq(true))
        .all(db)
        .await
        .context("db: list auto-merge PRs for head commit")
}

/// Open pull requests in `repo_id` from `head_branch` into `base_branch`; for a
/// fork pull request `head_repo_id` is the fork, otherwise `None`.
pub async fn find_open_by_branches(
    db: &DatabaseConnection,
    repo_id: i64,
    head_branch: &str,
    base_branch: &str,
    head_repo_id: Option<i64>,
) -> Result<Vec<PullRequest>> {
    let mut query = PrEntity::find()
        .filter(pull_request::Column::RepoId.eq(repo_id))
        .filter(pull_request::Column::HeadBranch.eq(head_branch))
        .filter(pull_request::Column::BaseBranch.eq(base_branch))
        .filter(pull_request::Column::State.eq("open"));
    query = match head_repo_id {
        Some(id) => query.filter(pull_request::Column::HeadRepoId.eq(id)),
        None => query.filter(pull_request::Column::HeadRepoId.is_null()),
    };
    query
        .order_by_asc(pull_request::Column::Number)
        .all(db)
        .await
        .context("db: find open PRs by branches")
}

pub async fn list_open_for_head_commit(
    db: &DatabaseConnection,
    source_repo_id: i64,
    commit_sha: &str,
) -> Result<Vec<PullRequest>> {
    PrEntity::find()
        .filter(head_repository_condition(source_repo_id))
        .filter(pull_request::Column::HeadSha.eq(commit_sha))
        .filter(pull_request::Column::State.eq("open"))
        .all(db)
        .await
        .context("db: list open PRs for head commit")
}

/// Atomically claim an auto-merge so concurrent approval/CI/push events cannot
/// merge the same PR twice.
pub async fn claim_auto_merge(db: &DatabaseConnection, pr_id: i64) -> Result<bool> {
    let result = PrEntity::update_many()
        .col_expr(pull_request::Column::AutoMergeEnabled, Expr::value(false))
        .filter(pull_request::Column::Id.eq(pr_id))
        .filter(pull_request::Column::State.eq("open"))
        .filter(pull_request::Column::AutoMergeEnabled.eq(true))
        .exec(db)
        .await
        .context("db: claim auto-merge")?;
    Ok(result.rows_affected == 1)
}

pub async fn restore_auto_merge(db: &DatabaseConnection, pr_id: i64) -> Result<()> {
    PrEntity::update_many()
        .col_expr(pull_request::Column::AutoMergeEnabled, Expr::value(true))
        .filter(pull_request::Column::Id.eq(pr_id))
        .filter(pull_request::Column::State.eq("open"))
        .exec(db)
        .await
        .context("db: restore auto-merge")?;
    Ok(())
}

/// Atomically move an open, ready PR into the short-lived `merging` state.
pub async fn claim_merge(db: &DatabaseConnection, pr_id: i64) -> Result<bool> {
    let result = PrEntity::update_many()
        .col_expr(pull_request::Column::State, Expr::value("merging"))
        .col_expr(
            pull_request::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(pull_request::Column::Id.eq(pr_id))
        .filter(pull_request::Column::State.eq("open"))
        .filter(pull_request::Column::IsDraft.eq(false))
        .exec(db)
        .await
        .context("db: claim PR merge")?;
    Ok(result.rows_affected == 1)
}

pub async fn restore_merge_claim(db: &DatabaseConnection, pr_id: i64) -> Result<()> {
    PrEntity::update_many()
        .col_expr(pull_request::Column::State, Expr::value("open"))
        .col_expr(
            pull_request::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(pull_request::Column::Id.eq(pr_id))
        .filter(pull_request::Column::State.eq("merging"))
        .exec(db)
        .await
        .context("db: restore PR merge claim")?;
    Ok(())
}

/// Recover a merge claim left behind by a crashed process after its lease has
/// expired. Returns true only when this call restored the PR.
pub async fn recover_stale_merge_claim(
    db: &DatabaseConnection,
    pr_id: i64,
    cutoff: chrono::DateTime<chrono::Utc>,
) -> Result<bool> {
    let result = PrEntity::update_many()
        .col_expr(pull_request::Column::State, Expr::value("open"))
        .col_expr(
            pull_request::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(pull_request::Column::Id.eq(pr_id))
        .filter(pull_request::Column::State.eq("merging"))
        .filter(pull_request::Column::UpdatedAt.lt(cutoff))
        .exec(db)
        .await
        .context("db: recover stale PR merge claim")?;
    Ok(result.rows_affected == 1)
}
