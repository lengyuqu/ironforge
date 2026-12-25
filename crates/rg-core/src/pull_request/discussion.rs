//! Serialize discussion lock changes with PR discussion writes.
use crate::error::{CoreContext, CoreError, CoreResult};
use rg_db::entities::pull_discussion_lock;
use rg_db::ops::{pr_event_ops, pull_request_ops, repo_ops};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, Set, TransactionTrait,
};

async fn may_write(db: &DatabaseConnection, repo_id: i64, actor_id: i64) -> CoreResult<bool> {
    let repo = repo_ops::find_by_id(db, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    if repo.archived {
        return Err(CoreError::forbidden("repository is archived"));
    }
    crate::repo::service::can_write_repo(db, &repo, Some(actor_id)).await
}

async fn lock_pr(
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
        let repo = repository::Entity::find_by_id(repo_id)
            .one(&txn)
            .await?
            .filter(|repo| repo.deleted_at.is_none())
            .ok_or_else(|| CoreError::not_found("repository not found"))?;
        if repo.archived {
            return Err(CoreError::forbidden("repository is archived"));
        }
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
    let writer = may_write(db, repo_id, actor_id).await?;
    let (txn, pr) = lock_pr(db, repo_id, pr_id).await?;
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
    Ok(txn)
}

/// Change lock state once; repeated requests leave no extra event.
pub async fn set_discussion_locked(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
    locked: bool,
) -> CoreResult<bool> {
    if !may_write(db, repo_id, actor_id).await? {
        return Err(CoreError::forbidden("write access required"));
    }
    let (txn, pr) = lock_pr(db, repo_id, pr_id).await?;
    let existing = pull_discussion_lock::Entity::find_by_id(pr.id)
        .one(&txn)
        .await?;
    if locked && existing.is_none() {
        pull_discussion_lock::ActiveModel {
            pull_request_id: Set(pr.id),
        }
        .insert(&txn)
        .await?;
    } else if !locked && existing.is_some() {
        pull_discussion_lock::Entity::delete_by_id(pr.id)
            .exec(&txn)
            .await?;
    }
    let changed = locked != existing.is_some();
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
            serde_json::json!({}),
        )
        .await?;
    }
    txn.commit().await.context("db: commit discussion lock")?;
    Ok(changed)
}
