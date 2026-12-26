//! Drafts are local to a project, with conversion receipts retained on deletion of the issue.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "project_drafts")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub status: String,
    pub archived: bool,
    pub field_values: Json,
    pub iteration_id: Option<i64>,
    pub version: i64,
    pub converted_repo_id: Option<i64>,
    pub converted_issue_id: Option<i64>,
    pub converted_item_id: Option<i64>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
