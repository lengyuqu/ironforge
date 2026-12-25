//! Atomically close a PR with a general comment.
use crate::error::{CoreContext, CoreError, CoreResult};
use chrono::{DateTime, Utc};
use rg_db::entities::{pr_review, pull_request};
use rg_db::ops::{pr_event_ops, pull_request_ops};
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};

/// Close only the PR the caller observed. A repeated identical operation is
/// a no-op; a differently closed PR is a conflict, never another comment.
pub async fn close_with_comment(
    db: &DatabaseConnection,
    pr_id: i64,
    actor_id: i64,
    expected_updated_at: &str,
    expected_snapshot: &serde_json::Value,
    comment: &str,
) -> CoreResult<(pull_request::Model, bool)> {
    if comment.trim().is_empty() {
        return Err(CoreError::invalid_input("comment cannot be empty"));
    }
    let expected = DateTime::parse_from_rfc3339(expected_updated_at)
        .map_err(|_| CoreError::invalid_input("invalid expected_updated_at"))?
        .with_timezone(&Utc);
    let existing = pull_request_ops::find_by_id(db, pr_id)
        .await?
        .ok_or_else(|| CoreError::not_found("pull request not found"))?;
    let txn =
        super::discussion::begin_discussion_write(db, existing.repo_id, pr_id, actor_id).await?;
    let pr = pull_request_ops::find_by_id_for_update(&txn, pr_id)
        .await?
        .ok_or_else(|| CoreError::not_found("pull request not found"))?;
    if pr.state == "closed" {
        let events = pr_event_ops::list_by_pr(&txn, pr.id).await?;
        let last_close = events
            .iter()
            .rev()
            .find(|event| event.event_type == "pull_request_closed");
        if let Some(event) = last_close.filter(|event| event.actor_id == Some(actor_id)) {
            let metadata: serde_json::Value =
                serde_json::from_str(&event.metadata).unwrap_or_default();
            if let Some(id) = metadata["closing_comment_id"].as_i64() {
                use sea_orm::EntityTrait;
                if pr_review::Entity::find_by_id(id)
                    .one(&txn)
                    .await?
                    .is_some_and(|r| {
                        r.pr_id == pr.id
                            && r.reviewer_id == actor_id
                            && r.action == "comment"
                            && r.body.as_deref() == Some(comment)
                    })
                {
                    txn.commit().await.context("db: commit PR close retry")?;
                    return Ok((pr, false));
                }
            }
        }
        return Err(CoreError::conflict(
            "pull request is already closed; inspect its timeline before retrying",
        ));
    }
    if pr.state != "open" {
        return Err(CoreError::conflict("pull request is not open"));
    }
    if pr.updated_at != expected {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "pull request changed; reload and retry",
        ));
    }
    let current = serde_json::to_value(&pr)
        .map_err(|e| CoreError::internal(format!("cannot serialize pull request: {e}")))?;
    let expected_fields = expected_snapshot
        .as_object()
        .ok_or_else(|| CoreError::invalid_input("expected_snapshot must be an object"))?;
    if current.as_object().is_none_or(|fields| {
        fields
            .iter()
            .any(|(key, value)| expected_fields.get(key) != Some(value))
    }) {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "pull request changed; reload and retry",
        ));
    }
    let now = Utc::now();
    let review = pr_review::ActiveModel {
        id: sea_orm::NotSet,
        pr_id: Set(pr.id),
        repo_id: Set(pr.repo_id),
        reviewer_id: Set(actor_id),
        action: Set("comment".into()),
        body: Set(Some(comment.into())),
        commit_id: Set(pr.head_sha.clone()),
        created_at: Set(now),
    }
    .insert(&txn)
    .await?;
    pr_event_ops::record(
        &txn,
        pr.repo_id,
        pr.id,
        Some(actor_id),
        "review_comment",
        Some(comment.into()),
        serde_json::json!({"review_id": review.id, "commit_id": review.commit_id}),
    )
    .await?;
    let mut active: pull_request::ActiveModel = pr.into();
    active.state = Set("closed".into());
    active.closed_at = Set(Some(now));
    active.updated_at = Set(now);
    active.auto_merge_enabled = Set(false);
    active.auto_merge_strategy = Set(None);
    active.auto_merge_enabled_by_id = Set(None);
    active.auto_merge_enabled_at = Set(None);
    active.auto_merge_expected_head_sha = Set(None);
    let updated = pull_request_ops::update(&txn, active).await?;
    pr_event_ops::record(
        &txn,
        updated.repo_id,
        updated.id,
        Some(actor_id),
        "pull_request_closed",
        None,
        serde_json::json!({"from":"open", "to":"closed", "closing_comment_id":review.id}),
    )
    .await?;
    let payload = serde_json::json!({"event":"pull_request.closed", "actor_id":actor_id, "pull_request":{"id":updated.id,"repo_id":updated.repo_id,"number":updated.number,"title":updated.title,"state":"closed"}});
    crate::webhook::service::record_event_in_txn(
        &txn,
        updated.repo_id,
        "pull_request.closed",
        &payload,
    )
    .await?;
    txn.commit().await.context("db: commit PR close")?;
    if let Err(error) =
        crate::webhook::service::deliver_event(db, updated.repo_id, "pull_request.closed", &payload)
            .await
    {
        tracing::warn!(%error, "failed to deliver PR close event");
    }
    Ok((updated, true))
}
