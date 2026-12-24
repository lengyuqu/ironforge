//! Database operations for pull-request assignees.

use anyhow::{Context, Result};
use chrono::Utc;
use sea_orm::*;

use crate::entities::pull_request_assignee::{
    self, ActiveModel, Entity as AssigneeEntity, Model as Assignee,
};

/// List assignee rows of one pull request in insertion order.
pub async fn list_by_pr(db: &DatabaseConnection, pr_id: i64) -> Result<Vec<Assignee>> {
    AssigneeEntity::find()
        .filter(pull_request_assignee::Column::PrId.eq(pr_id))
        .order_by_asc(pull_request_assignee::Column::Id)
        .all(db)
        .await
        .context("db: list pull-request assignees")
}

/// List assignee user ids of one pull request.
pub async fn list_user_ids_by_pr(db: &DatabaseConnection, pr_id: i64) -> Result<Vec<i64>> {
    Ok(list_by_pr(db, pr_id)
        .await?
        .into_iter()
        .map(|row| row.user_id)
        .collect())
}

/// Add one assignee if not already present. Returns true when a row was added.
pub async fn add<C: ConnectionTrait>(db: &C, pr_id: i64, user_id: i64) -> Result<bool> {
    if AssigneeEntity::find()
        .filter(pull_request_assignee::Column::PrId.eq(pr_id))
        .filter(pull_request_assignee::Column::UserId.eq(user_id))
        .one(db)
        .await
        .context("db: find pull-request assignee")?
        .is_some()
    {
        return Ok(false);
    }
    let model = ActiveModel {
        id: NotSet,
        pr_id: Set(pr_id),
        user_id: Set(user_id),
        created_at: Set(Utc::now()),
    };
    match model.insert(db).await {
        Ok(_) => Ok(true),
        Err(error) => {
            // A concurrent add may win the unique(pr_id, user_id) race.
            if AssigneeEntity::find()
                .filter(pull_request_assignee::Column::PrId.eq(pr_id))
                .filter(pull_request_assignee::Column::UserId.eq(user_id))
                .one(db)
                .await?
                .is_some()
            {
                Ok(false)
            } else {
                Err(error).context("db: add pull-request assignee")
            }
        }
    }
}

/// Find pull-request ids assigned to a user (for the `?assignee=` list filter).
pub async fn list_pr_ids_by_user(db: &DatabaseConnection, user_id: i64) -> Result<Vec<i64>> {
    Ok(AssigneeEntity::find()
        .filter(pull_request_assignee::Column::UserId.eq(user_id))
        .order_by_asc(pull_request_assignee::Column::PrId)
        .all(db)
        .await
        .context("db: find pull requests by assignee")?
        .into_iter()
        .map(|row| row.pr_id)
        .collect())
}

/// Remove one assignee. Returns true when a row was deleted.
pub async fn remove(db: &DatabaseConnection, pr_id: i64, user_id: i64) -> Result<bool> {
    let result = AssigneeEntity::delete_many()
        .filter(pull_request_assignee::Column::PrId.eq(pr_id))
        .filter(pull_request_assignee::Column::UserId.eq(user_id))
        .exec(db)
        .await
        .context("db: remove pull-request assignee")?;
    Ok(result.rows_affected > 0)
}
