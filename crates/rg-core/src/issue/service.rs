//! Issue service — business logic for Issue CRUD, labels, milestones, comments.

use crate::error::{CoreContext, CoreError, CoreResult};
use chrono::Utc;
use sea_orm::{DatabaseConnection, DatabaseTransaction, EntityTrait, Set};

use rg_db::entities::issue::{self, Model as Issue};
use rg_db::entities::issue_comment::{self, Model as Comment};
use rg_db::ops::{issue_assignee_ops, issue_comment_ops, issue_label_ops, issue_ops, label_ops};

// ── Issue CRUD ──────────────────────────────────────────────────────────

/// Create a new issue in the given repo.
pub async fn create_issue(
    db: &DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    title: String,
    body: Option<String>,
    labels: Option<Vec<String>>,
    milestone_id: Option<i64>,
) -> CoreResult<Issue> {
    if title.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "issue title cannot be empty".into(),
        ));
    }

    if let Some(mid) = milestone_id {
        ensure_milestone_in_repo(db, repo_id, mid).await?;
    }

    let txn = super::relations::begin_graph_write(db, repo_id).await?;
    crate::repo::features::require(&txn, repo_id, crate::repo::features::Feature::Issues).await?;
    let labels_json = labels
        .as_ref()
        .map(|names| serde_json::json!(names).to_string());
    let (issue, payload) = insert_open_issue(
        &txn,
        repo_id,
        author_id,
        title,
        body,
        labels_json,
        milestone_id,
    )
    .await?;
    txn.commit().await.context("db: commit transaction")?;

    // Delivery stays outside the transaction: a receiver must never be woken by
    // an event whose business change did not commit, and the log row is already
    // written, so this only finds hooks and spawns.
    if let Err(e) =
        crate::webhook::service::deliver_event(db, repo_id, "issue.opened", &payload).await
    {
        tracing::warn!("Failed to deliver issue.opened webhook: {e}");
    }

    // Dual-write: sync labels to issue_labels junction table
    if let Some(ref label_names) = labels {
        if let Ok(all_labels) = label_ops::list_by_repo(db, repo_id).await {
            let label_ids: Vec<i64> = all_labels
                .iter()
                .filter(|l| label_names.contains(&l.name))
                .map(|l| l.id)
                .collect();
            if let Err(e) = issue_label_ops::set_labels(db, issue.id, label_ids).await {
                tracing::warn!("Failed to set labels for issue {}: {e}", issue.id);
            }
        }
    }

    Ok(issue)
}

/// Insert a numbered issue and its opened event while the caller holds the repository lock.
pub(crate) async fn insert_open_issue(
    txn: &DatabaseTransaction,
    repo_id: i64,
    author_id: i64,
    title: String,
    body: Option<String>,
    labels_json: Option<String>,
    milestone_id: Option<i64>,
) -> CoreResult<(Issue, serde_json::Value)> {
    let number = issue_ops::next_number(txn, repo_id).await?;

    let model = issue::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(title),
        body: Set(body),
        state: Set("open".to_string()),
        author_id: Set(author_id),
        assignee_id: Set(None),
        milestone_id: Set(milestone_id),
        labels: Set(labels_json),
        created_at: Set(Utc::now()),
        updated_at: Set(Utc::now()),
        closed_at: Set(None),
        deleted_at: Set(None),
        is_pinned: Set(false),
        is_locked: Set(false),
        lock_reason: Set(None),
        original_repo_id: Set(None),
        original_number: Set(None),
        issue_type: Set(None),
    };

    // FTS sync is handled by database triggers created in the migration chain.
    let issue = issue_ops::insert_claimed(txn, model).await?;

    // Trigger issue.opened webhook. The event is written on the **same**
    // transaction as the issue (#15, step 1), so the two commit or roll back
    // together: no committed issue without its event. The payload is exactly
    // what `trigger_issue_opened` published before, only written earlier.
    let payload = serde_json::json!({
        "event": "issue.opened",
        "issue": {
            "id": issue.id,
            "repo_id": issue.repo_id,
            "number": issue.number,
            "title": issue.title,
            "state": issue.state,
            "author_id": issue.author_id,
        },
    });
    crate::webhook::service::record_event_in_txn(txn, repo_id, "issue.opened", &payload).await?;

    Ok((issue, payload))
}

