//! Database operations for push mirrors.

use anyhow::{Context, Result};
use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::*;

use crate::entities::push_mirror::{self, ActiveModel, Entity as PushMirrorEntity, Model};

/// Create a push mirror record.
pub async fn create(db: &DatabaseConnection, model: ActiveModel) -> Result<Model> {
    model.insert(db).await.context("db: create push mirror")
}

/// Find a push mirror by ID.
pub async fn find_by_id(db: &DatabaseConnection, id: i64) -> Result<Option<Model>> {
    PushMirrorEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find push mirror by id")
}

/// Find the push mirror configured for a repository.
pub async fn find_by_repo_id(db: &DatabaseConnection, repo_id: i64) -> Result<Option<Model>> {
    PushMirrorEntity::find()
        .filter(push_mirror::Column::RepoId.eq(repo_id))
        .one(db)
        .await
        .context("db: find push mirror by repo_id")
}

/// Update a push mirror record.
pub async fn update(db: &DatabaseConnection, model: ActiveModel) -> Result<Model> {
    model.update(db).await.context("db: update push mirror")
}

/// A remote response must not revert a setting changed while Git was running.
pub async fn record_result(
    db: &DatabaseConnection,
    mirror: &Model,
    error: Option<String>,
) -> Result<()> {
    let now = Utc::now();
    let success = error.is_none();
    let status = if success {
        push_mirror::STATUS_ACTIVE
    } else {
        push_mirror::STATUS_ERROR
    };
    let mut update = PushMirrorEntity::update_many()
        .col_expr(push_mirror::Column::Status, Expr::value(status))
        .col_expr(push_mirror::Column::LastPushError, Expr::value(error))
        .col_expr(push_mirror::Column::UpdatedAt, Expr::value(now))
        .filter(push_mirror::Column::Id.eq(mirror.id))
        .filter(push_mirror::Column::UpdatedAt.eq(mirror.updated_at))
        .filter(push_mirror::Column::Status.eq(&mirror.status))
        .filter(push_mirror::Column::Url.eq(&mirror.url))
        .filter(push_mirror::Column::PushTags.eq(mirror.push_tags))
        .filter(push_mirror::Column::TriggerMode.eq(&mirror.trigger_mode));
    if success {
        update = update.col_expr(push_mirror::Column::LastPushAt, Expr::value(now));
    }
    update
        .exec(db)
        .await
        .context("db: record push mirror result")?;
    Ok(())
}

/// Delete a push mirror by ID.
pub async fn delete_by_id(db: &DatabaseConnection, id: i64) -> Result<()> {
    PushMirrorEntity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete push mirror")?;
    Ok(())
}

/// Every active push mirror, for the operator view.
pub async fn list_active(db: &DatabaseConnection) -> Result<Vec<Model>> {
    PushMirrorEntity::find()
        .filter(push_mirror::Column::Status.eq(push_mirror::STATUS_ACTIVE))
        .all(db)
        .await
        .context("db: list active push mirrors")
}
