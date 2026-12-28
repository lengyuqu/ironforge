use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "fork_pr_edit_grants")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub pr_id: i64,
    pub version: i64,
    pub enabled: bool,
    pub source_repo_id: i64,
    pub source_owner_id: i64,
    pub source_org_id: Option<i64>,
    pub target_owner_id: i64,
    pub target_org_id: Option<i64>,
    pub head_branch: String,
    pub base_branch: String,
    pub granted_by: i64,
}

#[derive(Clone, Copy, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::pull_request::Entity",
        from = "Column::PrId",
        to = "super::pull_request::Column::Id"
    )]
    PullRequest,
}

impl ActiveModelBehavior for ActiveModel {}
