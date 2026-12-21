use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// A plain (non-secret) CI variable. `environment` is `""` for a
/// repository-wide variable; otherwise it scopes the value to jobs that name
/// that deployment environment.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "ci_variables")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub repo_id: i64,
    pub name: String,
    pub value: String,
    pub environment: String,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
