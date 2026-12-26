//! PR reopening under the same ref and discussion locks as other writes.
use crate::error::{CoreError, CoreResult};
use chrono::Utc;
use rg_db::entities::{pr_review, pull_discussion_lock, pull_request};
use rg_db::ops::{pr_event_ops, pull_request_ops};
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, Set};
use std::path::Path;

pub(super) async fn check_refs(
    db: &impl ConnectionTrait,
    root: &Path,
    existing: &pull_request::Model,
) -> CoreResult<()> {
    let source =
        rg_db::ops::repo_ops::find_by_id(db, existing.head_repo_id.unwrap_or(existing.repo_id))
            .await?
            .filter(|repo| repo.deleted_at.is_none())
            .ok_or_else(|| {
                CoreError::conflict("pull request head or base branch is unavailable")
            })?;
    let target = rg_db::ops::repo_ops::find_by_id(db, existing.repo_id)
        .await?
        .filter(|repo| repo.deleted_at.is_none())
        .ok_or_else(|| CoreError::conflict("pull request head or base branch is unavailable"))?;
    let source_namespace = super::service::repository_namespace(db, &source).await?;
    let target_namespace = super::service::repository_namespace(db, &target).await?;
    let source_path = root.join(format!("{source_namespace}/{}.git", source.name));
    let target_path = root.join(format!("{target_namespace}/{}.git", target.name));
    let head = existing.head_branch.clone();
    let base = existing.base_branch.clone();
    let valid = tokio::task::spawn_blocking(move || {
        super::service::get_ref_sha(&source_path, &head).is_ok()
            && super::service::get_ref_sha(&target_path, &base).is_ok()
    })
    .await
    .map_err(|error| CoreError::internal(format!("branch check task failed: {error}")))?;
    if !valid {
        return Err(CoreError::conflict(
            "pull request head or base branch is unavailable; restore it and retry",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn reopen(
    db: &DatabaseConnection,
    root: &Path,
    repo_id: i64,
    number: i64,
    actor: i64,
    expected_id: i64,
    version: chrono::DateTime<Utc>,
    snapshot: &serde_json::Value,
    comment: &str,
) -> CoreResult<(pull_request::Model, bool)> {
    if comment.trim().is_empty() {
        return Err(CoreError::invalid_input("comment cannot be empty"));
    }
    let initial = pull_request_ops::find_by_repo_and_number(db, repo_id, number)
        .await?
        .filter(|pr| pr.id == expected_id)
        .ok_or_else(|| CoreError::not_found("pull request not found"))?;
    let _guards = crate::repo::ref_safety::lock_repositories(&[
        repo_id,
        initial.head_repo_id.unwrap_or(repo_id),
    ])
    .await;
    let (txn, pr) = super::discussion::lock_pr(db, repo_id, initial.id).await?;
    let writer = crate::repo::service::discussion_access(&txn, repo_id, actor).await?;
    if pr.author_id != actor && !writer {
        return Err(CoreError::forbidden(
            "only the author or a repository writer may reopen this pull request",
        ));
    }
    if !writer
        && pull_discussion_lock::Entity::find_by_id(pr.id)
            .one(&txn)
            .await?
            .is_some()
    {
        return Err(CoreError::coded(
            403,
            "DISCUSSION_LOCKED",
            "pull request discussion is locked",
        ));
    }
    match pr.state.as_str() {
        "open" => {
            txn.commit().await?;
            return Ok((pr, false));
        }
        "closed" => {}
        _ => return Err(CoreError::conflict("pull request is not closed")),
    }
    crate::discussion::check_version(&pr, version, snapshot)?;
    check_refs(&txn, root, &pr).await?;

    let now = Utc::now();
    let posted = pr_review::ActiveModel {
        pr_id: Set(pr.id),
        repo_id: Set(repo_id),
        reviewer_id: Set(actor),
        action: Set("comment".into()),
        body: Set(Some(comment.into())),
        commit_id: Set(pr.head_sha.clone()),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    pr_event_ops::record(
        &txn,
        repo_id,
        pr.id,
        Some(actor),
        "review_comment",
        posted.body,
        serde_json::json!({"review_id": posted.id, "commit_id": posted.commit_id}),
    )
    .await?;
    let now = crate::issue::collab::next_version(db.get_database_backend(), pr.updated_at, now);
    let mut active: pull_request::ActiveModel = pr.into();
    active.state = Set("open".into());
    active.closed_at = Set(None);
    active.updated_at = Set(now);
    let updated = pull_request_ops::update(&txn, active).await?;
    pr_event_ops::record(
        &txn,
        repo_id,
        updated.id,
        Some(actor),
        "pull_request_reopened",
        None,
        serde_json::json!({"from":"closed","to":"open","reopening_comment_id":posted.id}),
    )
    .await?;
    let payload = serde_json::json!({"event":"pull_request.reopened","actor_id":actor,"pull_request":{
        "id":updated.id,"repo_id":repo_id,"number":number,"title":updated.title,"state":"open"
    }});
    crate::webhook::service::record_event_in_txn(&txn, repo_id, "pull_request.reopened", &payload)
        .await?;
    txn.commit().await?;
    if let Err(error) =
        crate::webhook::service::deliver_event(db, repo_id, "pull_request.reopened", &payload).await
    {
        tracing::warn!(%error, "pull request reopen event delivery failed");
    }
    Ok((updated, true))
}
