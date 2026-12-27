//! Project entity — maps to the `projects` table.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "projects")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// The personal owner or the owning organization’s owner account.
    pub owner_id: i64,
    /// Null for personal projects. Organization ownership is immutable.
    pub organization_id: Option<i64>,
    pub name: String,
    pub description: Option<String>,
    pub readme: Option<String>,
    pub visibility: String,
    /// `open` or `closed`. A closed project refuses item writes.
    pub state: String,
    pub is_template: bool,
    pub deleted_at: Option<DateTimeUtc>,
    /// Optimistic-concurrency version; every accepted write increments it.
    pub version: i64,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::OwnerId",
        to = "super::user::Column::Id"
    )]
    User,
    #[sea_orm(has_many = "super::project_item::Entity")]
    Items,
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl Related<super::project_item::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Items.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
