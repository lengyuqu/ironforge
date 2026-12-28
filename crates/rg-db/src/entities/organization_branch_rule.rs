//! Organization branch protection rules, inherited by repositories they own.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "organization_branch_rules")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// Organization this rule applies to
    pub org_id: i64,
    /// Branch name pattern (exact match or glob)
    pub branch_name: String,
    /// Whether a PR is required to merge into this branch
    pub require_pr: bool,
    /// Whether status checks must pass before merging
    pub require_status_check: bool,
    /// JSON array of required status check names
    pub required_status_checks: Option<String>,
    /// Whether approval is required before merging
    pub require_approval: bool,
    /// Number of required approvals
    pub required_approvals: Option<i64>,
    /// Whether force push is allowed
    pub allow_force_push: bool,
    /// Require every newly introduced commit to pass `git verify-commit`.
    pub require_signed_commits: bool,
    /// JSON array of user IDs allowed to push directly
    pub allowed_push_user_ids: Option<String>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::organization::Entity",
        from = "Column::OrgId",
        to = "super::organization::Column::Id"
    )]
    Organization,
}

impl Related<super::organization::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Organization.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
