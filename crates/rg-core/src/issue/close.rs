//! Atomic issue close metadata, optional comment, and events.
use crate::error::{CoreContext, CoreError, CoreResult};
use chrono::{DateTime, Utc};
use rg_db::entities::{issue_close_metadata as metadata, issue_comment};
use rg_db::ops::{issue_comment_ops, issue_ops};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    EntityTrait, QueryFilter, QuerySelect, Set,
};

/// Close an exact current coordinate. Duplicate targets are exact current
/// coordinates too: moved or ambiguous numbers are refused, not guessed.
#[allow(clippy::too_many_arguments)]
pub async fn close_issue(
    db: &DatabaseConnection,
    repo_id: i64,
    number: i64,
    actor_id: i64,
    actor_can_write: bool,
    expected_updated_at: &str,
    expected_snapshot: &serde_json::Value,
    reason: &str,
    duplicate: Option<(i64, i64)>,
    comment: Option<&str>,
) -> CoreResult<(rg_db::entities::issue::Model, bool)> {
    if !matches!(reason, "completed" | "not_planned" | "duplicate")
        || (reason == "duplicate") != duplicate.is_some()
    {
        return Err(CoreError::invalid_input(
            "duplicate reason requires a target; other reasons do not",
        ));
    }
    if comment.is_some_and(|s| s.trim().is_empty()) {
        return Err(CoreError::invalid_input("comment cannot be empty"));
    }
    let expected = DateTime::parse_from_rfc3339(expected_updated_at)
        .map_err(|_| CoreError::invalid_input("invalid expected_updated_at"))?
        .with_timezone(&Utc);
    let target_repo = duplicate.map(|v| v.0).unwrap_or(repo_id);
    let txn = super::relations::begin_graph_write(db, repo_id.min(target_repo)).await?;
    if repo_id != target_repo {
        super::relations::lock_repository(&txn, repo_id.max(target_repo)).await?;
    }
    use crate::repo::features::{self, Feature};
    features::require(&txn, repo_id, Feature::Issues).await?;
    if target_repo != repo_id {
        features::require(&txn, target_repo, Feature::Issues).await?;
    }
    // Lock before the first consistent read so MySQL sees grants revoked
    // while waiting. SQLite already holds the graph writer lock. Resolve the
    // coordinate through issue_ops afterwards to retain the ambiguity check.
    if txn.get_database_backend() != DatabaseBackend::Sqlite {
        use rg_db::entities::issue;
        issue::Entity::find()
            .filter(issue::Column::RepoId.eq(repo_id))
            .filter(issue::Column::Number.eq(number))
            .lock_exclusive()
            .one(&txn)
            .await?;
    }
    use crate::repo::service::discussion_access;
    let writer = discussion_access(&txn, repo_id, actor_id).await?;
    let actor_can_write = actor_can_write && writer;
    if target_repo != repo_id {
        discussion_access(&txn, target_repo, actor_id).await?;
    }
    let issue = issue_ops::find_by_repo_and_number(&txn, repo_id, number)
        .await?
        .filter(|i| i.deleted_at.is_none())
        .ok_or_else(|| CoreError::not_found("issue not found"))?;
    if issue.author_id != actor_id && !actor_can_write {
        return Err(CoreError::forbidden("write access required"));
    }
    if issue.is_locked && comment.is_some() && !actor_can_write {
        return Err(CoreError::forbidden("issue discussion is locked"));
    }
    let target = if let Some((target_repo, target_number)) = duplicate {
        let row = issue_ops::find_by_repo_and_number(&txn, target_repo, target_number)
            .await?
            .filter(|i| i.deleted_at.is_none())
            .ok_or_else(|| CoreError::not_found("duplicate target not found"))?;
        if row.id == issue.id {
            return Err(CoreError::invalid_input("an issue cannot duplicate itself"));
        }
        Some(row.id)
    } else {
        None
    };
    if issue.state == "closed" {
        let meta = metadata::Entity::find_by_id(issue.id).one(&txn).await?;
        if let Some(meta) = meta.filter(|m| {
            m.reason == reason && m.duplicate_issue_id == target && m.closed_by == Some(actor_id)
        }) {
            let same_comment = match (meta.closing_comment_id, comment) {
                (None, None) => true,
                (Some(id), Some(body)) => issue_comment::Entity::find_by_id(id)
                    .one(&txn)
                    .await?
                    .is_some_and(|c| {
                        c.issue_id == issue.id && c.author_id == actor_id && c.body == body
                    }),
                _ => false,
            };
            if same_comment {
                txn.commit().await?;
                return Ok((issue, false));
            }
        }
        return Err(CoreError::conflict(
            "issue is already closed; inspect its timeline before retrying",
        ));
    }
    if issue.state != "open" {
        return Err(CoreError::conflict("issue is not open"));
    }
    if issue.updated_at != expected {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "issue changed; reload and retry",
        ));
    }
    let current = serde_json::to_value(&issue)
        .map_err(|error| CoreError::internal(format!("cannot serialize issue: {error}")))?;
    let fields = expected_snapshot
        .as_object()
        .ok_or_else(|| CoreError::invalid_input("expected_snapshot must be an object"))?;
    if current.as_object().is_none_or(|expected| {
        expected
            .iter()
            .any(|(key, value)| fields.get(key) != Some(value))
    }) {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "issue changed; reload and retry",
        ));
    }
    if let Some(target_id) = target {
        if metadata::Entity::find_by_id(target_id)
            .one(&txn)
            .await?
            .is_some_and(|m| m.reason == "duplicate")
        {
            return Err(CoreError::conflict(
                "duplicate targets cannot themselves be duplicates",
            ));
        }
        if metadata::Entity::find()
            .filter(metadata::Column::DuplicateIssueId.eq(issue.id))
            .one(&txn)
            .await?
            .is_some()
        {
            return Err(CoreError::conflict(
                "an issue with duplicates cannot itself become a duplicate",
            ));
        }
    }
    let now = Utc::now();
    let posted = if let Some(body) = comment {
        Some(
            issue_comment_ops::create(
                &txn,
                issue_comment::ActiveModel {
                    id: sea_orm::NotSet,
                    issue_id: Set(issue.id),
                    author_id: Set(actor_id),
                    body: Set(body.into()),
                    created_at: Set(now),
                    updated_at: Set(now),
                },
            )
            .await?,
        )
    } else {
        None
    };
    metadata::Entity::delete_by_id(issue.id).exec(&txn).await?;
    metadata::ActiveModel {
        issue_id: Set(issue.id),
        reason: Set(reason.into()),
        duplicate_issue_id: Set(target),
        closed_by: Set(Some(actor_id)),
        closing_comment_id: Set(posted.as_ref().map(|c| c.id)),
    }
    .insert(&txn)
    .await?;
    let mut updated = issue.clone();
    updated.state = "closed".into();
    updated.closed_at = Some(now);
    updated.updated_at =
        super::collab::next_version(db.get_database_backend(), issue.updated_at, now);
    if !issue_ops::update_if_unchanged(&txn, &updated, issue.updated_at).await? {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "issue changed; reload and retry",
        ));
    }
    let summary = serde_json::json!({"id":updated.id,"repo_id":repo_id,"number":updated.number,"title":updated.title,"state":"closed"});
    let comment_payload = posted.as_ref().map(|c| serde_json::json!({"event":"issue.comment","issue":summary,"comment":{"id":c.id,"body":c.body,"author_id":actor_id}}));
    if let Some(ref payload) = comment_payload {
        crate::webhook::service::record_event_in_txn(&txn, repo_id, "issue.comment", payload)
            .await?;
    }
    let close_payload = serde_json::json!({"event":"issue.closed", "issue":summary, "actor_id":actor_id, "closing_actor_id":actor_id, "closing_comment_id":posted.as_ref().map(|c| c.id)});
    crate::webhook::service::record_event_in_txn(&txn, repo_id, "issue.closed", &close_payload)
        .await?;
    txn.commit().await.context("db: commit issue close")?;
    if let Some(payload) = comment_payload {
        if let Err(error) =
            crate::webhook::service::deliver_event(db, repo_id, "issue.comment", &payload).await
        {
            tracing::warn!(%error, "issue comment delivery failed");
        }
    }
    if let Err(error) =
        crate::webhook::service::deliver_event(db, repo_id, "issue.closed", &close_payload).await
    {
        tracing::warn!(%error, "issue close delivery failed");
    }
    Ok((updated, true))
}
