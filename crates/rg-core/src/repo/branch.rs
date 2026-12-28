//! Deleting a branch.
//!
//! Clients tidy up after a merge by deleting the head branch. The server refuses
//! the things that would lose work or break a rule, and names the reason:
//! the default branch, a branch a protection rule covers, a branch an open pull
//! request still uses, and a branch that moved since the caller looked at it.
//! Pull requests keep `refs/pull/<n>/head`, so a merged or closed pull request
//! survives its branch.

use rg_db::DatabaseConnection;

use crate::branch_protection::service::rule_matches_ref;

/// What a delete (or a dry run of one) did or would do.
#[derive(Debug, Clone)]
pub struct DeleteBranchReport {
    pub branch: String,
    /// The commit the branch pointed at, i.e. what is lost from the branch.
    pub sha: String,
    pub dry_run: bool,
}

/// Why a branch could not be deleted.
#[derive(Debug)]
pub enum DeleteBranchError {
    /// The name is not a usable branch name.
    InvalidName(String),
    NotFound,
    /// It is the repository's default branch.
    DefaultBranch,
    /// A branch protection rule covers it; carries the rule's pattern.
    Protected(String),
    /// Open pull requests still use it, as `(repository id, number)`.
    OpenPullRequests(Vec<(i64, i64)>),
    /// The branch is at `current`, not at `expected`.
    RefAdvanced {
        current: String,
        expected: String,
    },
    /// The repository is archived and read-only.
    Archived,
    /// The route resolved a repository that was renamed or transferred.
    RepositoryChanged,
    Other(anyhow::Error),
}

/// A short, client-facing reason for a refused deletion.
///
/// Used by the REST handler, the HTTP push path and the SSH push path so all
/// three answer with the same sentence; `git push --delete` shows it verbatim as
/// the `ng <ref> <reason>` line.
pub fn delete_branch_message(error: &DeleteBranchError) -> String {
    match error {
        DeleteBranchError::InvalidName(message) => message.clone(),
        DeleteBranchError::NotFound => "no such branch".to_string(),
        DeleteBranchError::DefaultBranch => "the default branch cannot be deleted".to_string(),
        DeleteBranchError::Protected(pattern) => {
            format!("the branch is protected by rule {pattern}")
        }
        DeleteBranchError::OpenPullRequests(_) => {
            "open pull requests still use this branch".to_string()
        }
        DeleteBranchError::RefAdvanced { current, .. } => {
            format!("the branch is now at {current}")
        }
        DeleteBranchError::Archived => "the repository is archived".to_string(),
        DeleteBranchError::RepositoryChanged => "the repository identity changed".to_string(),
        DeleteBranchError::Other(error) => {
            tracing::warn!(%error, "deleting a branch failed");
            "the branch could not be deleted".to_string()
        }
    }
}

impl From<anyhow::Error> for DeleteBranchError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// A branch name safe to turn into `refs/heads/<name>`: non-empty, no control
/// characters, no `..`, no leading `-` or `/`, no trailing `/` or `.lock`, none
/// of git's other forbidden characters.
fn valid_branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '/'])
        && !name.ends_with(['/', '.'])
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("@{")
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
}

/// Delete `branch` of `repo` (a bare repository at `repo_path`).
///
/// `expected_sha` makes the delete a compare-and-swap: it only happens while the
/// branch is still at that commit. With `dry_run` every check runs and nothing is
/// deleted.
pub async fn delete_branch(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    repo_path: &std::path::Path,
    branch: &str,
    expected_sha: Option<&str>,
    dry_run: bool,
) -> Result<DeleteBranchReport, DeleteBranchError> {
    let _guard = super::ref_safety::lock_repositories(&[repo.id]).await;
    delete_branch_locked(db, repo, repo_path, branch, expected_sha, dry_run).await
}

/// Caller holds the repository safety lock. Use this for a rename preflight
/// when the caller must keep that lock until the rename is complete.
pub async fn delete_branch_locked(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    repo_path: &std::path::Path,
    branch: &str,
    expected_sha: Option<&str>,
    dry_run: bool,
) -> Result<DeleteBranchReport, DeleteBranchError> {
    let current_repo = rg_db::ops::repo_ops::find_by_id(db, repo.id)
        .await?
        .filter(|current| current.deleted_at.is_none())
        .ok_or(DeleteBranchError::NotFound)?;
    if current_repo.owner_id != repo.owner_id
        || current_repo.org_id != repo.org_id
        || current_repo.name != repo.name
    {
        return Err(DeleteBranchError::RepositoryChanged);
    }
    let repo = &current_repo;
    if repo.archived {
        return Err(DeleteBranchError::Archived);
    }
    if !valid_branch_name(branch) {
        return Err(DeleteBranchError::InvalidName(format!(
            "'{branch}' is not a valid branch name"
        )));
    }
    let refname = format!("refs/heads/{branch}");
    let current = rg_git::ops::try_rev_parse(repo_path, &refname)
        .ok()
        .flatten()
        .ok_or(DeleteBranchError::NotFound)?;

    if branch == repo.default_branch {
        return Err(DeleteBranchError::DefaultBranch);
    }
    let rules = crate::branch_protection::organization::all_for_repo(db, repo.id)
        .await
        .map_err(|error| DeleteBranchError::Other(error.into()))?;
    if let Some(rule) = rules.iter().find(|rule| rule_matches_ref(rule, &refname)) {
        return Err(DeleteBranchError::Protected(rule.branch_name.clone()));
    }
    let open = rg_db::ops::pull_request_ops::list_open_using_branch(db, repo.id, branch).await?;
    if !open.is_empty() {
        return Err(DeleteBranchError::OpenPullRequests(
            open.iter().map(|pr| (pr.repo_id, pr.number)).collect(),
        ));
    }
    if let Some(expected) = expected_sha {
        if current != expected {
            return Err(DeleteBranchError::RefAdvanced {
                current,
                expected: expected.to_string(),
            });
        }
    }
    if !dry_run {
        let links = crate::issue::stage_branch_links(db, repo.id, branch, None)
            .await
            .map_err(|err| DeleteBranchError::Other(err.into()))?;
        // Delete only if the branch is still where it was when it was checked.
        if let Err(error) = rg_git::ops::delete_ref_if(repo_path, &refname, &current) {
            let now = rg_git::ops::try_rev_parse(repo_path, &refname)
                .ok()
                .flatten();
            return Err(match now {
                Some(now) if now != current => DeleteBranchError::RefAdvanced {
                    current: now,
                    expected: current,
                },
                None => DeleteBranchError::NotFound,
                Some(_) => DeleteBranchError::Other(error),
            });
        }
        if let Some(tx) = links {
            tx.commit()
                .await
                .map_err(|err| DeleteBranchError::Other(err.into()))?;
        }
    }
    Ok(DeleteBranchReport {
        branch: branch.to_string(),
        sha: current,
        dry_run,
    })
}

#[cfg(test)]
mod tests {
    use super::valid_branch_name;

    #[test]
    fn branch_names_are_checked_before_they_become_ref_names() {
        for good in ["feature", "agent/pass", "release/1.2", "a-b_c", "x.y"] {
            assert!(valid_branch_name(good), "{good}");
        }
        for bad in [
            "", "-x", "/x", "x/", "x.", "x.lock", "a..b", "a//b", "a b", "a~b", "a^b", "a:b",
            "a?b", "a*b", "a[b", "a\\b", "a@{b", "a\u{7}b",
        ] {
            assert!(!valid_branch_name(bad), "{bad:?}");
        }
    }
}
