//! Database operations for cross-repository projects and their items.

use anyhow::{Context, Result};
use sea_orm::sea_query::Expr;
use sea_orm::*;

use crate::entities::project::{
    self, ActiveModel as ProjectAM, Entity as ProjectEntity, Model as Project,
};
use crate::entities::project_item::{
    self, ActiveModel as ItemAM, Entity as ItemEntity, Model as ProjectItem,
};

// ── Projects ─────────────────────────────────────────────────────────────

pub async fn create_project<C: ConnectionTrait>(db: &C, model: ProjectAM) -> Result<Project> {
    model.insert(db).await.context("db: create project")
}

pub async fn find_project_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<Project>> {
    ProjectEntity::find_by_id(id)
        .filter(project::Column::DeletedAt.is_null())
        .one(db)
        .await
        .context("db: find project")
}

/// List projects in one organization or personal namespace, newest first. `state` optionally filters to
/// `open` or `closed`.
pub async fn list_projects_by_owner(
    db: &DatabaseConnection,
    owner_id: i64,
    organization_id: Option<i64>,
    state: Option<&str>,
    templates_only: bool,
) -> Result<Vec<Project>> {
    let mut query = match organization_id {
        Some(id) => ProjectEntity::find().filter(project::Column::OrganizationId.eq(id)),
        None => ProjectEntity::find()
            .filter(project::Column::OrganizationId.is_null())
            .filter(project::Column::OwnerId.eq(owner_id)),
    };
    query = query.filter(project::Column::DeletedAt.is_null());
    if templates_only {
        query = query.filter(project::Column::IsTemplate.eq(true));
    }
    if let Some(state) = state {
        query = query.filter(project::Column::State.eq(state));
    }
    query
        .order_by_desc(project::Column::Id)
        .all(db)
        .await
        .context("db: list projects by owner")
}

#[derive(Debug, Default)]
pub struct ProjectChanges {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub readme: Option<Option<String>>,
    pub visibility: Option<String>,
    pub state: Option<String>,
}

/// Update a project only when its version still equals `expected_version`.
/// Returns the updated row, or `None` when the conditional update matched
/// nothing (missing row or stale version — the caller distinguishes).
pub async fn update_project_if_version<C: ConnectionTrait>(
    db: &C,
    id: i64,
    expected_version: i64,
    changes: ProjectChanges,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Project>> {
    let mut update = ProjectEntity::update_many()
        .col_expr(
            project::Column::Version,
            Expr::col(project::Column::Version).add(1),
        )
        .col_expr(project::Column::UpdatedAt, Expr::value(now))
        .filter(project::Column::Id.eq(id))
        .filter(project::Column::DeletedAt.is_null())
        .filter(project::Column::Version.eq(expected_version));
    if let Some(name) = changes.name {
        update = update.col_expr(project::Column::Name, Expr::value(name));
    }
    if let Some(description) = changes.description {
        update = update.col_expr(project::Column::Description, Expr::value(description));
    }
    if let Some(readme) = changes.readme {
        update = update.col_expr(project::Column::Readme, Expr::value(readme));
    }
    if let Some(visibility) = changes.visibility {
        update = update.col_expr(project::Column::Visibility, Expr::value(visibility));
    }
    if let Some(state) = changes.state {
        update = update.col_expr(project::Column::State, Expr::value(state));
    }
    let result = update
        .exec(db)
        .await
        .context("db: update project if version")?;
    if result.rows_affected == 0 {
        return Ok(None);
    }
    ProjectEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: reload project after update")
}

// ── Items ────────────────────────────────────────────────────────────────

/// Acquire the same project row that close/reopen updates, before any item
/// mutation. The no-op write also acquires SQLite's writer lock before a read.
/// Do not rely on rows_affected for no-op updates on MySQL.
pub async fn lock_project_for_item_write(
    tx: &DatabaseTransaction,
    id: i64,
) -> Result<Option<Project>> {
    ProjectEntity::update_many()
        .col_expr(project::Column::Id, Expr::col(project::Column::Id))
        .filter(project::Column::Id.eq(id))
        .exec(tx)
        .await
        .context("db: lock project for item write")?;
    ProjectEntity::find_by_id(id)
        .one(tx)
        .await
        .context("db: reload locked project")
}

pub async fn create_item<C: ConnectionTrait>(db: &C, model: ItemAM) -> Result<ProjectItem> {
    model.insert(db).await.context("db: create project item")
}

pub async fn find_item_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<ProjectItem>> {
    ItemEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find project item")
}

/// All items of a project, newest first. The service filters this set by
/// current source-object visibility before counting or paginating it.
pub async fn list_items_by_project<C: ConnectionTrait>(
    db: &C,
    project_id: i64,
) -> Result<Vec<ProjectItem>> {
    ItemEntity::find()
        .filter(project_item::Column::ProjectId.eq(project_id))
        .order_by_desc(project_item::Column::Id)
        .all(db)
        .await
        .context("db: list project items")
}

/// Find an item by stable object identity; repository location may change.
pub async fn find_item_by_identity<C: ConnectionTrait>(
    db: &C,
    project_id: i64,
    object_type: &str,
    object_id: i64,
) -> Result<Option<ProjectItem>> {
    ItemEntity::find()
        .filter(project_item::Column::ProjectId.eq(project_id))
        .filter(project_item::Column::ObjectType.eq(object_type))
        .filter(project_item::Column::ObjectId.eq(object_id))
        .one(db)
        .await
        .context("db: find project item by source")
}

/// Update an item only when its version still equals `expected_version`.
/// Returns the updated row or `None` when nothing matched.
pub async fn update_item_if_version<C: ConnectionTrait>(
    db: &C,
    id: i64,
    expected_version: i64,
    status: Option<String>,
    note: Option<Option<String>>,
    archived: Option<bool>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<ProjectItem>> {
    let mut update = ItemEntity::update_many()
        .col_expr(
            project_item::Column::Version,
            Expr::col(project_item::Column::Version).add(1),
        )
        .col_expr(project_item::Column::UpdatedAt, Expr::value(now))
        .filter(project_item::Column::Id.eq(id))
        .filter(project_item::Column::Version.eq(expected_version));
    if let Some(status) = status {
        update = update.col_expr(project_item::Column::Status, Expr::value(status));
    }
    if let Some(note) = note {
        update = update.col_expr(project_item::Column::Note, Expr::value(note));
    }
    if let Some(archived) = archived {
        update = update.col_expr(project_item::Column::Archived, Expr::value(archived));
    }
    let result = update
        .exec(db)
        .await
        .context("db: update project item if version")?;
    if result.rows_affected == 0 {
        return Ok(None);
    }
    ItemEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: reload project item after update")
}

/// Delete an item only when its version still equals `expected_version`.
/// Returns how many rows were removed (0 or 1).
pub async fn delete_item_if_version<C: ConnectionTrait>(
    db: &C,
    id: i64,
    expected_version: i64,
) -> Result<u64> {
    let result = ItemEntity::delete_many()
        .filter(project_item::Column::Id.eq(id))
        .filter(project_item::Column::Version.eq(expected_version))
        .exec(db)
        .await
        .context("db: delete project item if version")?;
    Ok(result.rows_affected)
}
