//! Serialize discussion lock changes with PR discussion writes.
use crate::error::{CoreContext, CoreError, CoreResult};
use rg_db::entities::pull_discussion_lock;
use rg_db::ops::{pr_event_ops, pull_request_ops};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, Set, TransactionTrait,
};

pub(super) async fn lock_pr(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
) -> CoreResult<(DatabaseTransaction, rg_db::entities::pull_request::Model)> {
    let mut attempts = 0;
    loop {
        let txn = db
            .begin()
            .await
            .context("db: begin discussion transaction")?;
        use rg_db::entities::repository;
        let repo_locked = repository::Entity::update_many()
            .col_expr(
                repository::Column::UpdatedAt,
                sea_orm::sea_query::Expr::col(repository::Column::UpdatedAt),
            )
            .filter(repository::Column::Id.eq(repo_id))
            .exec(&txn)
            .await;
        if let Err(error) = repo_locked {
            if attempts < 50 && rg_db::is_sqlite_busy(&error) {
                txn.rollback().await?;
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                continue;
            }
            return Err(CoreError::from(error));
        }
        // Defer non-locking reads until both locks have been acquired:
        // MySQL would otherwise pin a snapshot from before the PR lock.
        match pull_request_ops::find_by_id_for_update(&txn, pr_id).await {
            Ok(Some(pr)) if pr.repo_id == repo_id => return Ok((txn, pr)),
            Ok(_) => return Err(CoreError::not_found("pull request not found")),
            Err(error)
                if attempts < 50
                    && error.chain().any(|cause| {
                        cause
                            .downcast_ref::<sea_orm::DbErr>()
                            .is_some_and(rg_db::is_sqlite_busy)
                    }) =>
            {
                txn.rollback().await?;
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(error) => return Err(CoreError::from(error)),
        }
    }
}

/// Acquire the same PR row lock used by lock/unlock before testing the lock.
/// The caller must perform its discussion write and commit on this transaction.
pub async fn begin_discussion_write(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
) -> CoreResult<DatabaseTransaction> {
    Ok(begin_checked_write(db, repo_id, pr_id, actor_id, false)
        .await?
        .0)
}

pub(super) async fn begin_checked_write(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
    closing: bool,
) -> CoreResult<(DatabaseTransaction, rg_db::entities::pull_request::Model)> {
    let (txn, pr) = lock_pr(db, repo_id, pr_id).await?;
    let writer = crate::repo::service::discussion_access(&txn, repo_id, actor_id).await?;
    if closing && pr.author_id != actor_id && !writer {
        return Err(CoreError::forbidden(
            "only the PR author or a repository writer may close this PR",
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
    Ok((txn, pr))
}

/// Change lock state once; repeated requests leave no extra event.
pub async fn set_discussion_locked(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
    locked: bool,
) -> CoreResult<bool> {
    Ok(
        set_discussion_lock_reason(db, repo_id, pr_id, actor_id, locked, None)
            .await?
            .0,
    )
}

pub async fn set_discussion_lock_reason(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
    locked: bool,
    reason: Option<crate::discussion::LockReason>,
) -> CoreResult<(bool, Option<String>)> {
    let (txn, pr) = lock_pr(db, repo_id, pr_id).await?;
    if !crate::repo::service::discussion_access(&txn, repo_id, actor_id).await? {
        return Err(CoreError::forbidden("write access required"));
    }
    let existing = pull_discussion_lock::Entity::find_by_id(pr.id)
        .one(&txn)
        .await?;
    let lock_reason = if locked {
        reason
            .map(|reason| reason.as_str().into())
            .or_else(|| existing.as_ref().and_then(|row| row.lock_reason.clone()))
    } else {
        None
    };
    let changed = locked != existing.is_some()
        || existing
            .as_ref()
            .is_some_and(|row| row.lock_reason != lock_reason);
    if changed {
        match (locked, existing) {
            (true, None) => {
                pull_discussion_lock::ActiveModel {
                    pull_request_id: Set(pr.id),
                    lock_reason: Set(lock_reason.clone()),
                }
                .insert(&txn)
                .await?;
            }
            (true, Some(existing)) => {
                let mut active: pull_discussion_lock::ActiveModel = existing.into();
                active.lock_reason = Set(lock_reason.clone());
                active.update(&txn).await?;
            }
            (false, _) => {
                pull_discussion_lock::Entity::delete_by_id(pr.id)
                    .exec(&txn)
                    .await?;
            }
        }
    }
    if changed {
        pr_event_ops::record(
            &txn,
            repo_id,
            pr.id,
            Some(actor_id),
            if locked {
                "pull_request_locked"
            } else {
                "pull_request_unlocked"
            },
            None,
            serde_json::json!({"lock_reason": lock_reason}),
        )
        .await?;
    }
    txn.commit().await.context("db: commit discussion lock")?;
    Ok((changed, lock_reason))
}