/// List issues for a repo, optionally filtered by state.
pub async fn list_issues(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    state: Option<&str>,
) -> CoreResult<Vec<Issue>> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    Ok(issue_ops::list_by_repo(db, repo.id, state).await?)
}

/// Paginated list of issues. Returns (issues, total).
pub async fn list_issues_paginated(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    state: Option<&str>,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<Issue>, i64)> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    Ok(issue_ops::list_by_repo_paginated(db, repo.id, state, None, offset, limit).await?)
}

/// Paginated list of issues filtered by milestone.
///
/// `milestone` semantics (GitHub-compatible): `Id` matches a specific
/// milestone, `Any` matches issues with any milestone, `None` matches issues
/// without a milestone. Combines with the `state` filter via SQL (correct
/// `total` — unlike the in-memory label filter).
pub async fn list_issues_filtered_by_milestone(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    state: Option<&str>,
    milestone: rg_db::ops::issue_ops::MilestoneFilter,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<Issue>, i64)> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    Ok(
        issue_ops::list_by_repo_paginated(db, repo.id, state, Some(milestone), offset, limit)
            .await?,
    )
}

/// Paginated list of issues filtered by labels. Returns issues that have ALL specified labels.
pub async fn list_issues_filtered_by_labels(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    state: Option<&str>,
    label_names: &[String],
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<Issue>, i64)> {
    let repo = resolve_repo(db, owner, repo_name).await?;

    // Resolve label names to IDs
    let all_labels = label_ops::list_by_repo(db, repo.id).await?;
    let required_label_ids: Vec<i64> = all_labels
        .iter()
        .filter(|l| label_names.contains(&l.name))
        .map(|l| l.id)
        .collect();

    if required_label_ids.is_empty() {
        return Ok((Vec::new(), 0));
    }

    Ok(issue_ops::list_by_repo_filtered(
        db,
        repo.id,
        issue_ops::IssueFilters {
            state,
            label_ids: &required_label_ids,
            ..Default::default()
        },
        offset,
        limit,
    )
    .await?)
}

