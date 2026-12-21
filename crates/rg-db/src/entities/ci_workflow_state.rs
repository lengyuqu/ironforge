//! SeaORM entity for `ci_workflow_states` table.
//!
//! One row per (repository, workflow definition) that has been switched off or
//! back on. A workflow with no row is enabled — the default is absence, not a
//! row, so a new workflow file needs no provisioning.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "ci_workflow_states")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub repo_id: i64,
    /// The definition's stable id: a repository-relative path.
    pub workflow_id: String,
    pub enabled: bool,
    /// Optimistic-concurrency counter, incremented by every write.
    pub version: i64,
    /// Last writer. `None` for changes made without an actor (migration,
    /// system action).
    pub updated_by_id: Option<i64>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::repository::Entity",
        from = "Column::RepoId",
        to = "super::repository::Column::Id"
    )]
    Repository,
}

impl Related<super::repository::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Repository.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
