//! Persisted organization grant record.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "organization_grants")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub org_id: i64,
    pub user_id: i64,
    pub client_id: String,
    pub version: i64,
    pub membership_id: Option<i64>,
    pub owner_membership_id: Option<i64>,
    pub bounds: Option<String>,
    pub approval_reference: Option<String>,
    pub revoked_at: Option<DateTimeUtc>,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