/// Get a single issue by repo owner/name and issue number.
pub async fn get_issue(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<Issue> {
    let repo = resolve_repo(db, owner, repo_name).await?;
    issue_ops::find_by_repo_and_number(db, repo.id, number)
        .await?
        // NotFound variant (not `.context`, which yields Internal → 500)
        // so variant-based HTTP mappings return 404 for missing issues.
        .ok_or_else(|| CoreError::not_found("issue not found"))
}

/// Update an issue's title, body, state, labels, assignee, or milestone.
#[allow(clippy::too_many_arguments)]
pub async fn update_issue(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    title: Option<String>,
    body: Option<String>,
    state: Option<String>,
    labels: Option<Vec<String>>,
    assignee_id: Option<Option<i64>>,
    milestone_id: Option<Option<i64>>,
) -> CoreResult<Issue> {
    let existing = get_issue(db, owner, repo_name, number).await?;
    let issue_id = existing.id;
    let issue_repo_id = existing.repo_id;
    let issue_milestone_id = existing.milestone_id;
    let was_open = existing.state == "open";

    // Validate references up front so a rejected request has no side effects.
    if let Some(Some(mid)) = milestone_id {
        ensure_milestone_in_repo(db, issue_repo_id, mid).await?;
    }
    if let Some(Some(uid)) = assignee_id {
        if rg_db::ops::user_ops::find_by_id(db, uid).await?.is_none() {
            return Err(CoreError::invalid_input(format!("unknown assignee: {uid}")));
        }
    }

    // Convert to ActiveModel — all non-PK fields become Unchanged; we Set() only changed fields.
    let mut active: issue::ActiveModel = existing.into();

    if let Some(t) = title {
        if t.trim().is_empty() {
            return Err(CoreError::InvalidInput(
                "issue title cannot be empty".into(),
            ));
        }
        active.title = Set(t);
    }
    if let Some(b) = body {
        active.body = Set(Some(b));
    }
    if let Some(ref s) = state {
        if s != "open" && s != "closed" {
            return Err(CoreError::InvalidInput(format!(
                "invalid issue state: {}, must be open or closed",
                s
            )));
        }
        active.state = Set(s.clone());
        if s == "closed" {
            active.closed_at = Set(Some(Utc::now()));
        } else {
            active.closed_at = Set(None);
        }
    }
    if let Some(l) = labels {
        active.labels = Set(Some(
            serde_json::to_string(&l).unwrap_or_else(|_| "[]".into()),
        ));
        // Dual-write: sync labels to issue_labels junction table
        if let Ok(all_labels) = label_ops::list_by_repo(db, issue_repo_id).await {
            let label_ids: Vec<i64> = all_labels
                .iter()
                .filter(|label| l.contains(&label.name))
                .map(|id| id.id)
                .collect();
            if let Err(e) = issue_label_ops::set_labels(db, issue_id, label_ids).await {
                tracing::warn!("Failed to set labels for issue {}: {e}", issue_id);
            }
        }
    }
    if let Some(a) = assignee_id {
        active.assignee_id = Set(a);
        // Keep the multi-assignee junction table in sync with the legacy
        // single-assignee column (ISSUE-105 write-path compatibility).
        if let Err(e) = issue_assignee_ops::set_assignees(
            db,
            issue_id,
            &a.map(|id| vec![id]).unwrap_or_default(),
        )
        .await
        {
            tracing::warn!("Failed to sync assignees for issue {issue_id}: {e}");
        }
    }
    if let Some(m) = milestone_id {
        active.milestone_id = Set(m);
    }

    active.updated_at = Set(Utc::now());

    let updated = issue_ops::update(db, active).await?;

    // FTS sync is handled by database triggers created in the migration chain.

    // Post-update side effects (non-fatal)
    if let Some(ref s) = state {
        if was_open && s == "closed" {
            let close_payload = serde_json::json!({
                "id": updated.id,
                "repo_id": issue_repo_id,
                "number": updated.number,
                "title": updated.title,
                "state": s,
            });
            if let Err(e) =
                crate::webhook::service::trigger_issue_closed(db, issue_repo_id, &close_payload)
                    .await
            {
                tracing::warn!("Failed to trigger issue.closed webhook: {e}");
            }

            if let Some(mid) = issue_milestone_id {
                if let Ok(remaining) =
                    rg_db::ops::milestone_ops::count_open_by_milestone(db, mid).await
                {
                    if remaining == 0 {
                        if let Err(e) = notify_milestone_closed(db, issue_repo_id, mid).await {
                            tracing::warn!("Failed to notify milestone {} closed: {e}", mid);
                        }
                    }
                }
            }
        }
    }

    Ok(updated)
}

// ── Issue Comments ──────────────────────────────────────────────────────

/// Add a comment to an issue.
pub async fn add_comment(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    issue_number: i64,
    author_id: i64,
    body: String,
) -> CoreResult<Comment> {
    if body.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "comment body cannot be empty".into(),
        ));
    }

    let repo = resolve_repo(db, owner, repo_name).await?;
    let tx = super::relations::begin_graph_write(db, repo.id).await?;
    let issue = super::reopen::current_issue_for_write(&tx, repo.id, issue_number).await?;
    let writer = crate::repo::service::discussion_access(&tx, repo.id, author_id).await?;
    if issue.is_locked && !writer {
        return Err(CoreError::forbidden("issue discussion is locked"));
    }

    let model = issue_comment::ActiveModel {
        id: sea_orm::NotSet,
        issue_id: Set(issue.id),
        author_id: Set(author_id),
        body: Set(body),
        created_at: Set(Utc::now()),
        updated_at: Set(Utc::now()),
    };

    let comment = issue_comment_ops::create(&tx, model).await?;
    tx.commit().await?;

    // Trigger issue.comment webhook
    let issue_payload = serde_json::json!({
        "id": issue.id,
        "repo_id": issue.repo_id,
        "number": issue.number,
        "title": issue.title,
    });
    let comment_payload = serde_json::json!({
        "id": comment.id,
        "body": comment.body,
        "author_id": comment.author_id,
    });
    if let Err(e) = crate::webhook::service::trigger_issue_comment(
        db,
        issue.repo_id,
        &issue_payload,
        &comment_payload,
    )
    .await
    {
        tracing::warn!("Failed to trigger issue.comment webhook: {e}");
    }

    Ok(comment)
}

/// List comments for an issue.
pub async fn list_comments(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    issue_number: i64,
) -> CoreResult<Vec<Comment>> {
    let issue = get_issue(db, owner, repo_name, issue_number).await?;
    Ok(issue_comment_ops::list_by_issue(db, issue.id).await?)
}

