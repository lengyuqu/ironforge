//! Immutable snapshot and optional transaction-scoped write receipt.
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "issue_artifact_versions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub artifact_id: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub version: i64,
    pub title: String,
    pub body: Option<String>,
    pub operation: Option<String>,
    pub restored_from_version: Option<i64>,
    pub url: Option<String>,
    pub updated_by: Option<i64>,
    pub updated_at: DateTimeUtc,
    pub key_hash: Option<String>,
    pub request_hash: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
impl ActiveModelBehavior for ActiveModel {}
