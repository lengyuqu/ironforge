//! Report conditional source-branch cleanup separately from a completed merge.

use std::path::Path;

use rg_db::entities::{pull_request, repository};
use rg_db::DatabaseConnection;
use serde::Serialize;

use crate::repo::{branch, merge_policy, ref_safety, service};

#[derive(Debug, Serialize)]
pub struct MergeBranchCleanup {
    pub status: &'static str,
    pub branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<&'static str>,
}

impl MergeBranchCleanup {
    fn skipped(branch: &str, reason: impl Into<String>, remediation: &'static str) -> Self {
        Self {
            status: "skipped",
            branch: branch.to_string(),
            merged_head_sha: None,
            reason: Some(reason.into()),
            remediation: Some(remediation),
        }
    }

    fn failed(branch: &str) -> Self {
        Self {
            status: "failed",
            branch: branch.to_string(),
            merged_head_sha: None,
            reason: Some("source branch cleanup failed".into()),
            remediation: Some(
                "inspect the branch and retry a guarded delete with the merged head SHA",
            ),
        }
    }
}

pub(super) async fn cleanup(
    db: &DatabaseConnection,
    repo: &repository::Model,
    path: &Path,
    pr: &pull_request::Model,
    actor: Option<i64>,
    merged_head: Option<&str>,
) -> MergeBranchCleanup {
    let mut report = cleanup_inner(db, repo, path, pr, actor, merged_head).await;
    report.merged_head_sha = merged_head.map(str::to_string);
    if let Err(error) = rg_db::ops::pr_event_ops::record(
        db,
        repo.id,
        pr.id,
        actor,
        "merge_branch_cleanup",
        report.reason.clone(),
        serde_json::json!({ "cleanup": report }),
    )
    .await
    {
        tracing::warn!(pr_id = pr.id, %error, "could not record source branch cleanup");
    }
    report
}

async fn cleanup_inner(
    db: &DatabaseConnection,
    repo: &repository::Model,
    path: &Path,
    pr: &pull_request::Model,
    actor: Option<i64>,
    merged_head: Option<&str>,
) -> MergeBranchCleanup {
    use branch::DeleteBranchError;
    let branch = pr.head_branch.as_str();
    let Some(sha) = merged_head else {
        return MergeBranchCleanup::skipped(
            branch,
            "the source branch belongs to a fork",
            "leave the fork branch in place or manage it separately from the fork",
        );
    };
    if branch == pr.base_branch {
        return MergeBranchCleanup::skipped(
            branch,
            "the source is also the merge target",
            "keep the target branch",
        );
    }
    let _guard = ref_safety::lock_repositories(&[repo.id]).await;
    match merge_policy::get(db, repo.id).await {
        Ok(policy) if policy.delete_branch_on_merge => {}
        Ok(_) => {
            return MergeBranchCleanup::skipped(
                branch,
                "repository policy no longer enables source branch cleanup",
                "review the repository merge policy before removing the branch",
            )
        }
        Err(error) => {
            tracing::warn!(repo_id = repo.id, %error, "could not read repository merge policy for cleanup");
            return MergeBranchCleanup::failed(branch);
        }
    }
    if let Some(actor) = actor {
        let current = match rg_db::ops::repo_ops::find_by_id(db, repo.id).await {
            Ok(Some(current)) => current,
            _ => return MergeBranchCleanup::failed(branch),
        };
        match service::can_write_repo(db, &current, Some(actor)).await {
            Ok(true) => {}
            Ok(false) => {
                return MergeBranchCleanup::skipped(
                    branch,
                    "the merging actor no longer has repository write access",
                    "ask an authorized repository writer to inspect the branch",
                )
            }
            Err(error) => {
                tracing::warn!(repo_id = repo.id, %error, "could not verify branch cleanup permission");
                return MergeBranchCleanup::failed(branch);
            }
        }
    }
    match branch::delete_branch_locked(db, repo, path, branch, Some(sha), false).await {
        Ok(_) => MergeBranchCleanup {
            status: "deleted",
            branch: branch.to_string(),
            merged_head_sha: None,
            reason: None,
            remediation: None,
        },
        Err(DeleteBranchError::NotFound) => MergeBranchCleanup::skipped(
            branch,
            "the source branch is already absent",
            "no action required",
        ),
        Err(DeleteBranchError::Other(error)) => {
            tracing::warn!(repo_id = repo.id, %error, "source branch cleanup failed");
            MergeBranchCleanup::failed(branch)
        }
        Err(error) => {
            let remediation = match error {
                DeleteBranchError::DefaultBranch | DeleteBranchError::Protected(_) => {
                    "keep the branch while it is default or protected"
                }
                DeleteBranchError::OpenPullRequests(_) => {
                    "complete other open pull requests before reviewing the branch for deletion"
                }
                DeleteBranchError::RefAdvanced { .. } => {
                    "review the new commits before considering a guarded delete"
                }
                _ => "re-read the repository and inspect the branch before attempting deletion",
            };
            MergeBranchCleanup::skipped(branch, branch::delete_branch_message(&error), remediation)
        }
    }
}
