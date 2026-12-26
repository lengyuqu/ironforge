//! Atomically reopen an issue, clear closure metadata and post a comment.
use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use rg_db::entities::{issue, issue_close_metadata, issue_comment};
use rg_db::ops::{issue_comment_ops, issue_ops};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection, DatabaseTransaction,
    EntityTrait, QueryFilter, QuerySelect, Set,
};

pub(super) async fn current_issue_for_write(
    txn: &DatabaseTransaction,
    repo_id: i64,
    number: i64,
) -> CoreResult<issue::Model> {
    // Lock before a consistent read on MySQL. The repository graph lock also
    // serializes this lookup with transfers. Keep the stable-coordinate check.
    if txn.get_database_backend() != DatabaseBackend::Sqlite {
        issue::Entity::find()
            .filter(issue::Column::RepoId.eq(repo_id))
            .filter(issue::Column::Number.eq(number))
            .lock_exclusive()
            .one(txn)
            .await?;
    }
    issue_ops::find_by_repo_and_number(txn, repo_id, number)
        .await?
        .filter(|issue| issue.deleted_at.is_none())
        .ok_or_else(|| CoreError::not_found("issue not found"))
}

#[allow(clippy::too_many_arguments)]
pub async fn reopen(
    db: &DatabaseConnection,
    repo_id: i64,
    number: i64,
    actor: i64,
    expected_id: i64,
    version: DateTime<Utc>,
    snapshot: &serde_json::Value,
    comment: &str,
) -> CoreResult<(issue::Model, bool)> {
    if comment.trim().is_empty() {
        return Err(CoreError::invalid_input("comment cannot be empty"));
    }
    let txn = super::relations::begin_graph_write(db, repo_id).await?;
    let mut issue = current_issue_for_write(&txn, repo_id, number).await?;
    let writer = crate::repo::service::discussion_access(&txn, repo_id, actor).await?;
    if issue.author_id != actor && !writer {
        return Err(CoreError::forbidden(
            "only the author or a repository writer may reopen this issue",
        ));
    }
    if issue.is_locked && !writer {
        return Err(CoreError::coded(
            403,
            "DISCUSSION_LOCKED",
            "issue discussion is locked",
        ));
    }
    if issue.id != expected_id {
        return Err(CoreError::conflict("the issue at this coordinate changed"));
    }
    match issue.state.as_str() {
        "open" => {
            txn.commit().await?;
            return Ok((issue, false));
        }
        "closed" => {}
        _ => return Err(CoreError::conflict("issue is not closed")),
    }
    crate::discussion::check_version(&issue, version, snapshot)?;
    let now = Utc::now();
    let posted = issue_comment_ops::create(
        &txn,
        issue_comment::ActiveModel {
            issue_id: Set(issue.id),
            author_id: Set(actor),
            body: Set(comment.into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await?;
    issue_close_metadata::Entity::delete_by_id(issue.id)
        .exec(&txn)
        .await?;
    issue.state = "open".into();
    issue.closed_at = None;
    issue.updated_at = super::collab::next_version(db.get_database_backend(), version, now);
    if !issue_ops::update_if_unchanged(&txn, &issue, version).await? {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "issue changed; reload and retry",
        ));
    }
    let summary = serde_json::json!({"id":issue.id,"repo_id":repo_id,"number":issue.number,"title":issue.title,"state":"open"});
    let comment_payload = serde_json::json!({"event":"issue.comment","issue":summary,"comment":{"id":posted.id,"body":posted.body,"author_id":actor}});
    let reopen_payload = serde_json::json!({"event":"issue.reopened","issue":summary,"actor_id":actor,"reopening_comment_id":posted.id});
    for (event, payload) in [
        ("issue.comment", &comment_payload),
        ("issue.reopened", &reopen_payload),
    ] {
        crate::webhook::service::record_event_in_txn(&txn, repo_id, event, payload).await?;
    }
    txn.commit().await?;
    for (event, payload) in [
        ("issue.comment", &comment_payload),
        ("issue.reopened", &reopen_payload),
    ] {
        if let Err(error) =
            crate::webhook::service::deliver_event(db, repo_id, event, payload).await
        {
            tracing::warn!(%error, event, "issue reopen event delivery failed");
        }
    }
    Ok((issue, true))
}
