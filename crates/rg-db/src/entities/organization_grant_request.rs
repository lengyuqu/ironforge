//! Persisted organization grant request record.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "organization_grant_requests")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub grant_id: i64,
    pub source_pat_id: i64,
    pub base_version: i64,
    pub membership_id: i64,
    pub owner_membership_id: Option<i64>,
    pub previous_bounds: Option<String>,
    pub requested_bounds: String,
    pub state: String,
    pub created_at: DateTimeUtc,
    pub review_expires_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
