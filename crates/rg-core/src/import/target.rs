use std::path::{Path, PathBuf};

use rg_db::entities::{import_task::Model as ImportTask, repository::Model as Repository};
use rg_db::ops::{import_task_ops, org_ops, repo_ops, user_ops};
use sea_orm::DatabaseConnection;

use crate::error::{CoreError, CoreResult};
use crate::repo::service::{can_write_repo, create_repo_with_opts, CreateRepoOptions};

/// Source repository settings carried into a newly created import target.
#[derive(Debug, Default, Clone)]
pub(super) struct RepoMetadata {
    pub description: Option<String>,
    pub topics: Vec<String>,
    pub site: Option<String>,
    pub license: Option<String>,
    pub default_branch: Option<String>,
}

impl RepoMetadata {
    /// Number of non-empty fields present on the source.
    fn field_count(&self) -> usize {
        [
            self.description
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
            !self.topics.is_empty(),
            self.site
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
            self.license
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
            self.default_branch
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
        ]
        .into_iter()
        .filter(|present| *present)
        .count()
    }

    fn topics_json(&self) -> Option<String> {
        if self.topics.is_empty() {
            None
        } else {
            serde_json::to_string(&self.topics).ok()
        }
    }
}

pub(super) struct AuthorizedTarget {
    pub owner: String,
    pub name: String,
    pub repository: Option<Repository>,
    org_id: Option<i64>,
}

/// Check the target with the same rules as ordinary repository creation and writes.
pub(super) async fn authorize(
    db: &DatabaseConnection,
    actor_id: i64,
    owner: &str,
    name: &str,
    bound_id: Option<i64>,
) -> CoreResult<AuthorizedTarget> {
    crate::validate_repo_name(name)?;
    if !user_ops::find_by_id(db, actor_id)
        .await?
        .is_some_and(|actor| actor.is_active)
    {
        return Err(CoreError::forbidden(
            "the import requester is no longer active",
        ));
    }

    let (owner, org_id, namespace_owner, repository) =
        if let Some(user) = user_ops::find_by_username(db, owner).await? {
            let repository = repo_ops::find_by_owner_and_name(db, user.id, name).await?;
            (user.username, None, user.id, repository)
        } else if let Some(org) = org_ops::get_org_by_name(db, owner).await? {
            let repository = repo_ops::find_by_org_and_name(db, org.id, name).await?;
            (org.name, Some(org.id), org.owner_id, repository)
        } else {
            return Err(CoreError::not_found("import target owner not found"));
        };

    if bound_id.is_some_and(|id| repository.as_ref().map(|repo| repo.id) != Some(id)) {
        return Err(CoreError::conflict(
            "the import target repository has changed",
        ));
    }

    let name = if let Some(repo) = &repository {
        if !can_write_repo(db, repo, Some(actor_id)).await? {
            return Err(CoreError::forbidden(
                "write access to the import target repository is required",
            ));
        }
        repo.name.clone()
    } else {
        crate::agent::ensure_human(db, actor_id).await?;
        let can_create = match org_id {
            Some(id) => org_ops::is_org_member(db, id, actor_id).await?,
            None => actor_id == namespace_owner,
        };
        if !can_create {
            return Err(CoreError::forbidden(
                "permission to create a repository in the import target namespace is required",
            ));
        }
        name.to_owned()
    };

    Ok(AuthorizedTarget {
        owner,
        name,
        repository,
        org_id,
    })
}

pub(super) struct ImportTarget {
    pub repo_id: i64,
    pub owner: String,
    pub name: String,
    pub is_private: bool,
    requires_private: bool,
    /// Source metadata fields applied when this import created the target.
    pub metadata_fields_applied: usize,
}

impl ImportTarget {
    pub async fn prepare(
        db: &DatabaseConnection,
        task: &ImportTask,
        repo_root: &Path,
        source_is_public: bool,
        metadata: Option<&RepoMetadata>,
    ) -> CoreResult<Self> {
        let target = authorize(
            db,
            task.user_id,
            &task.target_owner,
            &task.target_name,
            task.repo_id,
        )
        .await?;
        let mut metadata_fields_applied = 0;
        let repo = match target.repository {
            Some(repo) => repo,
            None => {
                let metadata = metadata.cloned().unwrap_or_default();
                metadata_fields_applied = metadata.field_count();
                let topics = metadata.topics_json();
                let repo = create_repo_with_opts(
                    db,
                    CreateRepoOptions {
                        owner_id: task.user_id,
                        name: target.name.clone(),
                        description: metadata
                            .description
                            .filter(|value| !value.trim().is_empty()),
                        topics,
                        site: metadata.site.filter(|value| !value.trim().is_empty()),
                        is_private: !source_is_public,
                        org_id: target.org_id,
                        default_branch: metadata
                            .default_branch
                            .filter(|value| !value.trim().is_empty()),
                        auto_init: false,
                        gitignores: None,
                        license: metadata.license.filter(|value| !value.trim().is_empty()),
                        template_repo_id: None,
                        readme: None,
                        issue_labels: None,
                        owner_display_name: String::new(),
                        git_author_name: None,
                        git_author_email: None,
                    },
                    repo_root,
                )
                .await?;
                repo
            }
        };
        // An explicitly private destination may use credentials to read data that
        // is not visible anonymously, even if the source repository is public.
        let requires_private = !source_is_public || repo.is_private;
        check_visibility(&repo, requires_private)?;
        if task.repo_id != Some(repo.id) {
            import_task_ops::set_repo_id(db, task.id, repo.id).await?;
        }

        Ok(Self {
            repo_id: repo.id,
            owner: target.owner,
            name: target.name,
            is_private: repo.is_private,
            requires_private,
            metadata_fields_applied,
        })
    }

    pub async fn check_write(
        &self,
        db: &DatabaseConnection,
        task: &ImportTask,
    ) -> CoreResult<Repository> {
        if !import_task_ops::find_by_id(db, task.id)
            .await?
            .is_some_and(|current| current.repo_id == Some(self.repo_id))
        {
            return Err(CoreError::conflict(
                "the import task or its target has changed",
            ));
        }
        let target = authorize(
            db,
            task.user_id,
            &self.owner,
            &self.name,
            Some(self.repo_id),
        )
        .await?;
        let repo = target
            .repository
            .ok_or_else(|| CoreError::not_found("import target repository not found"))?;
        if target.owner != self.owner || target.name != self.name {
            return Err(CoreError::conflict(
                "the import target repository has changed",
            ));
        }
        check_visibility(&repo, self.requires_private)?;
        Ok(repo)
    }

    pub fn disk_path(&self, repo_root: &Path) -> PathBuf {
        repo_root
            .join(&self.owner)
            .join(format!("{}.git", self.name))
    }
}

fn check_visibility(repo: &Repository, requires_private: bool) -> CoreResult<()> {
    if !repo.is_private && requires_private {
        return Err(CoreError::forbidden(
            "private or unverified source data requires a private import target",
        ));
    }
    Ok(())
}