/// Update a comment.
pub async fn update_comment(
    db: &DatabaseConnection,
    comment_id: i64,
    body: String,
) -> CoreResult<Comment> {
    if body.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "comment body cannot be empty".into(),
        ));
    }

    let comment = issue_comment_ops::find_by_id(db, comment_id)
        .await?
        .ok_or_else(|| CoreError::not_found("comment not found"))?;

    let tx = comment_write_transaction(db, &comment).await?;
    let mut active: issue_comment::ActiveModel = comment.into();
    active.body = Set(body);
    active.updated_at = Set(Utc::now());

    let updated = issue_comment_ops::update(&tx, active).await?;
    tx.commit().await?;
    Ok(updated)
}

/// Delete a comment and its reactions in one transaction.
pub async fn delete_comment(db: &DatabaseConnection, comment_id: i64) -> CoreResult<()> {
    let comment = issue_comment_ops::find_by_id(db, comment_id)
        .await?
        .ok_or_else(|| CoreError::not_found("comment not found"))?;

    let txn = comment_write_transaction(db, &comment).await?;
    super::reactions::delete_reactions_for_comment(&txn, comment.id).await?;
    issue_comment_ops::delete_by_id(&txn, comment_id).await?;
    txn.commit()
        .await
        .context("db: commit delete-comment transaction")?;

    Ok(())
}

// ── Helpers ─────────────────────────────────────────────────────────────

/// A milestone referenced by an issue must exist in the issue's own repo.
/// Without this check a dangling id surfaces as a foreign-key failure (500)
/// and an id from another repo would leak that repo's milestone title.
async fn ensure_milestone_in_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    milestone_id: i64,
) -> CoreResult<()> {
    match rg_db::ops::milestone_ops::find_by_id(db, milestone_id).await? {
        Some(m) if m.repo_id == repo_id => Ok(()),
        _ => Err(CoreError::invalid_input(format!(
            "milestone {milestone_id} not found in this repository"
        ))),
    }
}

/// Notify watchers and trigger webhook when all issues in a milestone are closed.
pub(super) async fn notify_milestone_closed(
    db: &DatabaseConnection,
    repo_id: i64,
    milestone_id: i64,
) -> CoreResult<()> {
    // Trigger milestone.closed webhook
    let payload = serde_json::json!({
        "id": milestone_id,
        "repo_id": repo_id,
    });
    if let Err(e) = crate::webhook::service::trigger_milestone_closed(db, repo_id, &payload).await {
        tracing::warn!("Failed to trigger milestone.closed webhook: {e}");
    }

    // Notify watchers about milestone completion
    if let Ok(Some(milestone)) = rg_db::ops::milestone_ops::find_by_id(db, milestone_id).await {
        // Look up repo name for notification
        if let Ok(Some(repo)) = rg_db::entities::repository::Entity::find_by_id(repo_id)
            .one(db)
            .await
        {
            if let Err(e) = crate::notification::notify_watchers(
                db,
                repo_id,
                "",
                &format!("Milestone {} in {}", "closed", repo.name),
                "milestone",
                Some(format!("Milestone '{}' {}", milestone.title, "closed")),
            )
            .await
            {
                tracing::warn!("Failed to notify watchers about milestone: {e}");
            }
        }
    }

    Ok(())
}

async fn comment_write_transaction(
    db: &DatabaseConnection,
    comment: &Comment,
) -> CoreResult<DatabaseTransaction> {
    let issue = issue_ops::find_by_id(db, comment.issue_id)
        .await?
        .ok_or_else(|| CoreError::not_found("comment not found"))?;
    let tx = super::relations::begin_graph_write(db, issue.repo_id).await?;
    let still_current = issue_ops::find_by_repo_and_number(&tx, issue.repo_id, issue.number)
        .await?
        .is_some_and(|row| row.id == issue.id);
    if !still_current
        || issue_comment_ops::find_by_id(&tx, comment.id)
            .await?
            .is_none()
    {
        return Err(CoreError::not_found("comment not found"));
    }
    Ok(tx)
}

async fn resolve_repo(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
) -> CoreResult<rg_db::entities::repository::Model> {
    let repo = crate::repo::service::find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    crate::repo::features::require(db, repo.id, crate::repo::features::Feature::Issues).await?;
    Ok(repo)
}
