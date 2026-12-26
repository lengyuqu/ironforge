//! Project item entity — maps to the `project_items` table.
//!
//! An item's stable identity is `(project_id, object_type,
//! object_id)`. `object_type` is `issue` or `pr`; `object_id` is the database
//! id of that issue or pull request. The repository follows issue transfers.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "project_items")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub project_id: i64,
    pub source_repo_id: i64,
    /// `issue` or `pr`.
    pub object_type: String,
    /// Database id of the source issue or pull request.
    pub object_id: i64,
    /// Built-in status: `todo`, `in_progress` or `done`.
    pub status: String,
    pub note: Option<String>,
    pub archived: bool,
    /// Optimistic-concurrency version; every accepted write increments it.
    pub version: i64,
    pub created_by: i64,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::project::Entity",
        from = "Column::ProjectId",
        to = "super::project::Column::Id"
    )]
    Project,
    #[sea_orm(
        belongs_to = "super::repository::Entity",
        from = "Column::SourceRepoId",
        to = "super::repository::Column::Id"
    )]
    Repository,
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::CreatedBy",
        to = "super::user::Column::Id"
    )]
    User,
}

impl Related<super::project::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Project.def()
    }
}

impl Related<super::repository::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Repository.def()
    }
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
