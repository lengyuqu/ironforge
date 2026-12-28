//! Organization rules apply to all of the organization's repositories.

use std::collections::BTreeSet;

use rg_db::{
    entities::{organization_branch_rule as org_rule, protected_branch::Model as Rule},
    ops::{org_ops, protected_branch_ops, repo_ops},
};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde_json::{json, Value};

use super::service::rule_matches_ref;
use crate::error::{CoreError, CoreResult};

pub async fn list(db: &DatabaseConnection, org_id: i64) -> CoreResult<Vec<org_rule::Model>> {
    Ok(org_rule::Entity::find()
        .filter(org_rule::Column::OrgId.eq(org_id))
        .order_by_asc(org_rule::Column::BranchName)
        .all(db)
        .await?)
}

pub fn response(rule: &org_rule::Model, organization: &str) -> Value {
    let mut value = json!(rule);
    value["source"] = json!("organization");
    value["organization"] = json!(organization);
    value
}

pub struct Rules {
    pub repository: Vec<Rule>,
    pub inherited: Vec<org_rule::Model>,
}

impl Rules {
    pub async fn load(db: &DatabaseConnection, repo_id: i64) -> CoreResult<Self> {
        let repo = repo_ops::find_by_id(db, repo_id)
            .await?
            .ok_or_else(|| CoreError::not_found("repository not found"))?;
        let repository = protected_branch_ops::list_by_repo(db, repo_id).await?;
        let inherited = match repo.org_id {
            Some(id) => list(db, id).await?,
            None => Vec::new(),
        };
        Ok(Self {
            repository,
            inherited,
        })
    }

    /// All push and direct-commit restrictions apply independently. An actor
    /// exempt from one rule still has to satisfy every other matching rule.
    pub fn all(&self, repo_id: i64) -> Vec<Rule> {
        self.repository
            .iter()
            .cloned()
            .chain(self.inherited.iter().map(|rule| for_repo(rule, repo_id)))
            .collect()
    }

    /// Keep the first repository rule for merge compatibility. Every matching
    /// organization rule adds requirements, even when the local rule is exact.
    pub fn merge(&self, repo_id: i64, branch: &str) -> Option<Rule> {
        let reference = format!("refs/heads/{branch}");
        let local = self
            .repository
            .iter()
            .find(|rule| rule_matches_ref(rule, &reference));
        let mut parents = self
            .inherited
            .iter()
            .map(|rule| for_repo(rule, repo_id))
            .filter(|rule| rule_matches_ref(rule, &reference));
        let mut merged = match local {
            Some(rule) => rule.clone(),
            None => parents.next()?,
        };
        for parent in parents {
            let approvals = required_approvals(&merged).max(required_approvals(&parent));
            merged.required_approvals = approvals;
            merged.require_approval |= parent.require_approval;
            let checks: BTreeSet<String> = required_checks(&merged)
                .into_iter()
                .chain(required_checks(&parent))
                .collect();
            if !checks.is_empty() {
                merged.required_status_checks = Some(json!(checks).to_string());
            } else if !merged.require_status_check && parent.require_status_check {
                merged.required_status_checks = parent.required_status_checks;
            }
            merged.require_status_check |= parent.require_status_check;
            merged.require_signed_commits |= parent.require_signed_commits;
        }
        Some(merged)
    }

    pub async fn effective(
        &self,
        db: &DatabaseConnection,
        repo_id: i64,
        branch: &str,
    ) -> CoreResult<Value> {
        let reference = format!("refs/heads/{branch}");
        let matching: Vec<_> = self
            .all(repo_id)
            .into_iter()
            .filter(|rule| rule_matches_ref(rule, &reference))
            .collect();
        let mut rules: Vec<_> = self
            .repository
            .iter()
            .filter(|rule| rule_matches_ref(rule, &reference))
            .enumerate()
            .map(|(index, rule)| {
                let mut value = json!(rule);
                value["source"] = json!("repository");
                value["applies_to_merge"] = json!(index == 0);
                value
            })
            .collect();
        if let Some(first) = self.inherited.first() {
            let org = org_ops::get_org(db, first.org_id)
                .await?
                .ok_or_else(|| CoreError::not_found("organization not found"))?;
            for rule in &self.inherited {
                if rule_matches_ref(&for_repo(rule, repo_id), &reference) {
                    let mut value = response(rule, &org.name);
                    value["applies_to_merge"] = json!(true);
                    rules.push(value);
                }
            }
        }
        let merge = self.merge(repo_id, branch);
        let approvals = merge.as_ref().and_then(required_approvals);
        let checks = merge.as_ref().map(required_checks).unwrap_or_default();
        let effective = (!matching.is_empty()).then(|| json!({
            "require_pr": matching.iter().any(|rule| rule.require_pr),
            "allow_force_push": matching.iter().all(|rule| rule.allow_force_push),
            "require_signed_commits": matching.iter().any(|rule| rule.require_signed_commits),
            "require_signed_commits_for_merge": merge.as_ref().is_some_and(|rule| rule.require_signed_commits),
            "require_approval": approvals.is_some(),
            "required_approvals": approvals,
            "require_status_check": merge.as_ref().is_some_and(|rule| rule.require_status_check),
            "required_status_checks": checks,
            "allowed_push_user_ids": push_exemptions(matching.iter()),
            "allowed_direct_commit_user_ids": intersect(matching.iter().filter(|rule| rule.require_pr)),
        }));
        Ok(json!({ "branch": branch, "rules": rules, "effective": effective }))
    }
}

fn required_approvals(rule: &Rule) -> Option<i64> {
    rule.require_approval
        .then(|| rule.required_approvals.unwrap_or(1))
}

fn required_checks(rule: &Rule) -> Vec<String> {
    if !rule.require_status_check {
        return Vec::new();
    }
    rule.required_status_checks
        .as_deref()
        .and_then(|value| serde_json::from_str(value).ok())
        .unwrap_or_default()
}

pub(crate) fn push_exemptions<'a>(
    matching: impl Iterator<Item = &'a Rule>,
) -> Option<BTreeSet<i64>> {
    intersect(matching.filter(|rule| rule.require_pr || !rule.allow_force_push))
}

/// None means these rules impose no bypass requirement. An empty intersection
/// means there is a restriction and nobody can bypass it.
fn intersect<'a>(rules: impl Iterator<Item = &'a Rule>) -> Option<BTreeSet<i64>> {
    rules
        .map(|rule| {
            rule.allowed_push_user_ids
                .as_deref()
                .and_then(|value| serde_json::from_str::<BTreeSet<i64>>(value).ok())
                .unwrap_or_default()
        })
        .reduce(|left, right| left.intersection(&right).copied().collect())
}

pub async fn all_for_repo(db: &DatabaseConnection, repo_id: i64) -> CoreResult<Vec<Rule>> {
    Ok(Rules::load(db, repo_id).await?.all(repo_id))
}

pub fn for_repo(rule: &org_rule::Model, repo_id: i64) -> Rule {
    Rule {
        id: rule.id,
        repo_id,
        branch_name: rule.branch_name.clone(),
        require_pr: rule.require_pr,
        require_status_check: rule.require_status_check,
        required_status_checks: rule.required_status_checks.clone(),
        require_approval: rule.require_approval,
        required_approvals: rule.required_approvals,
        allow_force_push: rule.allow_force_push,
        require_signed_commits: rule.require_signed_commits,
        allowed_push_user_ids: rule.allowed_push_user_ids.clone(),
        created_at: rule.created_at,
        updated_at: rule.updated_at,
    }
}
