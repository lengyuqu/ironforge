//! Resolve and update repository-local pull request merge settings.

use rg_db::entities::repository_merge_policy as entity;
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::pull_request::MergeStrategy;

pub const STRATEGY_DISABLED: &str = "MERGE_STRATEGY_DISABLED";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MergePolicy {
    pub version: i64,
    pub default_merge_method: MergeStrategy,
    pub allow_merge: bool,
    pub allow_squash: bool,
    pub allow_rebase: bool,
    pub delete_branch_on_merge: bool,
}

impl Default for MergePolicy {
    fn default() -> Self {
        Self {
            version: 0,
            default_merge_method: MergeStrategy::Merge,
            allow_merge: true,
            allow_squash: true,
            allow_rebase: true,
            delete_branch_on_merge: false,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergePolicyPatch {
    pub default_merge_method: Option<MergeStrategy>,
    pub allow_merge: Option<bool>,
    pub allow_squash: Option<bool>,
    pub allow_rebase: Option<bool>,
    pub delete_branch_on_merge: Option<bool>,
}

impl MergePolicy {
    pub fn allows(self, strategy: MergeStrategy) -> bool {
        match strategy {
            MergeStrategy::Merge => self.allow_merge,
            MergeStrategy::Squash => self.allow_squash,
            MergeStrategy::Rebase => self.allow_rebase,
        }
    }

    pub fn require(self, strategy: MergeStrategy) -> CoreResult<()> {
        if self.allows(strategy) {
            Ok(())
        } else {
            Err(CoreError::coded(
                409,
                STRATEGY_DISABLED,
                format!(
                    "repository merge policy disables {}; select an allowed method or have a repository administrator change the policy",
                    strategy.as_str()
                ),
            ))
        }
    }

    fn apply(self, patch: MergePolicyPatch) -> CoreResult<Self> {
        let updated = Self {
            version: self.version,
            default_merge_method: patch
                .default_merge_method
                .unwrap_or(self.default_merge_method),
            allow_merge: patch.allow_merge.unwrap_or(self.allow_merge),
            allow_squash: patch.allow_squash.unwrap_or(self.allow_squash),
            allow_rebase: patch.allow_rebase.unwrap_or(self.allow_rebase),
            delete_branch_on_merge: patch
                .delete_branch_on_merge
                .unwrap_or(self.delete_branch_on_merge),
        };
        if !updated.allow_merge && !updated.allow_squash && !updated.allow_rebase {
            return Err(CoreError::invalid_input(
                "at least one merge method must be allowed",
            ));
        }
        if !updated.allows(updated.default_merge_method) {
            return Err(CoreError::invalid_input(
                "the default merge method must be allowed",
            ));
        }
        Ok(updated)
    }
}

/// No row is the original merge behavior for every repository until edited.
pub async fn get(db: &impl ConnectionTrait, repo_id: i64) -> CoreResult<MergePolicy> {
    let Some(row) = entity::Entity::find_by_id(repo_id).one(db).await? else {
        return Ok(MergePolicy::default());
    };
    let default_merge_method = MergeStrategy::parse(&row.default_merge_method)
        .map_err(|_| CoreError::internal("invalid stored default merge method"))?;
    Ok(MergePolicy {
        version: row.version,
        default_merge_method,
        allow_merge: row.allow_merge,
        allow_squash: row.allow_squash,
        allow_rebase: row.allow_rebase,
        delete_branch_on_merge: row.delete_branch_on_merge,
    })
}

/// The settings transaction holds the owning repository row lock before calling
/// this function. It serializes the first insert as well as subsequent updates.
pub async fn update_locked(
    db: &sea_orm::DatabaseTransaction,
    repo_id: i64,
    expected_version: i64,
    patch: MergePolicyPatch,
) -> CoreResult<MergePolicy> {
    let current = get(db, repo_id).await?;
    if expected_version != current.version {
        return Err(CoreError::coded(
            409,
            "MERGE_POLICY_CHANGED",
            "repository merge policy changed; reload before saving",
        ));
    }
    let mut updated = current.apply(patch)?;
    if updated == current {
        return Ok(current);
    }
    updated.version = current.version + 1;
    let active = entity::ActiveModel {
        repo_id: Set(repo_id),
        version: Set(updated.version),
        default_merge_method: Set(updated.default_merge_method.as_str().to_string()),
        allow_merge: Set(updated.allow_merge),
        allow_squash: Set(updated.allow_squash),
        allow_rebase: Set(updated.allow_rebase),
        delete_branch_on_merge: Set(updated.delete_branch_on_merge),
    };
    if current.version == 0 {
        active.insert(db).await?;
    } else {
        active.update(db).await?;
    }
    Ok(updated)
}

/// Keep the explicit method selected by a caller and use the repository default
/// for requests without one. Legacy clients always supplied a strategy.
pub fn select(
    policy: MergePolicy,
    strategy: Option<&str>,
    use_repository_default: bool,
) -> CoreResult<MergeStrategy> {
    if use_repository_default {
        if strategy.is_some_and(|raw| raw != "merge") {
            return Err(CoreError::invalid_input(
                "use_repository_default only accepts the legacy merge fallback",
            ));
        }
        return Ok(policy.default_merge_method);
    }
    strategy
        .map(MergeStrategy::parse)
        .transpose()
        .map(|method| method.unwrap_or(policy.default_merge_method))
}
