//! Import pipeline service — orchestrates full repository migration.
//!
//! Supports importing from GitHub and GitLab, including:
//! - Repository cloning (git clone --bare) + IronForge DB registration
//! - Labels and milestones
//! - Issues with comments
//! - Pull/Merge requests with reviews/comments
//! - Releases
//!
//! Generic Git and Gitea imports currently clone the repository only.
//!
//! The import runs asynchronously and updates progress in the
//! import_tasks database table.

use anyhow::Result;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ConnectionTrait, DatabaseConnection, TransactionTrait,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::blob_storage::BlobStorage;

use rg_db::entities::import_task::{self, Model as ImportTask};
use rg_db::entities::{label, milestone, repository};
use rg_db::ops::{
    import_task_ops, issue_comment_ops, issue_ops, label_ops, milestone_ops, pr_review_ops,
    pull_request_ops,
};

use crate::error::{CoreError, CoreResult};
use crate::import::cnb_client::{
    parse_cnb_url, CnbClient, CnbComment, CnbIssue, CnbLabel, CnbPull, CnbPullRef, CnbRepo,
    CnbReview, CnbUser,
};
use crate::import::github_client::{
    GitHubClient, GitHubComment, GitHubIssue, GitHubLabel, GitHubMilestone, GitHubPR, GitHubRef,
    GitHubRelease, GitHubRepo, GitHubReview, GitHubUser,
};
use crate::import::gitlab_client::{
    GitLabClient, GitLabHook, GitLabIssue, GitLabLabel, GitLabMR, GitLabMilestone, GitLabNote,
    GitLabProject, GitLabRelease,
};
use crate::import::target::{self, ImportTarget};

/// Statistics collected during import.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ImportStats {
    pub repo_cloned: bool,
    /// Count of source repository fields (description, topics, site, license,
    /// default branch) applied when the import created the target repository.
    pub repo_metadata_fields_applied: usize,
    pub labels_imported: usize,
    pub milestones_imported: usize,
    pub issues_imported: usize,
    pub issue_comments_imported: usize,
    pub prs_imported: usize,
    pub pr_reviews_imported: usize,
    pub prs_skipped_unmapped_source: usize,
    pub releases_imported: usize,
    /// Release assets downloaded from the source and stored in IronForge.
    pub release_assets_imported: usize,
    /// Source release assets deliberately not migrated (for example GitLab's
    /// generated source archives, which are not stored assets).
    pub release_assets_skipped: usize,
    /// Webhooks recreated on the target (always without a signing secret).
    pub webhooks_imported: usize,
    /// Recreated webhooks whose source secret could not be read and must be
    /// re-entered manually: source APIs never return hook secrets, so this
    /// equals `webhooks_imported`.
    pub webhooks_secret_reentry_required: usize,
    pub wiki_pages_imported: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<ImportFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportObject {
    Repository,
    Label,
    Issue,
    PullRequest,
    Release,
    ReleaseAsset,
    Webhook,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFailureReason {
    FetchList,
    FetchBody,
    FetchComments,
    FetchReviews,
    CheckTarget,
    Write,
    InvalidNumber,
    MissingFromSource,
    Deferred,
    Download,
    Unsupported,
}

/// A user-facing diagnostic. Do not add upstream response text or SQL errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportFailure {
    pub object: ImportObject,
    pub source_number: Option<i64>,
    pub reason: ImportFailureReason,
}

impl ImportStats {
    fn record_failure(
        &mut self,
        object: ImportObject,
        source_number: Option<i64>,
        reason: ImportFailureReason,
    ) {
        tracing::warn!(
            ?object,
            ?source_number,
            ?reason,
            "repository import item incomplete"
        );
        self.failures.push(ImportFailure {
            object,
            source_number,
            reason,
        });
    }
}

/// Credentials for the source repository, resolved once per import run.
///
/// Deliberately no `Debug`: the token is plaintext and an accidental
/// `tracing::debug!(?auth)` must not be able to print it.
pub(crate) struct SourceAuth {
    pub username: String,
    pub token: String,
}

impl std::fmt::Debug for SourceAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceAuth")
            .field("username", &self.username)
            .field("token", &"***")
            .finish()
    }
}

/// Read the task's stored token, tolerating rows written before the column was
/// actually encrypted.
///
/// Same shape as `mirror::service::decode_mirror_password`; the duplication is
/// deliberate until that one lands, at which point both should call a single
/// helper in `auth::encryption`.
fn decode_task_token(stored: &str, enc_key: &[u8; 32]) -> CoreResult<String> {
    match crate::auth::encryption::decrypt(stored, enc_key) {
        Ok(plain) => Ok(plain),
        Err(e) => {
            if looks_like_ciphertext(stored) {
                return Err(CoreError::internal(format!(
                    "stored import token cannot be decrypted (instance secret changed?): {e}"
                )));
            }
            // A pre-encryption row: the column held whatever the caller sent.
            Ok(stored.to_string())
        }
    }
}

/// Is this value shaped like `encrypt` output (base64url of nonce + ciphertext)?
fn looks_like_ciphertext(value: &str) -> bool {
    use base64::Engine as _;
    match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(value) {
        Ok(bytes) => bytes.len() >= 28,
        Err(_) => false,
    }
}

/// Which credentials the clone (and the platform API) should use.
///
/// Order: the task's own token first — a user who pasted one into the import
/// dialog meant *that* token. Failing that, the importing user's host
/// dictionary, which is the "configure `github.com` once" path.
async fn resolve_source_auth(
    db: &DatabaseConnection,
    task: &ImportTask,
    enc_key: &[u8; 32],
) -> CoreResult<Option<SourceAuth>> {
    if let Some(stored) = task.auth_token_encrypted.as_deref() {
        let token = decode_task_token(stored, enc_key)?;
        if !token.is_empty() {
            return Ok(Some(SourceAuth {
                username: rg_db::entities::remote_credential::DEFAULT_BASIC_USERNAME.to_string(),
                token,
            }));
        }
    }

    let scope = crate::remote_credential::service::Scope::User(task.user_id);
    match crate::remote_credential::service::resolve(db, scope, &task.source_url, enc_key).await {
        Ok(Some(credential)) => Ok(Some(SourceAuth {
            username: credential.username,
            token: credential.token,
        })),
        Ok(None) => Ok(None),
        // An unparsable URL means no credential can exist for it — not that the
        // import failed. The platform importer reports the bad URL where the
        // error is actionable; failing here would replace a precise message
        // ("invalid GitHub URL") with a generic one about hosts.
        Err(CoreError::InvalidInput(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Run a full import pipeline and update the import task as it progresses.
pub async fn run_import(
    db: &DatabaseConnection,
    task: &ImportTask,
    repo_root: &Path,
    storage: &Arc<dyn BlobStorage>,
    enc_key: &[u8; 32],
) -> Result<ImportStats> {
    run_import_attempt(db, task, repo_root, storage, enc_key, None).await
}

async fn run_import_attempt(
    db: &DatabaseConnection,
    task: &ImportTask,
    repo_root: &Path,
    storage: &Arc<dyn BlobStorage>,
    enc_key: &[u8; 32],
    previous: Option<ImportStats>,
) -> Result<ImportStats> {
    // Always use the persisted principal and repository binding, including when
    // a caller retries using a stale task snapshot.
    let task = import_task_ops::find_by_id(db, task.id)
        .await?
        .ok_or_else(|| CoreError::not_found("import task not found"))?;
    let task = &task;
    target::authorize(
        db,
        task.user_id,
        &task.target_owner,
        &task.target_name,
        task.repo_id,
    )
    .await?;
    let resuming = previous.is_some();
    let mut stats = previous.unwrap_or_default();
    let retry = resuming.then(|| std::mem::take(&mut stats.failures));
    let auth = resolve_source_auth(db, task, enc_key).await?;

    match task.platform.as_str() {
        "github" => {
            run_github_import(
                db,
                task,
                repo_root,
                storage,
                auth.as_ref(),
                &mut stats,
                None,
            )
            .await?
        }
        "gitlab" => {
            run_gitlab_import(db, task, repo_root, storage, auth.as_ref(), &mut stats).await?
        }
        // Gitea's API deliberately mirrors GitHub's paths
        // (`/repos/{owner}/{repo}/issues`, `/labels`, ...), so the GitHub client
        // does the work once it is pointed at `<host>/api/v1`. Falling back to a
        // plain git clone threw away issues, labels, milestones and releases
        // that the source was perfectly willing to hand over.
        "gitea" => {
            let api_base = gitea_api_base(&task.source_url)?;
            run_github_import(
                db,
                task,
                repo_root,
                storage,
                auth.as_ref(),
                &mut stats,
                Some(api_base),
            )
            .await?
        }
        "cnb" => {
            run_cnb_import(
                db,
                task,
                repo_root,
                auth.as_ref(),
                &mut stats,
                retry.as_deref(),
            )
            .await?
        }
        "git" => run_git_import(db, task, repo_root, auth.as_ref(), &mut stats).await?,
        other => {
            return Err(CoreError::invalid_input(format!("unsupported platform: {other}")).into())
        }
    }

    Ok(stats)
}

// ═══════════════════════════════════════════════════════════════════════
// Generic Git / Gitea import
// ═══════════════════════════════════════════════════════════════════════

async fn run_git_import(
    db: &DatabaseConnection,
    task: &ImportTask,
    repo_root: &Path,
    auth: Option<&SourceAuth>,
    stats: &mut ImportStats,
) -> Result<()> {
    // A generic URL supplies no trustworthy repository visibility metadata.
    let target = ImportTarget::prepare(db, task, repo_root, false, None).await?;

    if task.import_repo {
        update_stage(db, task.id, "cloning", 0, "Cloning repository...").await?;
        clone_into_target(db, task, &target, repo_root, &task.source_url, auth).await?;
        stats.repo_cloned = true;
        update_stage(db, task.id, "importing", 90, "Repository cloned").await?;
    }

    Ok(())
}

async fn load_milestone_map(db: &DatabaseConnection, repo_id: i64) -> Result<HashMap<String, i64>> {
    let existing = milestone_ops::list_by_repo(db, repo_id, None).await?;
    let mut map = HashMap::with_capacity(existing.len());
    for ms in existing {
        map.insert(ms.title.clone(), ms.id);
    }
    Ok(map)
}

// ═══════════════════════════════════════════════════════════════════════
// GitHub import
// ═══════════════════════════════════════════════════════════════════════

async fn run_github_import(
    db: &DatabaseConnection,
    task: &ImportTask,
    repo_root: &Path,
    storage: &Arc<dyn BlobStorage>,
    auth: Option<&SourceAuth>,
    stats: &mut ImportStats,
    api_base: Option<String>,
) -> Result<()> {
    let token = auth.map(|auth| auth.token.as_str()).unwrap_or("");
    let client = GitHubClient::new(token.to_string(), api_base.clone());

    // Parse owner/repo from source URL (https://github.com/owner/repo)
    let (gh_owner, gh_repo) = parse_github_url(&task.source_url)?;

    // The built-in GitHub API proves visibility only for its own Git host.
    let may_query = api_base.is_some()
        || same_http_repo(
            &task.source_url,
            &format!("https://github.com/{gh_owner}/{gh_repo}.git"),
        );
    let source_repo = if may_query {
        client.get_repo(&gh_owner, &gh_repo).await.ok()
    } else {
        None
    };
    let source_is_public = source_repo.as_ref().is_some_and(|source| {
        !source.private
            && !source.internal
            && (source.visibility.as_deref() == Some("public")
                || (task.platform == "gitea" && source.visibility.is_none()))
            && same_http_repo(&task.source_url, &source.clone_url)
    });
    let metadata = source_repo.as_ref().map(github_repo_metadata);
    let target =
        ImportTarget::prepare(db, task, repo_root, source_is_public, metadata.as_ref()).await?;
    stats.repo_metadata_fields_applied += target.metadata_fields_applied;
    let repo_id = target.repo_id;
    let client = if target.is_private {
        client
    } else {
        // Public destinations must not receive credential-only results (for
        // example an authenticated GitHub release listing can include drafts).
        GitHubClient::new(String::new(), api_base)
    };

    // Step 1: Clone repository
    if task.import_repo {
        update_stage(db, task.id, "cloning", 0, "Cloning repository...").await?;
        clone_into_target(db, task, &target, repo_root, &task.source_url, auth).await?;
        stats.repo_cloned = true;
        update_stage(db, task.id, "importing", 10, "Repository cloned").await?;
    }

    // Build user mapping from all referenced users
    let user_map = build_github_user_map(&client, &gh_owner, &gh_repo, task).await?;

    // Build milestone cache (existing in target repo + newly imported ones when enabled)
    let mut milestone_map = load_milestone_map(db, repo_id).await?;

    // Step 2: Labels

    if task.import_labels {
        update_stage(db, task.id, "importing", 15, "Importing labels...").await?;
        let labels = client.list_labels(&gh_owner, &gh_repo).await?;
        target.check_write(db, task).await?;
        let (count, incomplete) = import_github_labels(db, repo_id, &labels).await?;
        if incomplete {
            anyhow::bail!("failed to import one or more labels");
        }
        stats.labels_imported += count;
        update_stage(
            db,
            task.id,
            "importing",
            20,
            &format!("Imported {} labels", stats.labels_imported),
        )
        .await?;
    }

    // Step 3: Milestones
    if task.import_milestones {
        update_stage(db, task.id, "importing", 25, "Importing milestones...").await?;
        let milestones = client.list_milestones(&gh_owner, &gh_repo).await?;
        target.check_write(db, task).await?;
        stats.milestones_imported +=
            import_github_milestones(db, repo_id, &milestones, &mut milestone_map).await?;
        update_stage(
            db,
            task.id,
            "importing",
            30,
            &format!("Imported {} milestones", stats.milestones_imported),
        )
        .await?;
    }

    // Step 4: Issues
    if task.import_issues {
        update_stage(db, task.id, "importing", 35, "Importing issues...").await?;
        let issues = client.list_issues(&gh_owner, &gh_repo).await?;
        let total = issues.len();

        for (i, issue) in issues.iter().enumerate() {
            // A retried import walks the same source list again: skip numbers
            // that already exist so a retry imports only the missing items.
            if issue_ops::find_by_repo_and_number(db, repo_id, issue.number)
                .await?
                .is_none()
            {
                let comments = client
                    .list_issue_comments(&gh_owner, &gh_repo, issue.number)
                    .await?;
                target.check_write(db, task).await?;
                import_github_issue(db, repo_id, issue, &comments, &user_map, &milestone_map)
                    .await?;
                stats.issues_imported += 1;
                stats.issue_comments_imported += comments.len();
            }

            let pct = 35 + (i as f64 / total.max(1) as f64 * 20.0) as i32;
            update_stage(
                db,
                task.id,
                "importing",
                pct,
                &format!("Importing issues ({}/{})", i + 1, total),
            )
            .await?;
        }
    }

    // Step 5: Pull Requests
    if task.import_pull_requests {
        update_stage(db, task.id, "importing", 60, "Importing pull requests...").await?;
        let prs = client.list_pull_requests(&gh_owner, &gh_repo).await?;
        let total = prs.len();

        for (i, pr) in prs.iter().enumerate() {
            if pull_request_ops::find_by_repo_and_number(db, repo_id, pr.number)
                .await?
                .is_none()
            {
                let mut reviews: Vec<_> = client
                    .list_issue_comments(&gh_owner, &gh_repo, pr.number)
                    .await?
                    .into_iter()
                    .map(github_comment_to_review)
                    .collect();
                reviews.extend(
                    client
                        .list_pr_reviews(&gh_owner, &gh_repo, pr.number)
                        .await?,
                );
                target.check_write(db, task).await?;
                import_github_pr(db, repo_id, pr, &reviews, &user_map, &milestone_map).await?;
                stats.prs_imported += 1;
                stats.pr_reviews_imported += reviews.len();
            }

            let pct = 60 + (i as f64 / total.max(1) as f64 * 15.0) as i32;
            update_stage(
                db,
                task.id,
                "importing",
                pct,
                &format!("Importing PRs ({}/{})", i + 1, total),
            )
            .await?;
        }
    }

    // Step 6: Releases (and their assets when enabled)
    if task.import_releases {
        update_stage(db, task.id, "importing", 80, "Importing releases...").await?;
        let releases = client.list_releases(&gh_owner, &gh_repo).await?;
        target.check_write(db, task).await?;
        import_github_releases(
            db,
            &target,
            repo_root,
            storage,
            &client,
            &gh_owner,
            &gh_repo,
            &releases,
            task.import_release_assets,
            stats,
        )
        .await?;
        update_stage(
            db,
            task.id,
            "importing",
            90,
            &format!(
                "Imported {} releases and {} release assets",
                stats.releases_imported, stats.release_assets_imported
            ),
        )
        .await?;
    }

    // Step 7: Webhooks (URLs and events only; secrets are never copied)
    if task.import_webhooks {
        update_stage(db, task.id, "importing", 92, "Importing webhooks...").await?;
        match client.list_webhooks(&gh_owner, &gh_repo).await {
            Ok(hooks) => {
                target.check_write(db, task).await?;
                let hooks = hooks
                    .into_iter()
                    .map(|hook| SourceWebhook {
                        source_id: hook.id,
                        url: hook.config.url.unwrap_or_default(),
                        active: hook.active,
                        events: normalize_source_events(hook.events),
                    })
                    .collect();
                import_source_webhooks(db, task, &target, hooks, stats).await?;
                update_stage(
                    db,
                    task.id,
                    "importing",
                    95,
                    &format!("Imported {} webhooks", stats.webhooks_imported),
                )
                .await?;
            }
            Err(error) => {
                tracing::warn!(task_id = task.id, %error, "could not list source webhooks");
                stats.record_failure(ImportObject::Webhook, None, ImportFailureReason::FetchList);
            }
        }
    }

    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// GitLab import
// ═══════════════════════════════════════════════════════════════════════

async fn run_gitlab_import(
    db: &DatabaseConnection,
    task: &ImportTask,
    repo_root: &Path,
    storage: &Arc<dyn BlobStorage>,
    auth: Option<&SourceAuth>,
    stats: &mut ImportStats,
) -> Result<()> {
    let token = auth.map(|auth| auth.token.as_str()).unwrap_or("");
    // Without a base URL the client talks to gitlab.com, so a self-hosted
    // instance is queried at the wrong host entirely — the migration then fails
    // with "project not found" for a project that plainly exists.
    let api_base = gitlab_api_base(&task.source_url)?;
    let client = GitLabClient::new(token.to_string(), Some(api_base.clone()));

    // Extract project path from source URL (https://gitlab.com/group/project)
    let project_path = parse_gitlab_url(&task.source_url)?;

    let project = client.get_project(&project_path).await;
    let project_id = project.as_ref().ok().map(|project| project.id);
    let source_is_public = project.as_ref().is_ok_and(|project| {
        // Individual features can be member-only even in a public project.
        let feature_is_public = |enabled: bool, level: Option<&str>| {
            !enabled || matches!(level, Some("enabled" | "disabled"))
        };
        project.visibility == "public"
            && same_http_repo(&task.source_url, &project.http_url_to_repo)
            && feature_is_public(task.import_repo, project.repository_access_level.as_deref())
            && feature_is_public(
                task.import_issues || task.import_labels || task.import_milestones,
                project.issues_access_level.as_deref(),
            )
            && feature_is_public(
                task.import_pull_requests,
                project.merge_requests_access_level.as_deref(),
            )
            && feature_is_public(task.import_wiki, project.wiki_access_level.as_deref())
            && feature_is_public(
                task.import_releases,
                project.releases_access_level.as_deref(),
            )
    });
    let metadata = project.as_ref().ok().map(gitlab_project_metadata);
    let target =
        ImportTarget::prepare(db, task, repo_root, source_is_public, metadata.as_ref()).await?;
    stats.repo_metadata_fields_applied += target.metadata_fields_applied;
    let repo_id = target.repo_id;
    let client = if target.is_private {
        client
    } else {
        // Anonymous responses also exclude individually confidential items.
        GitLabClient::new(String::new(), Some(api_base))
    };

    // Step 1: Clone repository
    if task.import_repo {
        update_stage(db, task.id, "cloning", 0, "Cloning repository...").await?;
        let project = project?;
        // The token is *not* spliced into the URL any more: gix persists the
        // clone URL as `remote.origin.url`, so `oauth2:<token>@host` would stay
        // readable in the repository config forever. It goes in the header.
        //
        // The header's username matters: GitLab only accepts `oauth2` (or a real
        // account name) with an OAuth token, and rejects the `x-access-token`
        // default that the GitHub path uses with a bare 401 that says nothing
        // about the cause.
        let gitlab_auth = auth.map(|auth| SourceAuth {
            username: "oauth2".to_string(),
            token: auth.token.clone(),
        });
        clone_into_target(
            db,
            task,
            &target,
            repo_root,
            &project.http_url_to_repo,
            gitlab_auth.as_ref(),
        )
        .await?;
        stats.repo_cloned = true;
        update_stage(db, task.id, "importing", 10, "Repository cloned").await?;
    }

    // Build milestone cache (existing in target repo + newly imported ones when enabled)
    let mut milestone_map = load_milestone_map(db, repo_id).await?;

    // Step 2: Labels

    if task.import_labels {
        update_stage(db, task.id, "importing", 15, "Importing labels...").await?;
        let labels = client.list_labels(&project_path).await?;
        target.check_write(db, task).await?;
        stats.labels_imported += import_gitlab_labels(db, repo_id, &labels).await?;
        update_stage(
            db,
            task.id,
            "importing",
            20,
            &format!("Imported {} labels", stats.labels_imported),
        )
        .await?;
    }

    // Step 3: Milestones
    if task.import_milestones {
        update_stage(db, task.id, "importing", 25, "Importing milestones...").await?;
        let milestones = client.list_milestones(&project_path).await?;
        target.check_write(db, task).await?;
        stats.milestones_imported +=
            import_gitlab_milestones(db, repo_id, &milestones, &mut milestone_map).await?;
        update_stage(
            db,
            task.id,
            "importing",
            30,
            &format!("Imported {} milestones", stats.milestones_imported),
        )
        .await?;
    }

    // Build user map
    let user_map = build_gitlab_user_map(&client, &project_path, task).await?;

    // Step 4: Issues
    if task.import_issues {
        update_stage(db, task.id, "importing", 35, "Importing issues...").await?;
        let issues = client.list_issues(&project_path).await?;
        let total = issues.len();

        for (i, issue) in issues.iter().enumerate() {
            if issue_ops::find_by_repo_and_number(db, repo_id, issue.iid)
                .await?
                .is_none()
            {
                let notes = client.list_issue_notes(&project_path, issue.iid).await?;
                target.check_write(db, task).await?;
                import_gitlab_issue(
                    db,
                    repo_id,
                    &task.target_owner,
                    &task.target_name,
                    issue,
                    &notes,
                    &user_map,
                    &milestone_map,
                )
                .await?;
                stats.issues_imported += 1;
                stats.issue_comments_imported += notes.len();
            }

            let pct = 35 + (i as f64 / total.max(1) as f64 * 20.0) as i32;
            update_stage(
                db,
                task.id,
                "importing",
                pct,
                &format!("Importing issues ({}/{})", i + 1, total),
            )
            .await?;
        }
    }

    // Step 5: Merge Requests
    if task.import_pull_requests {
        update_stage(db, task.id, "importing", 60, "Importing merge requests...").await?;
        let mrs = client.list_merge_requests(&project_path).await?;
        let total = mrs.len();

        for (i, mr) in mrs.iter().enumerate() {
            if mr.target_project_id <= 0
                || mr.source_project_id != Some(mr.target_project_id)
                || project_id.is_some_and(|id| id != mr.target_project_id)
            {
                // A GitLab project ID is not an IronForge repository ID.
                // With no verified fork mapping, saving this as a same-repo
                // PR would pick up any local branch with the same name.
                tracing::warn!(
                    import_task_id = task.id,
                    iid = mr.iid,
                    source_project_id = ?mr.source_project_id,
                    target_project_id = mr.target_project_id,
                    "skipping GitLab merge request with an unmapped source or target project"
                );
                stats.prs_skipped_unmapped_source += 1;
                continue;
            }
            if pull_request_ops::find_by_repo_and_number(db, repo_id, mr.iid)
                .await?
                .is_none()
            {
                let notes = client.list_mr_notes(&project_path, mr.iid).await?;
                target.check_write(db, task).await?;
                import_gitlab_mr(db, repo_id, mr, &notes, &user_map, &milestone_map).await?;
                stats.prs_imported += 1;
                stats.pr_reviews_imported += notes.len();
            }

            let pct = 60 + (i as f64 / total.max(1) as f64 * 15.0) as i32;
            update_stage(
                db,
                task.id,
                "importing",
                pct,
                &format!("Importing MRs ({}/{})", i + 1, total),
            )
            .await?;
        }
    }

    // Step 6: Releases and their assets when enabled
    if task.import_releases {
        update_stage(db, task.id, "importing", 80, "Importing releases...").await?;
        let releases = client.list_releases(&project_path).await?;
        target.check_write(db, task).await?;
        import_gitlab_releases(
            db,
            &target,
            repo_root,
            storage,
            &client,
            &project_path,
            &releases,
            task.import_release_assets,
            stats,
        )
        .await?;
        update_stage(
            db,
            task.id,
            "importing",
            90,
            &format!(
                "Imported {} releases and {} release assets",
                stats.releases_imported, stats.release_assets_imported
            ),
        )
        .await?;
    }

    // Step 7: Webhooks (URLs and mapped events only; secrets are never copied)
    if task.import_webhooks {
        update_stage(db, task.id, "importing", 92, "Importing webhooks...").await?;
        match client.list_hooks(&project_path).await {
            Ok(hooks) => {
                target.check_write(db, task).await?;
                let hooks = hooks
                    .into_iter()
                    .map(|hook| SourceWebhook {
                        source_id: hook.id,
                        url: hook.url.clone(),
                        active: true,
                        events: gitlab_hook_events(&hook),
                    })
                    .collect();
                import_source_webhooks(db, task, &target, hooks, stats).await?;
                update_stage(
                    db,
                    task.id,
                    "importing",
                    95,
                    &format!("Imported {} webhooks", stats.webhooks_imported),
                )
                .await?;
            }
            Err(error) => {
                tracing::warn!(task_id = task.id, %error, "could not list source webhooks");
                stats.record_failure(ImportObject::Webhook, None, ImportFailureReason::FetchList);
            }
        }
    }

    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// Git helpers
// ═══════════════════════════════════════════════════════════════════════

/// `http.extraHeader=Authorization: Basic <base64(user:token)>`
fn http_auth_override(username: &str, token: &str) -> String {
    use base64::Engine as _;
    let raw = format!("{username}:{token}");
    format!(
        "http.extraHeader=Authorization: Basic {}",
        base64::engine::general_purpose::STANDARD.encode(raw)
    )
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Whether the clone should carry the full source-open options (installed git
/// config + explicit token) instead of the isolated public-clone options.
///
/// A private target always needs them. A public target still needs them when
/// the caller supplied source credentials, because a source instance may
/// require authentication to clone even a repository it reports as public.
fn clone_uses_source_options(auth: Option<&SourceAuth>, target_is_private: bool) -> bool {
    target_is_private || auth.is_some()
}

/// Open options for the clone, optionally carrying a credential.
///
/// Mirrors what `gix::prepare_clone_bare` builds internally (full trust, config
/// from the git installation so credential helpers keep working) and adds the
/// token as a configuration override — the gix equivalent of `git -c`. Nothing
/// is written to disk and the token never appears in the URL.
fn source_open_options(auth: Option<&SourceAuth>, source_url: &str) -> gix::open::Options {
    let mut opts = gix::open::Options::default_for_level(gix_sec::Trust::Full);
    opts.permissions.config.git_binary = true;
    if let Some(auth) = auth {
        // `git://` is anonymous and ssh:// carries its own key: an HTTP header
        // would be silently ignored on both, so only attach it where it applies.
        if is_http_url(source_url) {
            opts = opts.config_overrides([http_auth_override(&auth.username, &auth.token)]);
        }
    }
    opts
}

/// An initialized bare repository may contain only an unborn HEAD.
fn repository_has_refs(target_dir: &Path) -> bool {
    let Ok(repo) = gix::open_opts(target_dir, gix::open::Options::isolated()) else {
        return false;
    };
    let Ok(refs) = repo.references() else {
        return false;
    };
    refs.all().is_ok_and(|mut refs| refs.next().is_some())
}

async fn clone_into_target(
    db: &DatabaseConnection,
    task: &ImportTask,
    target: &ImportTarget,
    repo_root: &Path,
    source_url: &str,
    auth: Option<&SourceAuth>,
) -> Result<()> {
    target.check_write(db, task).await?;
    let target_dir = target.disk_path(repo_root);
    if repository_has_refs(&target_dir) {
        return Ok(());
    }

    let parent = target_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid path: no parent directory"))?;
    let staging = tempfile::Builder::new()
        .prefix(".import-")
        .tempdir_in(parent)?;
    let staged_repo = staging.path().join("clone.git");
    let source_url = source_url.to_owned();
    let options = if clone_uses_source_options(auth, target.is_private) {
        // Explicit source credentials must reach an auth-required source even
        // when the target repository is public (e.g. Gitea with sign-in
        // required for git access). No credentials are written to the URL.
        source_open_options(auth, &source_url)
    } else {
        // Public targets without an explicit source token exclude ambient Git
        // credentials and URL rewrites.
        gix::open::Options::isolated()
    };
    let (staging, staged_repo, default_branch) = tokio::task::spawn_blocking(move || {
        let default_branch = clone_repo(&source_url, &staged_repo, options)?;
        Ok::<_, anyhow::Error>((staging, staged_repo, default_branch))
    })
    .await??;

    // The fetch can take minutes. Recheck with the lifecycle lock held so a
    // delete, transfer or competing import cannot replace the destination.
    // Keep a concurrent first push from populating the shell after this check.
    let _refs = rg_git::ref_updates::RefUpdateGuard::acquire(&target_dir).await;
    let _lifecycle = crate::repo::service::lifecycle_lock().lock().await;
    let repository = target.check_write(db, task).await?;
    if repository_has_refs(&target_dir) {
        return Ok(());
    }

    // Prepare the branch update before touching the destination. The database
    // change becomes visible only after the staged clone is in place.
    let branch_update = if let Some(branch) =
        default_branch.filter(|branch| *branch != repository.default_branch)
    {
        let txn = db.begin().await?;
        let mut active: repository::ActiveModel = repository.into();
        active.default_branch = Set(branch);
        active.updated_at = Set(Utc::now());
        active.update(&txn).await?;
        Some(txn)
    } else {
        None
    };

    let backup = staging.path().join("original.git");
    let had_shell = target_dir.exists();
    if had_shell {
        std::fs::rename(&target_dir, &backup)?;
    }
    let mut installed = false;
    let result = async {
        std::fs::rename(&staged_repo, &target_dir)?;
        installed = true;
        if let Some(txn) = branch_update {
            txn.commit().await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        let restore = (|| -> std::io::Result<()> {
            if installed {
                std::fs::rename(&target_dir, &staged_repo)?;
            }
            if had_shell {
                std::fs::rename(&backup, &target_dir)?;
            }
            Ok(())
        })();
        if let Err(restore_error) = restore {
            // Preserve the original shell for recovery even if rollback fails.
            let backup_dir = staging.keep();
            tracing::error!(%restore_error, path = %backup_dir.display(), "import: unable to restore original repository directory");
        }
        return Err(error);
    }
    tracing::info!(path = %target_dir.display(), "Repository cloned");
    Ok(())
}

fn clone_repo(
    source_url: &str,
    target_dir: &Path,
    options: gix::open::Options,
) -> Result<Option<String>> {
    // `prepare_clone_bare` is the library form of `git clone --bare`: branches
    // land in `refs/heads/` and no default fetch refspec is written. The
    // `blocking-network-client` feature (implied by the curl transport) also
    // enables the credential helpers, so private sources keep working.
    let interrupt = std::sync::atomic::AtomicBool::new(false);
    let cloned = gix::clone::PrepareFetch::new(
        source_url,
        target_dir,
        gix::create::Kind::Bare,
        gix::create::Options::default(),
        options,
    )
    .and_then(|mut prepare| {
        prepare
            .fetch_only(gix::progress::Discard, &interrupt)
            .map(|_| ())
    });
    // The CLI's stderr named the destination path and echoed the source URL
    // (which may embed a token); the task's `error` field is shown to the
    // user, so keep the detail in the operator log only.
    if let Err(error) = cloned {
        tracing::warn!(error = %format!("{error:#}"), "import: bare clone failed");
        return Err(CoreError::invalid_input(
            "failed to clone the source repository; check that the URL is reachable and any credentials are valid",
        )
        .into());
    }

    // A fetch that reached nothing still leaves a valid *empty* bare repository,
    // so `fetch_only` returning Ok proves nothing. A private source without
    // credentials answers "Repository Not Found", which lands here as an empty
    // success — the task would report `repo_cloned: true` and the target would
    // have no commits. That is the one failure shape a migration must never
    // have, so the result is checked rather than assumed.
    if !repository_has_refs(target_dir) {
        return Err(CoreError::invalid_input(
            "the source repository answered but contained no commits; check the URL and that the credentials can read it",
        )
        .into());
    }

    // The source URL may itself contain credentials. A migrated bare
    // repository has no use for its fetch origin once the clone is complete.
    let config_path = target_dir.join("config");
    let config =
        gix::config::File::from_path_no_includes(config_path.clone(), gix::config::Source::Local)?;
    config.write_to_filter(&mut std::fs::File::create(config_path)?, |section| {
        !section.header().name().eq_ignore_ascii_case(b"remote")
    })?;
    let repo = gix::open_opts(target_dir, gix::open::Options::isolated())?;
    if repo.head_id().is_err() {
        return Ok(None);
    }
    let Some(head) = repo.head_name()? else {
        return Ok(None);
    };
    let Some(branch) = head.as_bstr().strip_prefix(b"refs/heads/") else {
        return Ok(None);
    };
    let branch = std::str::from_utf8(branch)
        .map_err(|_| CoreError::invalid_input("source default branch is not valid UTF-8"))?;
    Ok(Some(branch.to_owned()))
}

// ═══════════════════════════════════════════════════════════════════════
// URL parsing
// ═══════════════════════════════════════════════════════════════════════

fn parse_github_url(url: &str) -> Result<(String, String)> {
    let url = url.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = url.split('/').collect();
    if parts.len() < 2 {
        return Err(CoreError::invalid_input(format!("invalid GitHub URL: {url}")).into());
    }
    let repo = parts[parts.len() - 1].to_string();
    let owner = parts[parts.len() - 2].to_string();
    Ok((owner, repo))
}

/// Accept public visibility evidence only for the actual HTTP repository.
fn same_http_repo(requested: &str, reported: &str) -> bool {
    fn repo_path(url: &reqwest::Url) -> &str {
        let path = url.path().trim_end_matches('/');
        path.strip_suffix(".git").unwrap_or(path)
    }
    let (Ok(requested), Ok(reported)) = (
        reqwest::Url::parse(requested),
        reqwest::Url::parse(reported),
    ) else {
        return false;
    };
    [&requested, &reported].into_iter().all(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }) && requested.origin() == reported.origin()
        && repo_path(&requested) == repo_path(&reported)
}

/// Gitea serves its API on a path of the same host as the web UI.
///
/// Derived from the repository URL rather than asked for separately: the URL is
/// what the user pastes, and asking for the API base as well would be a second
/// chance to get it wrong.
fn gitea_api_base(source_url: &str) -> Result<String> {
    let url = source_url.trim_end_matches('/');
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| CoreError::invalid_input(format!("invalid Gitea URL: {url}")))?;
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err(CoreError::invalid_input(format!("invalid Gitea URL: {url}")).into());
    }
    Ok(format!("{scheme}://{host}/api/v1"))
}

/// GitLab serves its API under `/api/v4` on the same host as the web UI.
///
/// Same reasoning as [`gitea_api_base`]: derive it from the URL the user pasted
/// rather than asking for it again.
fn gitlab_api_base(source_url: &str) -> Result<String> {
    let url = source_url.trim_end_matches('/');
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| CoreError::invalid_input(format!("invalid GitLab URL: {url}")))?;
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err(CoreError::invalid_input(format!("invalid GitLab URL: {url}")).into());
    }
    Ok(format!("{scheme}://{host}/api/v4"))
}

fn parse_gitlab_url(url: &str) -> Result<String> {
    let url = url.trim_end_matches('/').trim_end_matches(".git");
    if let Some(pos) = url.find("://") {
        let after_protocol = &url[pos + 3..];
        if let Some(slash_pos) = after_protocol.find('/') {
            let path = &after_protocol[slash_pos + 1..];
            return Ok(path.to_string());
        }
    }
    Err(CoreError::invalid_input(format!("invalid GitLab URL: {url}")).into())
}

// ═══════════════════════════════════════════════════════════════════════
// User mapping
// ═══════════════════════════════════════════════════════════════════════

async fn build_github_user_map(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    task: &ImportTask,
) -> Result<HashMap<String, i64>> {
    let mut logins: std::collections::HashSet<String> = std::collections::HashSet::new();

    if task.import_issues {
        if let Ok(issues) = client.list_issues(owner, repo).await {
            for issue in &issues {
                if let Some(ref user) = issue.user {
                    logins.insert(user.login.clone());
                }
                for a in &issue.assignees {
                    logins.insert(a.login.clone());
                }
            }
        }
    }

    if task.import_pull_requests {
        if let Ok(prs) = client.list_pull_requests(owner, repo).await {
            for pr in &prs {
                if let Some(ref user) = pr.user {
                    logins.insert(user.login.clone());
                }
            }
        }
    }

    Ok(map_users(task, &logins))
}

async fn build_gitlab_user_map(
    client: &GitLabClient,
    project_id: &str,
    task: &ImportTask,
) -> Result<HashMap<String, i64>> {
    let mut usernames: std::collections::HashSet<String> = std::collections::HashSet::new();

    if let Ok(issues) = client.list_issues(project_id).await {
        for issue in &issues {
            if let Some(ref author) = issue.author {
                usernames.insert(author.username.clone());
            }
        }
    }

    if let Ok(mrs) = client.list_merge_requests(project_id).await {
        for mr in &mrs {
            if let Some(ref author) = mr.author {
                usernames.insert(author.username.clone());
            }
        }
    }

    Ok(map_users(task, &usernames))
}

/// Map external user logins/usernames to local IronForge user IDs.
/// Falls back to the importing user if no match is found.
fn map_users(task: &ImportTask, external_users: &HashSet<String>) -> HashMap<String, i64> {
    external_users
        .iter()
        .map(|user| (user.clone(), task.user_id))
        .collect()
}

// ═══════════════════════════════════════════════════════════════════════
// Date/time helpers
// ═══════════════════════════════════════════════════════════════════════

fn parse_opt_datetime(s: &Option<String>) -> Option<chrono::DateTime<Utc>> {
    s.as_ref().and_then(|v| {
        chrono::DateTime::parse_from_rfc3339(v)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    })
}

fn parse_datetime_or_now(s: &str) -> chrono::DateTime<Utc> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

// ═══════════════════════════════════════════════════════════════════════
// Import helpers — GitHub
// ═══════════════════════════════════════════════════════════════════════

/// Create labels from bare names, for sources that have no label objects.
async fn import_label_names(
    db: &DatabaseConnection,
    repo_id: i64,
    names: &[String],
) -> Result<(usize, bool)> {
    let existing = label_ops::list_by_repo(db, repo_id).await?;
    let now = Utc::now();
    let mut count = 0;
    let mut incomplete = false;
    for name in names {
        if existing.iter().any(|label| &label.name == name) {
            continue;
        }
        let model = rg_db::entities::label::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id),
            name: Set(name.clone()),
            color: Set("ededed".to_string()),
            description: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        };
        match label_ops::create(db, model).await {
            Ok(_) => count += 1,
            Err(error) => {
                tracing::warn!(%error, name = %name, "failed to create label");
                incomplete = true;
            }
        }
    }
    Ok((count, incomplete))
}

async fn import_github_labels(
    db: &DatabaseConnection,
    repo_id: i64,
    labels: &[GitHubLabel],
) -> Result<(usize, bool)> {
    let existing = label_ops::list_by_repo(db, repo_id).await?;
    let now = Utc::now();
    let mut count = 0;
    let mut incomplete = false;

    for gl in labels {
        // Skip if label with same name already exists
        if existing.iter().any(|l| l.name == gl.name) {
            continue;
        }
        // GitHub colors are "ff0000" without # prefix
        let color = if gl.color.starts_with('#') {
            gl.color.clone()
        } else {
            format!("#{}", gl.color)
        };

        let model = label::ActiveModel {
            id: sea_orm::NotSet, // sea_orm NotSet via Default
            repo_id: Set(repo_id),
            name: Set(gl.name.clone()),
            color: Set(color),
            description: Set(gl.description.clone()),
            created_at: Set(now),
            updated_at: Set(now),
        };

        if let Err(e) = label_ops::create(db, model).await {
            tracing::warn!("Failed to create label '{}': {e}", gl.name);
            incomplete = true;
        } else {
            count += 1;
        }
    }

    Ok((count, incomplete))
}

async fn import_github_milestones(
    db: &DatabaseConnection,
    repo_id: i64,
    milestones: &[GitHubMilestone],
    milestone_map: &mut HashMap<String, i64>,
) -> Result<usize> {
    let existing = milestone_ops::list_by_repo(db, repo_id, None).await?;
    let now = Utc::now();
    let mut count = 0;

    for gm in milestones {
        // Skip if milestone with same title already exists
        if existing.iter().any(|m| m.title == gm.title) {
            continue;
        }

        let state = match gm.state.as_str() {
            "open" => "open",
            "closed" => "closed",
            _ => "open",
        };

        let due_date = parse_opt_datetime(&gm.due_on);

        let model = milestone::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id),
            title: Set(gm.title.clone()),
            description: Set(gm.description.clone()),
            state: Set(state.to_string()),
            due_date: Set(due_date),
            created_at: Set(now),
            updated_at: Set(now),
        };

        match milestone_ops::create(db, model).await {
            Ok(ms) => {
                milestone_map.insert(gm.title.clone(), ms.id);
                count += 1;
            }
            Err(e) => {
                tracing::warn!("Failed to create milestone '{}': {e}", gm.title);
            }
        }
    }

    Ok(count)
}

async fn import_github_issue(
    db: &DatabaseConnection,
    repo_id: i64,
    issue: &GitHubIssue,
    comments: &[GitHubComment],
    user_map: &HashMap<String, i64>,
    milestone_map: &HashMap<String, i64>,
) -> Result<()> {
    // Resolve author
    let author_id = issue
        .user
        .as_ref()
        .and_then(|u| user_map.get(&u.login))
        .copied()
        .unwrap_or(1); // fallback to admin

    // Collect label names
    let label_names: Vec<String> = issue.labels.iter().map(|l| l.name.clone()).collect();
    let labels_json = if label_names.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&label_names).unwrap_or_else(|_| "[]".into()))
    };

    // Resolve milestone
    let milestone_id = issue
        .milestone
        .as_ref()
        .and_then(|m| milestone_map.get(&m.title))
        .copied();

    // Preserve the source number. Renumbering breaks every cross-reference in
    // bodies and commit messages ("fixes #3"), and a migration whose numbers do
    // not match the source looks correct while being wrong — the worst shape a
    // migration bug can take. The target repository is new, so the number
    // cannot already be taken.
    let number = issue.number;
    let created_at = parse_datetime_or_now(&issue.created_at);
    let closed_at = parse_opt_datetime(&issue.closed_at);
    let state = if issue.state == "closed" {
        "closed"
    } else {
        "open"
    };

    let model = rg_db::entities::issue::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(issue.title.clone()),
        body: Set(issue.body.clone()),
        state: Set(state.to_string()),
        author_id: Set(author_id),
        assignee_id: Set(None),
        milestone_id: Set(milestone_id),
        labels: Set(labels_json),
        created_at: Set(created_at),
        updated_at: Set(parse_datetime_or_now(&issue.updated_at)),
        closed_at: Set(closed_at),
        deleted_at: Set(None),
        is_pinned: Set(false),
        is_locked: Set(false),
        lock_reason: Set(None),
        original_repo_id: Set(None),
        original_number: Set(None),
        issue_type: Set(None),
    };

    // A failed child write must leave no parent row that would prevent an
    // idempotent retry of this source number.
    let txn = crate::issue::relations::begin_graph_write(db, repo_id).await?;
    let saved = issue_ops::insert_claimed(&txn, model).await?;

    // Import comments
    for comment in comments {
        let comment_author = comment
            .user
            .as_ref()
            .and_then(|u| user_map.get(&u.login))
            .copied()
            .unwrap_or(author_id);

        let cm = rg_db::entities::issue_comment::ActiveModel {
            id: sea_orm::NotSet,
            issue_id: Set(saved.id),
            author_id: Set(comment_author),
            body: Set(comment.body.clone().unwrap_or_default()),
            created_at: Set(parse_datetime_or_now(&comment.created_at)),
            updated_at: Set(parse_datetime_or_now(&comment.updated_at)),
        };

        issue_comment_ops::create(&txn, cm).await?;
    }

    txn.commit().await?;
    Ok(())
}

/// Whether the importer mapped a review's author onto an agent account.
/// Failures are logged and answered with `false`: an unreadable user row must
/// not abort an import.
async fn reviewer_is_agent(db: &impl ConnectionTrait, user_id: i64) -> bool {
    match rg_db::ops::user_ops::find_by_id(db, user_id).await {
        Ok(Some(user)) => crate::agent::is_agent(&user),
        Ok(None) => false,
        Err(e) => {
            tracing::warn!(user_id, "could not read importing reviewer: {e}");
            false
        }
    }
}

fn github_comment_to_review(comment: GitHubComment) -> GitHubReview {
    GitHubReview {
        id: comment.id,
        user: comment.user,
        state: "COMMENTED".to_string(),
        body: comment.body,
        submitted_at: Some(comment.created_at),
    }
}

async fn import_github_pr(
    db: &DatabaseConnection,
    repo_id: i64,
    pr: &GitHubPR,
    reviews: &[GitHubReview],
    user_map: &HashMap<String, i64>,
    milestone_map: &HashMap<String, i64>,
) -> Result<()> {
    let (_guard, contended) =
        crate::repo::ref_safety::lock_repositories_with_contention(&[repo_id]).await;
    let author_id = pr
        .user
        .as_ref()
        .and_then(|u| user_map.get(&u.login))
        .copied()
        .unwrap_or(1);

    let label_names: Vec<String> = pr.labels.iter().map(|l| l.name.clone()).collect();
    let labels_json = if label_names.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&label_names).unwrap_or_else(|_| "[]".into()))
    };

    let milestone_id = pr
        .milestone
        .as_ref()
        .and_then(|m| milestone_map.get(&m.title))
        .copied();

    // Same reasoning as issues: a pull request's number is referenced from
    // commit messages and issue bodies.
    let number = pr.number;
    let state = if pr.merged.unwrap_or(false) {
        "merged"
    } else if pr.state == "closed" {
        "closed"
    } else {
        "open"
    };
    if contended && state == "open" {
        anyhow::bail!("repository refs changed concurrently; retry the pull request import");
    }

    let model = rg_db::entities::pull_request::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(pr.title.clone()),
        body: Set(pr.body.clone()),
        state: Set(state.to_string()),
        is_draft: Set(pr.draft),
        auto_merge_enabled: Set(false),
        auto_merge_strategy: Set(None),
        auto_merge_enabled_by_id: Set(None),
        auto_merge_enabled_at: Set(None),
        auto_merge_expected_head_sha: Set(None),
        author_id: Set(author_id),
        reviewer_id: Set(None),
        head_branch: Set(pr.head.ref_name.clone()),
        base_branch: Set(pr.base.ref_name.clone()),
        head_sha: Set(Some(pr.head.sha.clone())),
        merge_strategy: Set(None),
        merge_commit_sha: Set(None),
        head_repo_id: Set(None),
        milestone_id: Set(milestone_id),
        labels: Set(labels_json),
        created_at: Set(parse_datetime_or_now(&pr.created_at)),
        updated_at: Set(parse_datetime_or_now(&pr.updated_at)),
        closed_at: Set(parse_opt_datetime(&pr.closed_at)),
        merged_at: Set(parse_opt_datetime(&pr.merged_at)),
    };

    let txn = db.begin().await?;
    let saved = pull_request_ops::create(&txn, model).await?;

    // General discussion and formal reviews both belong to this PR's timeline.
    for review in reviews {
        let reviewer_id = review
            .user
            .as_ref()
            .and_then(|u| user_map.get(&u.login))
            .copied()
            .unwrap_or(author_id);

        let action = match review.state.as_str() {
            "APPROVED" => "approve",
            "CHANGES_REQUESTED" => "request_changes",
            "COMMENTED" => "comment",
            "DISMISSED" => "dismiss",
            _ => "comment",
        };
        if action == "approve" && reviewer_is_agent(&txn, reviewer_id).await {
            // The approval count only counts people, so this row would sit in
            // the timeline and change nothing. Say so instead of letting it
            // look like it counted.
            tracing::warn!(
                pr = pr.number,
                reviewer_id,
                "imported approval from an agent; it will not count towards the required approvals"
            );
        }

        let rv = rg_db::entities::pr_review::ActiveModel {
            id: sea_orm::NotSet,
            pr_id: Set(saved.id),
            repo_id: Set(repo_id),
            reviewer_id: Set(reviewer_id),
            action: Set(action.to_string()),
            body: Set(review.body.clone()),
            commit_id: Set(None),
            created_at: Set(parse_datetime_or_now(
                review.submitted_at.as_deref().unwrap_or(""),
            )),
        };

        pr_review_ops::create(&txn, rv).await?;
    }

    txn.commit().await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn import_github_releases(
    db: &DatabaseConnection,
    target: &ImportTarget,
    repo_root: &Path,
    storage: &Arc<dyn BlobStorage>,
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    releases: &[GitHubRelease],
    import_assets: bool,
    stats: &mut ImportStats,
) -> Result<()> {
    for release in releases {
        let title = release
            .name
            .clone()
            .unwrap_or_else(|| release.tag_name.clone());
        let is_draft = release.draft;
        let is_prerelease = release.prerelease;

        // Retried imports reuse a release created by the previous attempt.
        let release_id = match rg_db::ops::release_ops::find_by_repo_and_tag(
            db,
            target.repo_id,
            &release.tag_name,
        )
        .await?
        {
            Some(existing) => existing.id,
            None => {
                match crate::release::service::create_release(
                    db,
                    target.repo_id,
                    1, // GitHub releases API doesn't expose author in the list endpoint
                    &release.tag_name,
                    &title,
                    release.body.as_deref(),
                    &release.tag_name, // target_commitish defaults to tag
                    is_draft,
                    is_prerelease,
                    repo_root,
                )
                .await
                {
                    Ok(created) => {
                        stats.releases_imported += 1;
                        created.id
                    }
                    Err(e) => {
                        tracing::warn!("Failed to import release '{}': {e}", release.tag_name);
                        stats.record_failure(
                            ImportObject::Release,
                            Some(release.id),
                            ImportFailureReason::Write,
                        );
                        continue;
                    }
                }
            }
        };

        if !import_assets {
            continue;
        }
        for asset in &release.assets {
            match client.download_release_asset(owner, repo, asset).await {
                Ok(data) => {
                    let content_type = if asset.content_type.trim().is_empty() {
                        "application/octet-stream"
                    } else {
                        asset.content_type.trim()
                    };
                    store_imported_release_asset(
                        db,
                        target,
                        repo_root,
                        storage,
                        release_id,
                        asset.id,
                        &asset.name,
                        content_type,
                        &data,
                        stats,
                    )
                    .await;
                }
                Err(error) => {
                    tracing::warn!(
                        release = %release.tag_name,
                        asset = %asset.name,
                        %error,
                        "Failed to download release asset"
                    );
                    stats.record_failure(
                        ImportObject::ReleaseAsset,
                        Some(asset.id),
                        ImportFailureReason::Download,
                    );
                }
            }
        }
    }

    Ok(())
}

/// Store one downloaded release asset, skipping a filename that a previous
/// (possibly retried) attempt already uploaded to this release.
#[allow(clippy::too_many_arguments)]
async fn store_imported_release_asset(
    db: &DatabaseConnection,
    target: &ImportTarget,
    repo_root: &Path,
    storage: &Arc<dyn BlobStorage>,
    release_id: i64,
    source_id: i64,
    filename: &str,
    content_type: &str,
    data: &[u8],
    stats: &mut ImportStats,
) {
    let filename = safe_asset_filename(filename, source_id);
    let existing = rg_db::ops::release_ops::list_assets(db, release_id)
        .await
        .unwrap_or_default();
    if existing.iter().any(|asset| asset.filename == filename) {
        return;
    }
    match crate::release::service::upload_asset(
        db,
        target.repo_id,
        release_id,
        storage.as_ref(),
        repo_root,
        &target.owner,
        &target.name,
        &filename,
        data.len() as i64,
        content_type,
        1,
        data,
        None,
    )
    .await
    {
        Ok(_) => stats.release_assets_imported += 1,
        Err(error) => {
            tracing::warn!(asset = %filename, %error, "Failed to store imported release asset");
            stats.record_failure(
                ImportObject::ReleaseAsset,
                Some(source_id),
                ImportFailureReason::Write,
            );
        }
    }
}

/// Keep the source filename readable while making it a single valid blob key
/// segment (no directory separators or control characters).
fn safe_asset_filename(filename: &str, fallback_id: i64) -> String {
    let cleaned: String = filename
        .trim()
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        format!("asset-{fallback_id}")
    } else {
        cleaned
    }
}

fn clean_topics(topics: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for topic in topics {
        let topic = topic.trim();
        if !topic.is_empty() && !out.iter().any(|existing| existing == topic) {
            out.push(topic.to_string());
        }
    }
    out
}

fn github_repo_metadata(source: &GitHubRepo) -> target::RepoMetadata {
    target::RepoMetadata {
        description: source.description.clone(),
        topics: clean_topics(source.topics.iter().cloned()),
        site: source.homepage.clone(),
        license: source.license.as_ref().and_then(|license| {
            [
                license.spdx_id.as_deref(),
                license.key.as_deref(),
                license.name.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|value| !value.is_empty() && !value.eq_ignore_ascii_case("NOASSERTION"))
            .map(str::to_string)
        }),
        default_branch: Some(source.default_branch.clone())
            .filter(|branch| !branch.trim().is_empty()),
    }
}

fn gitlab_project_metadata(project: &GitLabProject) -> target::RepoMetadata {
    target::RepoMetadata {
        description: project.description.clone(),
        topics: clean_topics(project.topics.iter().cloned()),
        // GitLab project responses have no separate homepage field (`web_url`
        // is the repository page itself).
        site: None,
        license: project.license.as_ref().and_then(|license| {
            [license.key.as_deref(), license.name.as_deref()]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|value| !value.is_empty())
                .map(str::to_string)
        }),
        default_branch: Some(project.default_branch.clone())
            .filter(|branch| !branch.trim().is_empty()),
    }
}

/// Normalized source webhook handed to the shared importer.
struct SourceWebhook {
    source_id: i64,
    url: String,
    active: bool,
    events: Vec<String>,
}

fn normalize_source_events(events: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for event in events {
        let event = event.trim().to_ascii_lowercase();
        if !event.is_empty() && !out.contains(&event) {
            out.push(event);
        }
    }
    out
}

fn gitlab_hook_events(hook: &GitLabHook) -> Vec<String> {
    let mut events = Vec::new();
    if hook.push_events {
        events.push("push".to_string());
    }
    if hook.issues_events {
        events.push("issues".to_string());
    }
    if hook.merge_requests_events {
        events.push("pull_request".to_string());
    }
    if hook.note_events {
        events.push("issue_comment".to_string());
    }
    if hook.tag_push_events {
        events.push("create".to_string());
    }
    if hook.releases_events {
        events.push("release".to_string());
    }
    events
}

/// Recreate source webhooks on the target. Source APIs never return signing
/// secrets, so every recreated hook is created without one and counted in
/// `webhooks_secret_reentry_required` for manual re-entry.
async fn import_source_webhooks(
    db: &DatabaseConnection,
    task: &ImportTask,
    target: &ImportTarget,
    hooks: Vec<SourceWebhook>,
    stats: &mut ImportStats,
) -> Result<()> {
    let existing = crate::webhook::service::list_webhooks(db, target.repo_id).await?;
    for hook in hooks {
        let url = hook.url.trim().to_string();
        let events = normalize_source_events(hook.events);
        if url.is_empty() || events.is_empty() {
            stats.record_failure(
                ImportObject::Webhook,
                Some(hook.source_id),
                ImportFailureReason::Unsupported,
            );
            continue;
        }
        if existing
            .iter()
            .any(|current| current.url == url && current.events == events.join(","))
        {
            continue;
        }
        let request = crate::webhook::service::CreateWebhookRequest {
            url,
            content_type: Some("json".to_string()),
            secret: None,
            active: Some(hook.active),
            events,
        };
        match crate::webhook::service::create_webhook(db, target.repo_id, &request).await {
            Ok(_) => {
                stats.webhooks_imported += 1;
                stats.webhooks_secret_reentry_required += 1;
            }
            Err(error) => {
                tracing::warn!(
                    task_id = task.id,
                    webhook_id = hook.source_id,
                    %error,
                    "could not recreate source webhook"
                );
                stats.record_failure(
                    ImportObject::Webhook,
                    Some(hook.source_id),
                    ImportFailureReason::Write,
                );
            }
        }
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// CNB import
// ═══════════════════════════════════════════════════════════════════════

/// Import from CNB (cnb.cool).
///
/// CNB's shapes are converted into the GitHub ones and handed to the shared
/// importers, so number preservation, label handling and comment import are the
/// same code that the Gitea and GitHub paths use — there is one place where a
/// migration can get those wrong, not three.
///
/// CNB pulls carry merge state outside `state` (`state: closed` plus
/// `is_merged`), call a draft "wip", and send full refs — all translated in
/// [`cnb_pull_to_github`]. Pull-request discussion comments and formal review
/// verdicts both land in `pr_reviews`: comments as `action: comment`, verdicts
/// from `GET /pulls/{number}/reviews` mapped from CNB's lowercase states.
async fn run_cnb_import(
    db: &DatabaseConnection,
    task: &ImportTask,
    repo_root: &Path,
    auth: Option<&SourceAuth>,
    stats: &mut ImportStats,
    retry: Option<&[ImportFailure]>,
) -> Result<()> {
    let token = auth.map(|auth| auth.token.as_str()).unwrap_or("");
    if token.is_empty() {
        return Err(CoreError::invalid_input(
            "CNB requires an access token; pass one as auth_token",
        )
        .into());
    }
    let client = CnbClient::new(token.to_string());
    run_cnb_import_with_client(db, task, repo_root, auth, &client, stats, retry).await
}

async fn run_cnb_import_with_client(
    db: &DatabaseConnection,
    task: &ImportTask,
    repo_root: &Path,
    auth: Option<&SourceAuth>,
    client: &CnbClient,
    stats: &mut ImportStats,
    retry: Option<&[ImportFailure]>,
) -> Result<()> {
    let source = parse_cnb_url(&task.source_url)?;
    let source_is_public = client.is_public(&source).await.unwrap_or(false);
    let target = ImportTarget::prepare(db, task, repo_root, source_is_public, None).await?;

    if task.import_repo && retry.is_none() {
        let clone_url = format!("https://cnb.cool/{}/{}.git", source.owner, source.name);
        update_stage(db, task.id, "cloning", 0, "Cloning repository...").await?;
        clone_into_target(db, task, &target, repo_root, &clone_url, auth).await?;
        stats.repo_cloned = true;
    }
    update_stage(db, task.id, "importing", 30, "Importing CNB metadata...").await?;

    let importer = CnbImporter {
        db,
        client,
        source,
        target,
        task,
    };
    let wants = |object| retry.is_none_or(|entries| entries.iter().any(|e| e.object == object));
    let issues_enabled = task.import_issues && wants(ImportObject::Issue);
    let labels_enabled = task.import_labels && wants(ImportObject::Label);
    let issues = if issues_enabled || labels_enabled {
        match client.list_issues(&importer.source).await {
            Ok(issues) => Some(issues),
            Err(_) => {
                if issues_enabled {
                    record_cnb_list_failure(stats, retry, ImportObject::Issue);
                }
                None
            }
        }
    } else {
        None
    };

    if labels_enabled {
        importer
            .labels(issues.as_deref().unwrap_or_default(), stats)
            .await;
    }
    if let Some(issues) = issues.filter(|_| issues_enabled) {
        let selected = cnb_objects(
            &issues,
            |issue| &issue.number,
            retry,
            ImportObject::Issue,
            stats,
        );
        let total = selected.len();
        for (index, entry) in selected.into_iter().enumerate() {
            let number = entry.number;
            if !entry.previously_failed
                && defer_cnb_object_if_full(stats, ImportObject::Issue, number)
            {
                break;
            }
            importer
                .report_progress(
                    30 + ((index + 1) * 50 / total) as i32,
                    "issues",
                    index + 1,
                    total,
                )
                .await;
            match importer.issue(entry.value, number).await {
                Ok(count) => {
                    stats.issues_imported += 1;
                    stats.issue_comments_imported += count;
                }
                Err(reason) => stats.record_failure(ImportObject::Issue, Some(number), reason),
            }
        }
    }
    if task.import_pull_requests && wants(ImportObject::PullRequest) {
        match client.list_pulls(&importer.source).await {
            Ok(pulls) => {
                let selected = cnb_objects(
                    &pulls,
                    |pull| &pull.number,
                    retry,
                    ImportObject::PullRequest,
                    stats,
                );
                let total = selected.len();
                for (index, entry) in selected.into_iter().enumerate() {
                    let number = entry.number;
                    if !entry.previously_failed
                        && defer_cnb_object_if_full(stats, ImportObject::PullRequest, number)
                    {
                        break;
                    }
                    importer
                        .report_progress(
                            82 + ((index + 1) * 15 / total) as i32,
                            "PRs",
                            index + 1,
                            total,
                        )
                        .await;
                    match importer.pull(entry.value, number).await {
                        Ok(count) => {
                            stats.prs_imported += 1;
                            stats.pr_reviews_imported += count;
                        }
                        Err(reason) => {
                            stats.record_failure(ImportObject::PullRequest, Some(number), reason)
                        }
                    }
                }
            }
            Err(_) => record_cnb_list_failure(stats, retry, ImportObject::PullRequest),
        }
    }

    Ok(())
}

// Import stats are stored in a MySQL TEXT column (64 KiB). With at most this
// many numbered failures for each of issues and PRs, the report remains
// bounded even when every request in a large source repository fails.
const MAX_CNB_FAILURES_PER_OBJECT: usize = 200;

fn defer_cnb_object_if_full(stats: &mut ImportStats, object: ImportObject, number: i64) -> bool {
    let count = stats
        .failures
        .iter()
        .filter(|failure| failure.object == object && failure.source_number.is_some())
        .count();
    if count < MAX_CNB_FAILURES_PER_OBJECT {
        return false;
    }
    stats.record_failure(object, Some(number), ImportFailureReason::Deferred);
    true
}

fn record_cnb_list_failure(
    stats: &mut ImportStats,
    retry: Option<&[ImportFailure]>,
    object: ImportObject,
) {
    if let Some(retry) = retry {
        for failure in retry.iter().filter(|failure| failure.object == object) {
            // Keep retry coverage and earlier diagnostics when a collection
            // cannot be read. In particular a Deferred entry is a cursor,
            // not an individual source ID.
            stats.failures.push(*failure);
        }
    } else {
        stats.record_failure(object, None, ImportFailureReason::FetchList);
    }
}

struct CnbObject<'a, T> {
    value: &'a T,
    number: i64,
    previously_failed: bool,
}

/// Retry known failures first, then continue any deferred range in source
/// number order. The range contains only objects we never attempted to write.
fn cnb_objects<'a, T>(
    items: &'a [T],
    number_of: impl Fn(&T) -> &str,
    retry: Option<&[ImportFailure]>,
    object: ImportObject,
    stats: &mut ImportStats,
) -> Vec<CnbObject<'a, T>> {
    let failures = retry
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.object == object);
    let all = retry.is_none()
        || failures.clone().any(|entry| {
            entry.source_number.is_none() && entry.reason == ImportFailureReason::FetchList
        });
    let start_at = if all {
        Some(1)
    } else {
        failures
            .clone()
            .find(|entry| entry.reason == ImportFailureReason::Deferred)
            .and_then(|entry| entry.source_number)
    };
    let mut requested: BTreeSet<i64> = failures
        .clone()
        .filter(|entry| entry.reason != ImportFailureReason::Deferred)
        .filter_map(|entry| entry.source_number)
        .collect();
    let previous_invalid = failures
        .clone()
        .any(|entry| entry.reason == ImportFailureReason::InvalidNumber);

    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    let mut invalid_number = false;
    for item in items {
        let Some(number) = number_of(item)
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|number| *number > 0)
        else {
            invalid_number = true;
            continue;
        };
        if !seen.insert(number) {
            continue;
        }
        let previously_failed = requested.remove(&number);
        if previously_failed || start_at.is_some_and(|start_at| number >= start_at) {
            selected.push(CnbObject {
                value: item,
                number,
                previously_failed,
            });
        }
    }
    for number in requested {
        stats.record_failure(object, Some(number), ImportFailureReason::MissingFromSource);
    }
    if previous_invalid || (start_at.is_some() && invalid_number) {
        stats.record_failure(object, None, ImportFailureReason::InvalidNumber);
    }
    selected.sort_unstable_by_key(|entry| (!entry.previously_failed, entry.number));
    selected
}

struct CnbImporter<'a> {
    db: &'a DatabaseConnection,
    client: &'a CnbClient,
    source: CnbRepo,
    target: ImportTarget,
    task: &'a ImportTask,
}

impl CnbImporter<'_> {
    async fn report_progress(&self, percent: i32, kind: &str, index: usize, total: usize) {
        // Progress is advisory. A failed progress write must not discard the
        // report for previously committed objects.
        if let Err(error) = update_stage(
            self.db,
            self.task.id,
            "importing",
            percent,
            &format!("Importing {kind} ({index}/{total})"),
        )
        .await
        {
            tracing::warn!(task_id = self.task.id, %error, "could not report import progress");
        }
    }

    async fn labels(&self, issues: &[CnbIssue], stats: &mut ImportStats) {
        let mut labels = match self.client.list_labels(&self.source).await {
            Ok(labels) => labels,
            Err(_) => {
                stats.record_failure(ImportObject::Label, None, ImportFailureReason::FetchList);
                return;
            }
        };
        // The repository catalog supplies descriptions and colours. Supplement
        // it with issue labels after the catalog succeeds, so failed fetches
        // cannot leave placeholder labels that a later retry would skip.
        for issue in issues {
            labels.extend(issue.label_objects());
        }

        let labels = dedupe_labels(labels);
        let (described, bare): (Vec<_>, Vec<_>) = labels
            .iter()
            .partition(|label| label.color.is_some() || label.description.is_some());
        let github_labels: Vec<_> = described
            .into_iter()
            .filter_map(cnb_label_to_github)
            .collect();
        let bare_names: Vec<_> = bare
            .into_iter()
            .filter_map(|label| label.name.clone())
            .collect();

        if self.target.check_write(self.db, self.task).await.is_err() {
            stats.record_failure(ImportObject::Label, None, ImportFailureReason::CheckTarget);
            return;
        }
        let mut failed = false;
        for result in [
            import_github_labels(self.db, self.target.repo_id, &github_labels).await,
            import_label_names(self.db, self.target.repo_id, &bare_names).await,
        ] {
            match result {
                Ok((count, had_failures)) => {
                    stats.labels_imported += count;
                    failed |= had_failures;
                }
                Err(_) => failed = true,
            }
        }
        if failed {
            stats.record_failure(ImportObject::Label, None, ImportFailureReason::Write);
        }
    }

    async fn issue(&self, issue: &CnbIssue, number: i64) -> Result<usize, ImportFailureReason> {
        let source_number = number.to_string();
        // CNB collection responses can omit the body or send an empty string.
        let detail;
        let issue = if issue.body.as_deref().is_none_or(str::is_empty) {
            detail = self
                .client
                .get_issue(&self.source, &source_number)
                .await
                .map_err(|_| ImportFailureReason::FetchBody)?;
            &detail
        } else {
            issue
        };
        let converted = cnb_issue_to_github(issue, number);
        let comments: Vec<_> = self
            .client
            .list_issue_comments(&self.source, &source_number)
            .await
            .map_err(|_| ImportFailureReason::FetchComments)?
            .iter()
            .map(cnb_comment_to_github)
            .collect();
        let authors = converted
            .user
            .iter()
            .chain(comments.iter().filter_map(|comment| comment.user.as_ref()));
        let user_map = self.user_map(authors);
        self.target
            .check_write(self.db, self.task)
            .await
            .map_err(|_| ImportFailureReason::CheckTarget)?;
        import_github_issue(
            self.db,
            self.target.repo_id,
            &converted,
            &comments,
            &user_map,
            &HashMap::new(),
        )
        .await
        .map_err(|_| ImportFailureReason::Write)?;
        Ok(comments.len())
    }

    async fn pull(&self, pull: &CnbPull, number: i64) -> Result<usize, ImportFailureReason> {
        let source_number = number.to_string();
        let mut converted = cnb_pull_to_github(pull, number);
        if pull.body.as_deref().is_none_or(str::is_empty) {
            converted.body = self
                .client
                .get_pull(&self.source, &source_number)
                .await
                .map_err(|_| ImportFailureReason::FetchBody)?
                .body;
        }
        let mut reviews: Vec<_> = self
            .client
            .list_pull_comments(&self.source, &source_number)
            .await
            .map_err(|_| ImportFailureReason::FetchComments)?
            .iter()
            .map(cnb_comment_to_review)
            .collect();
        let verdicts = self
            .client
            .list_pull_reviews(&self.source, &source_number)
            .await
            .map_err(|_| ImportFailureReason::FetchReviews)?;
        reviews.extend(verdicts.iter().map(cnb_review_to_github));
        let authors = converted
            .user
            .iter()
            .chain(reviews.iter().filter_map(|review| review.user.as_ref()));
        let user_map = self.user_map(authors);
        self.target
            .check_write(self.db, self.task)
            .await
            .map_err(|_| ImportFailureReason::CheckTarget)?;
        import_github_pr(
            self.db,
            self.target.repo_id,
            &converted,
            &reviews,
            &user_map,
            &HashMap::new(),
        )
        .await
        .map_err(|_| ImportFailureReason::Write)?;
        Ok(reviews.len())
    }

    fn user_map<'a>(&self, authors: impl Iterator<Item = &'a GitHubUser>) -> HashMap<String, i64> {
        map_users(
            self.task,
            &authors.map(|user| user.login.to_owned()).collect(),
        )
    }
}

fn cnb_user(user: Option<&CnbUser>) -> Option<GitHubUser> {
    user.map(|user| GitHubUser {
        id: 0,
        login: user.username.clone(),
        email: None,
        avatar_url: None,
        user_type: None,
    })
}

/// A comment on a pull request, as the `pr_reviews` row it becomes.
///
/// `COMMENTED` is the review state the shared importer maps to `action =
/// comment`; the comment's own timestamp is carried as `submitted_at`.
fn cnb_comment_to_review(comment: &CnbComment) -> GitHubReview {
    GitHubReview {
        id: comment
            .id
            .as_deref()
            .and_then(|id| id.parse().ok())
            .unwrap_or(0),
        user: cnb_user(comment.author.as_ref()),
        state: "COMMENTED".to_string(),
        body: comment.body.clone(),
        submitted_at: Some(comment.created_at.clone()),
    }
}

/// One row per label name; the repository-level definition comes first, so it
/// wins over the same label seen on an issue.
fn dedupe_labels(labels: Vec<CnbLabel>) -> Vec<CnbLabel> {
    let mut seen = std::collections::HashSet::new();
    labels
        .into_iter()
        .filter(|label| match label.name.as_deref() {
            Some(name) if !name.is_empty() => seen.insert(name.to_string()),
            _ => false,
        })
        .collect()
}

/// Map a CNB label onto the shared shape, keeping its colour and description.
fn cnb_label_to_github(label: &CnbLabel) -> Option<GitHubLabel> {
    let name = label.name.as_deref().filter(|name| !name.is_empty())?;
    Some(GitHubLabel {
        id: label
            .id
            .as_deref()
            .and_then(|id| id.parse().ok())
            .unwrap_or(0),
        name: name.to_string(),
        color: label
            .color
            .clone()
            .filter(|color| !color.is_empty())
            .unwrap_or_else(|| "ededed".to_string()),
        description: label.description.clone().filter(|text| !text.is_empty()),
    })
}

/// Map a CNB review verdict onto the shared review shape.
///
/// CNB sends `"approved"`; the shared importer keys off GitHub's uppercase
/// vocabulary. An unknown state becomes a comment rather than a verdict, so a
/// future CNB state cannot accidentally count as an approval.
fn cnb_review_to_github(review: &CnbReview) -> GitHubReview {
    let state = match review.state.to_ascii_lowercase().as_str() {
        "approved" => "APPROVED",
        "changes_requested" | "requested_changes" | "rejected" => "CHANGES_REQUESTED",
        "dismissed" => "DISMISSED",
        _ => "COMMENTED",
    };
    GitHubReview {
        id: review
            .id
            .as_deref()
            .and_then(|id| id.parse().ok())
            .unwrap_or(0),
        user: cnb_user(review.author.as_ref()),
        state: state.to_string(),
        body: review.body.clone(),
        submitted_at: Some(review.created_at.clone()),
    }
}

/// Map a CNB issue onto the shared issue shape.
///
/// CNB has no milestone, so `milestone` stays `None`; labels are synthesised
/// because only their names are available.
fn cnb_issue_to_github(issue: &CnbIssue, number: i64) -> GitHubIssue {
    GitHubIssue {
        number,
        title: issue.title.clone(),
        body: issue.body.clone(),
        state: issue.state.clone(),
        labels: issue
            .label_objects()
            .iter()
            .filter_map(cnb_label_to_github)
            .collect(),
        milestone: None,
        user: cnb_user(issue.author.as_ref()),
        assignees: Vec::new(),
        comments: issue.comment_count,
        created_at: issue.created_at.clone(),
        updated_at: issue.updated_at.clone(),
        // CNB sends an empty string for an open issue's closed_at.
        closed_at: (!issue.closed_at.is_empty()).then(|| issue.closed_at.clone()),
        pull_request: None,
    }
}

/// Map a CNB pull request onto the shared shape.
///
/// CNB keeps merging out of `state` (`state: closed` + `is_merged: true`), calls
/// a draft "wip", and sends full refs. Each of those is translated here so the
/// shared importer sees what it expects.
fn cnb_pull_to_github(pull: &CnbPull, number: i64) -> GitHubPR {
    GitHubPR {
        number,
        title: pull.title.clone(),
        body: pull.body.clone().filter(|body| !body.is_empty()),
        state: pull.state.clone(),
        merged: Some(pull.is_merged),
        merged_at: None,
        draft: pull.is_wip,
        user: cnb_user(pull.author.as_ref()),
        head: cnb_ref(pull.head.as_ref()),
        base: cnb_ref(pull.base.as_ref()),
        labels: pull
            .label_objects()
            .iter()
            .filter_map(cnb_label_to_github)
            .collect(),
        milestone: None,
        created_at: pull.created_at.clone(),
        updated_at: pull.updated_at.clone(),
        closed_at: (!pull.closed_at.is_empty()).then(|| pull.closed_at.clone()),
    }
}

/// CNB sends `refs/heads/main`; the importer stores and displays short names.
fn cnb_ref(reference: Option<&CnbPullRef>) -> GitHubRef {
    let empty = CnbPullRef {
        r#ref: String::new(),
        sha: String::new(),
    };
    let reference = reference.unwrap_or(&empty);
    GitHubRef {
        ref_name: reference
            .r#ref
            .trim_start_matches("refs/heads/")
            .to_string(),
        sha: reference.sha.clone(),
        label: None,
        repo: None,
    }
}

fn cnb_comment_to_github(comment: &CnbComment) -> GitHubComment {
    GitHubComment {
        id: comment
            .id
            .as_deref()
            .and_then(|id| id.parse().ok())
            .unwrap_or(0),
        body: comment.body.clone(),
        user: cnb_user(comment.author.as_ref()),
        created_at: comment.created_at.clone(),
        updated_at: comment.created_at.clone(),
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Import helpers — GitLab
// ═══════════════════════════════════════════════════════════════════════

async fn import_gitlab_labels(
    db: &DatabaseConnection,
    repo_id: i64,
    labels: &[GitLabLabel],
) -> Result<usize> {
    let existing = label_ops::list_by_repo(db, repo_id).await?;
    let now = Utc::now();
    let mut count = 0;

    for gl in labels {
        if existing.iter().any(|l| l.name == gl.name) {
            continue;
        }
        // GitLab colors are "#FF0000" with # prefix already
        let color = if gl.color.starts_with('#') {
            gl.color.clone()
        } else {
            format!("#{}", gl.color)
        };

        let model = label::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id),
            name: Set(gl.name.clone()),
            color: Set(color),
            description: Set(gl.description.clone()),
            created_at: Set(now),
            updated_at: Set(now),
        };

        if let Err(e) = label_ops::create(db, model).await {
            tracing::warn!("Failed to create label '{}': {e}", gl.name);
        } else {
            count += 1;
        }
    }

    Ok(count)
}

async fn import_gitlab_milestones(
    db: &DatabaseConnection,
    repo_id: i64,
    milestones: &[GitLabMilestone],
    milestone_map: &mut HashMap<String, i64>,
) -> Result<usize> {
    let existing = milestone_ops::list_by_repo(db, repo_id, None).await?;
    let now = Utc::now();
    let mut count = 0;

    for gm in milestones {
        if existing.iter().any(|m| m.title == gm.title) {
            continue;
        }

        // GitLab uses "active" instead of "open"
        let state = match gm.state.as_str() {
            "active" => "open",
            "closed" => "closed",
            _ => "open",
        };

        let due_date = parse_opt_datetime(&gm.due_date);

        let model = milestone::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id),
            title: Set(gm.title.clone()),
            description: Set(gm.description.clone()),
            state: Set(state.to_string()),
            due_date: Set(due_date),
            created_at: Set(now),
            updated_at: Set(now),
        };

        match milestone_ops::create(db, model).await {
            Ok(ms) => {
                milestone_map.insert(gm.title.clone(), ms.id);
                count += 1;
            }
            Err(e) => {
                tracing::warn!("Failed to create milestone '{}': {e}", gm.title);
            }
        }
    }

    Ok(count)
}

#[allow(clippy::too_many_arguments)]
async fn import_gitlab_issue(
    db: &DatabaseConnection,
    repo_id: i64,
    _target_owner: &str,
    _target_name: &str,
    issue: &GitLabIssue,
    notes: &[GitLabNote],
    user_map: &HashMap<String, i64>,
    milestone_map: &HashMap<String, i64>,
) -> Result<()> {
    let author_id = issue
        .author
        .as_ref()
        .and_then(|a| user_map.get(&a.username))
        .copied()
        .unwrap_or(1);

    // GitLab labels are plain strings
    let labels_json = if issue.labels.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&issue.labels).unwrap_or_else(|_| "[]".into()))
    };

    let milestone_id = issue
        .milestone
        .as_ref()
        .and_then(|m| milestone_map.get(&m.title))
        .copied();

    // GitLab's `iid` is the per-project number a body refers to
    // as `#12`; `id` is global and means nothing here.
    let number = issue.iid;
    let state = if issue.state == "closed" {
        "closed"
    } else {
        "open"
    };

    let model = rg_db::entities::issue::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(issue.title.clone()),
        body: Set(issue.description.clone()),
        state: Set(state.to_string()),
        author_id: Set(author_id),
        assignee_id: Set(None),
        milestone_id: Set(milestone_id),
        labels: Set(labels_json),
        created_at: Set(parse_datetime_or_now(&issue.created_at)),
        updated_at: Set(parse_datetime_or_now(&issue.updated_at)),
        closed_at: Set(parse_opt_datetime(&issue.closed_at)),
        deleted_at: Set(None),
        is_pinned: Set(false),
        is_locked: Set(false),
        lock_reason: Set(None),
        original_repo_id: Set(None),
        original_number: Set(None),
        issue_type: Set(None),
    };

    let txn = crate::issue::relations::begin_graph_write(db, repo_id).await?;
    let saved = issue_ops::insert_claimed(&txn, model).await?;
    txn.commit().await?;

    // Import notes (skip system notes)
    for note in notes {
        if note.system {
            continue;
        }
        let note_author = note
            .author
            .as_ref()
            .and_then(|a| user_map.get(&a.username))
            .copied()
            .unwrap_or(author_id);

        let cm = rg_db::entities::issue_comment::ActiveModel {
            id: sea_orm::NotSet,
            issue_id: Set(saved.id),
            author_id: Set(note_author),
            body: Set(note.body.clone().unwrap_or_default()),
            created_at: Set(parse_datetime_or_now(&note.created_at)),
            updated_at: Set(parse_datetime_or_now(&note.updated_at)),
        };

        if let Err(e) = issue_comment_ops::create(db, cm).await {
            tracing::warn!("Failed to import note on issue !{}: {e}", issue.iid);
        }
    }

    Ok(())
}

async fn import_gitlab_mr(
    db: &DatabaseConnection,
    repo_id: i64,
    mr: &GitLabMR,
    notes: &[GitLabNote],
    user_map: &HashMap<String, i64>,
    milestone_map: &HashMap<String, i64>,
) -> Result<()> {
    let (_guard, contended) =
        crate::repo::ref_safety::lock_repositories_with_contention(&[repo_id]).await;
    let author_id = mr
        .author
        .as_ref()
        .and_then(|a| user_map.get(&a.username))
        .copied()
        .unwrap_or(1);

    let labels_json = if mr.labels.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&mr.labels).unwrap_or_else(|_| "[]".into()))
    };

    let milestone_id = mr
        .milestone
        .as_ref()
        .and_then(|m| milestone_map.get(&m.title))
        .copied();

    // Same reasoning as issues: `iid` is what references point at.
    let number = mr.iid;
    let state = if mr.merged_at.is_some() {
        "merged"
    } else if mr.state == "closed" {
        "closed"
    } else {
        "open"
    };
    if contended && state == "open" {
        anyhow::bail!("repository refs changed concurrently; retry the merge request import");
    }

    let head_sha = [
        mr.sha.as_deref(),
        mr.diff_refs
            .as_ref()
            .and_then(|refs| refs.head_sha.as_deref()),
    ]
    .into_iter()
    .flatten()
    .find_map(|sha| {
        let oid = gix::ObjectId::from_hex(sha.as_bytes()).ok()?;
        (!oid.is_null()).then(|| oid.to_string())
    });

    let model = rg_db::entities::pull_request::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(mr.title.clone()),
        body: Set(mr.description.clone()),
        state: Set(state.to_string()),
        is_draft: Set(mr.draft),
        auto_merge_enabled: Set(false),
        auto_merge_strategy: Set(None),
        auto_merge_enabled_by_id: Set(None),
        auto_merge_enabled_at: Set(None),
        auto_merge_expected_head_sha: Set(None),
        author_id: Set(author_id),
        reviewer_id: Set(None),
        head_branch: Set(mr.source_branch.clone()),
        base_branch: Set(mr.target_branch.clone()),
        head_sha: Set(head_sha),
        merge_strategy: Set(None),
        merge_commit_sha: Set(None),
        head_repo_id: Set(None),
        milestone_id: Set(milestone_id),
        labels: Set(labels_json),
        created_at: Set(parse_datetime_or_now(&mr.created_at)),
        updated_at: Set(parse_datetime_or_now(&mr.updated_at)),
        closed_at: Set(parse_opt_datetime(&mr.closed_at)),
        merged_at: Set(parse_opt_datetime(&mr.merged_at)),
    };

    let saved = pull_request_ops::create(db, model).await?;

    // Import MR notes (skip system notes)
    for note in notes {
        if note.system {
            continue;
        }
        let note_author = note
            .author
            .as_ref()
            .and_then(|a| user_map.get(&a.username))
            .copied()
            .unwrap_or(author_id);

        // A note on a merge request belongs to the merge request. Writing it
        // into `issue_comments` with the pull-request id as `issue_id` produced
        // rows that no query could reach — nothing in `issues` has that id — so
        // the import counted them and the review showed none. Found by reading
        // the migrated merge request back and finding its note missing.
        let cm = rg_db::entities::pr_review::ActiveModel {
            id: sea_orm::NotSet,
            pr_id: Set(saved.id),
            repo_id: Set(repo_id),
            reviewer_id: Set(note_author),
            action: Set("comment".to_string()),
            body: Set(note.body.clone()),
            commit_id: Set(None),
            created_at: Set(parse_datetime_or_now(&note.created_at)),
        };

        if let Err(e) = rg_db::ops::pr_review_ops::create(db, cm).await {
            tracing::warn!("Failed to import MR note on !{}: {e}", mr.iid);
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn import_gitlab_releases(
    db: &DatabaseConnection,
    target: &ImportTarget,
    repo_root: &Path,
    storage: &Arc<dyn BlobStorage>,
    client: &GitLabClient,
    project_path: &str,
    releases: &[GitLabRelease],
    import_assets: bool,
    stats: &mut ImportStats,
) -> Result<()> {
    for release in releases {
        let title = release
            .name
            .clone()
            .unwrap_or_else(|| release.tag_name.clone());

        let mut created_release = false;
        let release_id = match rg_db::ops::release_ops::find_by_repo_and_tag(
            db,
            target.repo_id,
            &release.tag_name,
        )
        .await?
        {
            Some(existing) => existing.id,
            None => {
                match crate::release::service::create_release(
                    db,
                    target.repo_id,
                    1, // GitLab releases don't expose author in list; default to admin
                    &release.tag_name,
                    &title,
                    release.description.as_deref(),
                    &release.tag_name,
                    false, // is_draft — GitLab doesn't have drafts
                    false, // is_prerelease — could parse from tag name, simplified
                    repo_root,
                )
                .await
                {
                    Ok(created) => {
                        stats.releases_imported += 1;
                        created_release = true;
                        created.id
                    }
                    Err(e) => {
                        tracing::warn!("Failed to import release '{}': {e}", release.tag_name);
                        stats.record_failure(
                            ImportObject::Release,
                            None,
                            ImportFailureReason::Write,
                        );
                        continue;
                    }
                }
            }
        };

        if !import_assets {
            continue;
        }
        // GitLab's `sources` are auto-generated archive links, not stored
        // assets; report them as deliberately skipped rather than downloading.
        // Count them only when the release is new, so a retry does not add the
        // same skipped entries to the preserved stats a second time.
        if created_release {
            stats.release_assets_skipped += release.assets.sources.len();
        }
        for link in &release.assets.links {
            match client.download_release_link(&link.url).await {
                Ok(data) => {
                    store_imported_release_asset(
                        db,
                        target,
                        repo_root,
                        storage,
                        release_id,
                        link.id,
                        &link.name,
                        "application/octet-stream",
                        &data,
                        stats,
                    )
                    .await;
                }
                Err(error) => {
                    tracing::warn!(
                        project = %project_path,
                        release = %release.tag_name,
                        link = %link.name,
                        %error,
                        "Failed to download GitLab release link"
                    );
                    stats.record_failure(
                        ImportObject::ReleaseAsset,
                        Some(link.id),
                        ImportFailureReason::Download,
                    );
                }
            }
        }
    }

    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// Progress helpers
// ═══════════════════════════════════════════════════════════════════════

async fn update_stage(
    db: &DatabaseConnection,
    task_id: i64,
    status: &str,
    progress: i32,
    stage: &str,
) -> Result<()> {
    import_task_ops::update_progress(db, task_id, status, progress, Some(stage)).await?;
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// Public API: start import task
// ═══════════════════════════════════════════════════════════════════════

/// Create a new import task and start the background import process.
#[allow(clippy::too_many_arguments)]
pub async fn start_import(
    db: &DatabaseConnection,
    user_id: i64,
    platform: String,
    source_url: String,
    target_owner: String,
    target_name: String,
    auth_token: Option<String>,
    import_repo: bool,
    import_issues: bool,
    import_pull_requests: bool,
    import_wiki: bool,
    import_releases: bool,
    import_labels: bool,
    import_milestones: bool,
    import_webhooks: bool,
    import_release_assets: bool,
    storage: Arc<dyn BlobStorage>,
    repo_root: &Path,
    enc_key: &[u8; 32],
) -> CoreResult<ImportTask> {
    let target = target::authorize(db, user_id, &target_owner, &target_name, None).await?;
    let now = Utc::now();
    // Gitea goes through the GitHub importer, so it supports metadata too.
    // CNB delivers issues, labels, pull requests and their discussion comments
    // (verified against the live API) but has no milestone concept, and this
    // importer has no release or wiki path for it. `supports_metadata` gates the
    // whole group, so the unsupported flags are cleared here — storing them as
    // requested while `run_cnb_import` ignores them would report a migration
    // that never happened. Clearing beats erroring: the dialog sends these on by
    // default, so rejecting would fail every CNB import out of the box.
    let supports_metadata = matches!(platform.as_str(), "github" | "gitlab" | "gitea" | "cnb");
    // Webhooks and release assets go through the GitHub/Gitea/GitLab clients;
    // CNB has no hook or asset path in this importer, so the flags are cleared
    // rather than stored and silently ignored.
    let supports_webhooks_and_assets = matches!(platform.as_str(), "github" | "gitlab" | "gitea");
    let (import_wiki, import_releases, import_milestones) = if platform == "cnb" {
        if import_wiki || import_releases || import_milestones {
            tracing::info!(
                "CNB import: milestones, releases and wiki are not supported; the requested flags are cleared"
            );
        }
        (false, false, false)
    } else {
        (import_wiki, import_releases, import_milestones)
    };
    if !supports_webhooks_and_assets && (import_webhooks || import_release_assets) {
        tracing::info!(
            platform = %platform,
            "webhook and release-asset import are not supported for this platform; the requested flags are cleared"
        );
    }
    let import_webhooks = supports_webhooks_and_assets && import_webhooks;
    let import_release_assets =
        supports_webhooks_and_assets && import_releases && import_release_assets;
    // The column has always been called `auth_token_encrypted`; until now the
    // caller's string went straight in.
    let auth_token = match auth_token {
        Some(token) if !token.trim().is_empty() => {
            Some(crate::auth::encryption::encrypt(token.trim(), enc_key)?)
        }
        _ => None,
    };

    let model = import_task::ActiveModel {
        user_id: Set(user_id),
        repo_id: Set(target.repository.map(|repo| repo.id)),
        platform: Set(platform),
        source_url: Set(source_url),
        target_owner: Set(target.owner),
        target_name: Set(target.name),
        auth_token_encrypted: Set(auth_token),
        status: Set("pending".to_string()),
        progress: Set(0),
        stage: Set(None),
        error: Set(None),
        user_mapping: Set(None),
        import_repo: Set(import_repo),
        import_issues: Set(supports_metadata && import_issues),
        import_pull_requests: Set(supports_metadata && import_pull_requests),
        import_wiki: Set(supports_metadata && import_wiki),
        import_releases: Set(supports_metadata && import_releases),
        import_labels: Set(supports_metadata && import_labels),
        import_milestones: Set(supports_metadata && import_milestones),
        import_webhooks: Set(import_webhooks),
        import_release_assets: Set(import_release_assets),
        stats: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };

    let task = import_task_ops::create(db, model).await?;
    spawn_import(db, task.clone(), storage, repo_root, enc_key, None);
    Ok(task)
}

/// Requeue the unsuccessful parts of a partial import for the original requester.
pub async fn retry_import(
    db: &DatabaseConnection,
    user_id: i64,
    task_id: i64,
    storage: Arc<dyn BlobStorage>,
    repo_root: &Path,
    enc_key: &[u8; 32],
) -> CoreResult<ImportTask> {
    let task = import_task_ops::find_by_id(db, task_id)
        .await?
        .filter(|task| task.user_id == user_id)
        .ok_or_else(|| CoreError::not_found("import task not found"))?;
    if task.status != "partial" {
        return Err(CoreError::conflict(
            "the import task has no retryable partial result",
        ));
    }
    let raw_stats = task
        .stats
        .as_deref()
        .ok_or_else(|| CoreError::conflict("the import task has no retryable partial result"))?;
    let stats = serde_json::from_str::<ImportStats>(raw_stats)
        .ok()
        .filter(|stats| {
            stats
                .failures
                .iter()
                .any(|failure| failure.reason != ImportFailureReason::InvalidNumber)
        })
        .ok_or_else(|| CoreError::conflict("the import task has no retryable partial result"))?;

    target::authorize(
        db,
        user_id,
        &task.target_owner,
        &task.target_name,
        task.repo_id,
    )
    .await?;
    let queued = import_task_ops::requeue_partial(db, task.id, user_id, raw_stats)
        .await?
        .ok_or_else(|| CoreError::conflict("the import task has already changed"))?;
    spawn_import(db, queued.clone(), storage, repo_root, enc_key, Some(stats));
    Ok(queued)
}

fn spawn_import(
    db: &DatabaseConnection,
    task: ImportTask,
    storage: Arc<dyn BlobStorage>,
    repo_root: &Path,
    enc_key: &[u8; 32],
    retry: Option<ImportStats>,
) {
    let db_clone = db.clone();
    let repo_root_clone = repo_root.to_path_buf();
    let key = *enc_key;
    let previous = retry.as_ref().and(task.stats.as_deref()).map(str::to_owned);
    tokio::spawn(async move {
        let result =
            match run_import_attempt(&db_clone, &task, &repo_root_clone, &storage, &key, retry)
                .await
            {
                Ok(stats) => persist_import_stats(&db_clone, task.id, &stats).await,
                Err(e) => {
                    let message = user_visible_failure(&e);
                    if let Some(previous) = previous {
                        import_task_ops::finish(&db_clone, task.id, &previous, true, Some(&message))
                            .await
                    } else {
                        import_task_ops::mark_failed(&db_clone, task.id, &message).await
                    }
                }
            };
        if let Err(error) = result {
            tracing::warn!(task_id = task.id, %error, "could not record import result");
        }
    });
}

async fn persist_import_stats(
    db: &DatabaseConnection,
    task_id: i64,
    stats: &ImportStats,
) -> Result<ImportTask> {
    let stats_json = serde_json::to_string(stats)?;
    import_task_ops::finish(db, task_id, &stats_json, !stats.failures.is_empty(), None).await
}

/// Text stored in the import task's `error` field, which the owner can read
/// back over the API. Failures the user can act on (bad URL, unknown target
/// owner, rejected token) keep their message; everything else is logged for
/// operators and replaced by a generic line so paths, SQL text and tokens
/// embedded in lower-level errors never reach the client.
fn user_visible_failure(error: &anyhow::Error) -> String {
    match error.downcast_ref::<CoreError>() {
        Some(CoreError::NotFound(msg))
        | Some(CoreError::Forbidden(msg))
        | Some(CoreError::Conflict(msg))
        | Some(CoreError::InvalidInput(msg)) => msg.clone(),
        _ => {
            tracing::error!(error = %format!("{error:#}"), "import task failed");
            "import failed due to an internal error; see the server logs".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_failure_report_stays_bounded_and_retains_deferred_work() {
        let mut stats = ImportStats::default();
        for object in [ImportObject::Issue, ImportObject::PullRequest] {
            for offset in 0..MAX_CNB_FAILURES_PER_OBJECT {
                stats.failures.push(ImportFailure {
                    object,
                    source_number: Some(i64::MAX - offset as i64),
                    reason: ImportFailureReason::MissingFromSource,
                });
            }
            assert!(defer_cnb_object_if_full(&mut stats, object, 500));
        }
        assert!(serde_json::to_vec(&stats).unwrap().len() < 65_535);

        let retry = [
            ImportFailure {
                object: ImportObject::Issue,
                source_number: Some(2),
                reason: ImportFailureReason::FetchComments,
            },
            ImportFailure {
                object: ImportObject::Issue,
                source_number: Some(5),
                reason: ImportFailureReason::Deferred,
            },
        ];
        let mut next = ImportStats::default();
        record_cnb_list_failure(&mut next, Some(&retry), ImportObject::Issue);
        assert_eq!(next.failures, retry);
        let objects = cnb_objects(
            &["7", "5", "4", "3", "2", "1"],
            |number| number,
            Some(&retry),
            ImportObject::Issue,
            &mut ImportStats::default(),
        );
        assert_eq!(
            objects
                .into_iter()
                .map(|entry| (entry.number, entry.previously_failed))
                .collect::<Vec<_>>(),
            [(2, true), (5, false), (7, false)]
        );
    }

    #[tokio::test]
    async fn cnb_retries_keep_successful_objects_and_rollback_failed_children() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = CnbClient::with_base(
            "fixture".into(),
            format!("http://{}", listener.local_addr().unwrap()),
        );
        let server = tokio::spawn(async move {
            let mut comments_attempts = 0;
            while let Ok((stream, _)) = listener.accept().await {
                let mut stream = tokio::io::BufReader::new(stream);
                let mut first = String::new();
                stream.read_line(&mut first).await.unwrap();
                let url = first.split_whitespace().nth(1).unwrap_or("");
                loop {
                    let mut header = String::new();
                    if stream.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                }
                let (status, body) = match url.split('?').next().unwrap() {
                    "/upstream/project" => ("200 OK", r#"{"visibility_level":"Private"}"#),
                    "/upstream/project/-/issues" if url.contains("state=open") => (
                        "200 OK",
                        r#"[{"number":"1","title":"first","body":"saved","state":"open"},
                            {"number":"2","title":"second","body":"after retry","state":"open"}]"#,
                    ),
                    "/upstream/project/-/issues" => ("200 OK", "[]"),
                    "/upstream/project/-/issues/1/comments" => {
                        ("200 OK", r#"[{"body":"existing comment"}]"#)
                    }
                    "/upstream/project/-/issues/2/comments" => {
                        comments_attempts += 1;
                        if comments_attempts <= 2 {
                            (
                                "403 Forbidden",
                                r#"{"error":"fixture upstream diagnostic"}"#,
                            )
                        } else {
                            ("200 OK", r#"[{"body":"new comment"}]"#)
                        }
                    }
                    _ => ("404 Not Found", "{}"),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        });

        let root = tempfile::tempdir().unwrap();
        let db = rg_db::connect("sqlite::memory:").await.unwrap();
        rg_db::run_migrations(&db).await.unwrap();
        let owner = rg_db::ops::user_ops::create_user(
            &db,
            "import-owner",
            "import-owner@example.test",
            "",
            "Import Owner",
        )
        .await
        .unwrap();
        let task = import_task_ops::create(
            &db,
            import_task::ActiveModel {
                user_id: Set(owner.id),
                platform: Set("cnb".into()),
                source_url: Set("https://cnb.cool/upstream/project".into()),
                target_owner: Set(owner.username),
                target_name: Set("imported".into()),
                import_repo: Set(false),
                import_labels: Set(false),
                import_pull_requests: Set(false),
                created_at: Set(Utc::now()),
                updated_at: Set(Utc::now()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut stats = ImportStats::default();
        run_cnb_import_with_client(&db, &task, root.path(), None, &client, &mut stats, None)
            .await
            .unwrap();
        let mut task = persist_import_stats(&db, task.id, &stats).await.unwrap();
        let repo_id = task.repo_id.unwrap();
        db.execute_unprepared(
            "CREATE TRIGGER reject_import_comment BEFORE INSERT ON issue_comments \
             WHEN NEW.body = 'new comment' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END",
        )
        .await
        .unwrap();

        for expected in [
            ImportFailureReason::FetchComments,
            ImportFailureReason::FetchComments,
            ImportFailureReason::Write,
        ] {
            assert_eq!(task.status, "partial");
            assert_eq!(stats.issues_imported, 1);
            assert_eq!(stats.issue_comments_imported, 1);
            assert_eq!(
                stats.failures,
                [ImportFailure {
                    object: ImportObject::Issue,
                    source_number: Some(2),
                    reason: expected,
                }]
            );
            assert!(issue_ops::find_by_repo_and_number(&db, repo_id, 2)
                .await
                .unwrap()
                .is_none());
            let first = issue_ops::find_by_repo_and_number(&db, repo_id, 1)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                issue_comment_ops::list_by_issue(&db, first.id)
                    .await
                    .unwrap()
                    .len(),
                1
            );
            if expected == ImportFailureReason::Write {
                db.execute_unprepared("DROP TRIGGER reject_import_comment")
                    .await
                    .unwrap();
            }

            let raw = task.stats.as_deref().unwrap();
            assert!(!raw.contains("fixture upstream diagnostic"));
            assert!(
                import_task_ops::requeue_partial(&db, task.id, owner.id, "{}")
                    .await
                    .unwrap()
                    .is_none()
            );
            let queued = import_task_ops::requeue_partial(&db, task.id, owner.id, raw)
                .await
                .unwrap()
                .unwrap();
            assert!(
                import_task_ops::requeue_partial(&db, task.id, owner.id, raw)
                    .await
                    .unwrap()
                    .is_none()
            );
            let failures = std::mem::take(&mut stats.failures);
            run_cnb_import_with_client(
                &db,
                &queued,
                root.path(),
                None,
                &client,
                &mut stats,
                Some(&failures),
            )
            .await
            .unwrap();
            task = persist_import_stats(&db, task.id, &stats).await.unwrap();
        }
        assert_eq!(task.status, "completed");
        assert_eq!(stats.issues_imported, 2);
        assert_eq!(stats.issue_comments_imported, 2);
        assert!(stats.failures.is_empty());
        let second = issue_ops::find_by_repo_and_number(&db, repo_id, 2)
            .await
            .unwrap()
            .unwrap();
        let comments = issue_comment_ops::list_by_issue(&db, second.id)
            .await
            .unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].body, "new comment");
        server.abort();
    }

    /// Self-hosted GitLab is the common case; a client pointed at gitlab.com
    /// reports "project not found" for a project that exists.
    #[test]
    fn gitlab_api_base_is_derived_from_the_repository_url() {
        assert_eq!(
            gitlab_api_base("https://gitlab.example.com/group/project").unwrap(),
            "https://gitlab.example.com/api/v4"
        );
        assert_eq!(
            gitlab_api_base("http://localhost:8929/group/sub/project.git").unwrap(),
            "http://localhost:8929/api/v4"
        );
        assert!(gitlab_api_base("no-scheme/group/project").is_err());
    }

    /// CNB's lowercase verdicts must become the shared uppercase states; an
    /// unknown value must not be treated as an approval.
    #[test]
    fn cnb_review_states_map_to_the_shared_vocabulary() {
        let review = |state: &str| CnbReview {
            id: Some("2120215139786158080".to_string()),
            state: state.to_string(),
            body: Some(String::new()),
            author: None,
            created_at: "2026-11-10T18:00:55Z".to_string(),
        };
        assert_eq!(cnb_review_to_github(&review("approved")).state, "APPROVED");
        assert_eq!(
            cnb_review_to_github(&review("changes_requested")).state,
            "CHANGES_REQUESTED"
        );
        assert_eq!(
            cnb_review_to_github(&review("dismissed")).state,
            "DISMISSED"
        );
        assert_eq!(
            cnb_review_to_github(&review("commented")).state,
            "COMMENTED"
        );
        assert_eq!(
            cnb_review_to_github(&review("something-new")).state,
            "COMMENTED"
        );
    }

    /// A label defined on the repository and the same label seen on an issue
    /// must become one row, with the colour CNB sent rather than `ededed`.
    #[test]
    fn cnb_label_colours_survive_and_duplicates_collapse() {
        let from_repo = CnbLabel {
            id: Some("1838192555308494848".to_string()),
            name: Some("bug".to_string()),
            description: Some(String::new()),
            color: Some("#FCEEE8".to_string()),
        };
        let from_issue = CnbLabel {
            id: Some("1838192555308494848".to_string()),
            name: Some("bug".to_string()),
            description: None,
            color: Some("#FCEEE8".to_string()),
        };
        let bare_string = CnbLabel {
            id: None,
            name: Some("enhancement".to_string()),
            description: None,
            color: None,
        };
        let labels = dedupe_labels(vec![from_repo, from_issue, bare_string]);
        assert_eq!(labels.len(), 2);

        let bug = cnb_label_to_github(&labels[0]).expect("has a name");
        assert_eq!(bug.color, "#FCEEE8");
        // An empty description is absence, not an empty string to display.
        assert_eq!(bug.description, None);

        // A bare-string label has no colour to keep, so the shared importer's
        // default applies.
        let enhancement = cnb_label_to_github(&labels[1]).expect("has a name");
        assert_eq!(enhancement.color, "ededed");
    }

    /// The API base comes from the repository URL the user pasted. Ports and
    /// nested paths must survive: self-hosted Gitea is often on one or both.
    #[test]
    fn gitea_api_base_is_derived_from_the_repository_url() {
        assert_eq!(
            gitea_api_base("https://gitea.example.com/alice/project").unwrap(),
            "https://gitea.example.com/api/v1"
        );
        assert_eq!(
            gitea_api_base("https://git.example.com:3000/alice/project/").unwrap(),
            "https://git.example.com:3000/api/v1"
        );
        assert_eq!(
            gitea_api_base("http://localhost:8080/alice/project.git").unwrap(),
            "http://localhost:8080/api/v1"
        );
        assert!(gitea_api_base("not-a-url").is_err());
    }

    /// Gitea omits fields GitHub requires on two of the four payloads. Both
    /// took a real migration down (milestone at 25 %, release would have been
    /// next), so both shapes are pinned against what Gitea 1.22 actually sent.
    #[test]
    fn gitea_milestone_and_release_payloads_parse() {
        // Copied from `GET /api/v1/repos/{owner}/{repo}/milestones` on Gitea
        // 1.22.6 — note the absence of `number`.
        let milestone = r#"{
            "id": 1,
            "title": "v1.0",
            "description": "first release",
            "state": "open",
            "open_issues": 2,
            "closed_issues": 0,
            "created_at": "2026-11-24T15:15:46Z",
            "updated_at": "2026-11-24T15:15:46Z",
            "closed_at": null,
            "due_on": null
        }"#;
        let parsed: crate::import::github_client::GitHubMilestone =
            serde_json::from_str(milestone).expect("Gitea milestone must parse");
        assert_eq!(parsed.title, "v1.0");
        assert_eq!(parsed.number, 0, "absent number falls back to 0");

        // `GET /repos/{owner}/{repo}/releases` — note the absence of
        // `created_at`, which GitHub always sends.
        let release = r#"{
            "id": 1,
            "tag_name": "v1.0.0",
            "target_commitish": "main",
            "name": "First",
            "body": "release notes",
            "url": "http://localhost:3300/api/v1/repos/alice/gitea-demo/releases/1",
            "html_url": "http://localhost:3300/alice/gitea-demo/releases/tag/v1.0.0",
            "tarball_url": "",
            "zipball_url": "",
            "draft": false,
            "prerelease": false,
            "created_at": null,
            "published_at": "2026-11-24T15:15:46Z",
            "author": {"id": 1, "login": "alice"},
            "assets": []
        }"#;
        let parsed: crate::import::github_client::GitHubRelease =
            serde_json::from_str(release).expect("Gitea release must parse");
        assert_eq!(parsed.tag_name, "v1.0.0");
        assert_eq!(parsed.name.as_deref(), Some("First"));
    }

    /// Gitea answers with the GitHub-shaped payload. If this stops parsing, the
    /// import silently loses issues — so the shape is pinned here rather than
    /// discovered per migration.
    #[test]
    fn a_gitea_issue_payload_parses_with_the_github_client_types() {
        let payload = r#"{
            "id": 12,
            "number": 3,
            "title": "Something broke",
            "body": "steps to reproduce",
            "state": "closed",
            "labels": [{"id": 1, "name": "bug", "color": "e11d21", "description": null}],
            "milestone": null,
            "user": {"id": 7, "login": "alice", "avatar_url": "https://example/avatar.png"},
            "assignees": null,
            "comments": 4,
            "created_at": "2026-01-02T03:04:05Z",
            "updated_at": "2026-01-03T03:04:05Z",
            "closed_at": "2026-01-03T03:04:05Z"
        }"#;
        let issue: crate::import::github_client::GitHubIssue =
            serde_json::from_str(payload).expect("Gitea payload must parse");
        assert_eq!(issue.number, 3);
        assert_eq!(issue.state, "closed");
        assert_eq!(issue.labels.len(), 1);
        assert_eq!(issue.labels[0].name, "bug");
        assert_eq!(issue.user.as_ref().map(|u| u.login.as_str()), Some("alice"));
        assert!(issue.pull_request.is_none());
    }

    /// The exact header gix sends. These platforms compare
    /// `base64(user:token)` literally, so the bytes matter.
    #[test]
    fn the_basic_auth_header_is_the_standard_form() {
        assert_eq!(
            http_auth_override("x-access-token", "ghp_example"),
            "http.extraHeader=Authorization: Basic eC1hY2Nlc3MtdG9rZW46Z2hwX2V4YW1wbGU="
        );
        // GitLab's convention: any user works, `oauth2` is the documented one.
        assert_eq!(
            http_auth_override("oauth2", "glpat-example"),
            "http.extraHeader=Authorization: Basic b2F1dGgyOmdscGF0LWV4YW1wbGU="
        );
    }

    /// A token must never be spliced into the URL: gix writes the clone URL into
    /// the new repository's config as `remote.origin.url`.
    #[test]
    fn a_token_never_appears_in_the_clone_url() {
        let auth = SourceAuth {
            username: "x-access-token".to_string(),
            token: "super-secret".to_string(),
        };
        let override_value = http_auth_override(&auth.username, &auth.token);
        assert!(!override_value.contains("super-secret"));
        // ...but it does decode back to user:token, so it is the right credential.
        use base64::Engine as _;
        let encoded = override_value
            .strip_prefix("http.extraHeader=Authorization: Basic ")
            .expect("basic scheme");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        assert_eq!(
            String::from_utf8(decoded).unwrap(),
            "x-access-token:super-secret"
        );
        assert!(!is_http_url("git://example.com/a.git"));
        assert!(is_http_url("https://example.com/a.git"));
    }

    /// A public target must still use a supplied source token: auth-required
    /// instances (e.g. Gitea with `REQUIRE_SIGNIN_VIEW`) reject anonymous
    /// clones even for repositories reported as public.
    #[test]
    fn public_targets_use_explicit_source_credentials() {
        let auth = SourceAuth {
            username: "x-access-token".to_string(),
            token: "token".to_string(),
        };
        assert!(clone_uses_source_options(Some(&auth), false));
        assert!(clone_uses_source_options(None, true));
        assert!(clone_uses_source_options(Some(&auth), true));
        assert!(!clone_uses_source_options(None, false));
    }

    /// The column has always been named `auth_token_encrypted`, and rows written
    /// before this change hold plaintext in it. Both have to read back.
    #[test]
    fn stored_tokens_are_read_as_ciphertext_or_legacy_plaintext() {
        let key = crate::auth::encryption::derive_key("import-test-secret");
        let encrypted = crate::auth::encryption::encrypt("ghp_live_token", &key).unwrap();
        assert_eq!(
            decode_task_token(&encrypted, &key).unwrap(),
            "ghp_live_token"
        );
        // Legacy row: plaintext that is not shaped like ciphertext.
        assert_eq!(decode_task_token("ghp_legacy", &key).unwrap(), "ghp_legacy");
        // Ciphertext we cannot open is an error, not a plaintext guess.
        let other = crate::auth::encryption::derive_key("different-secret");
        let error = decode_task_token(&encrypted, &other).unwrap_err();
        assert!(
            format!("{error}").contains("cannot be decrypted"),
            "unexpected error: {error}"
        );
    }

    /// `clone_repo` replaced `git clone --bare`, so the result still has to be
    /// The target directory is created before anything is fetched, so a bare
    /// repository that exists proves nothing. Asking about refs is what stops a
    /// failed clone from being reported as a successful, empty migration.
    #[test]
    fn a_bare_repository_without_refs_is_not_a_finished_clone() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("never-created");
        assert!(!repository_has_refs(&missing));

        let empty = temp.path().join("empty.git");
        gix::init_bare(&empty).unwrap();
        assert!(!repository_has_refs(&empty), "HEAD alone is not a clone");
    }

    /// a bare repository that Git itself accepts, with the source branches and
    /// tags intact.
    #[test]
    fn clone_repo_builds_a_bare_repository_git_can_read() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let git = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
        let run = |args: &[&str], cwd: Option<&Path>| {
            assert!(
                git.run(args, cwd).unwrap().success(),
                "git {args:?} failed while setting up the fixture"
            );
        };
        run(&["init", "-b", "main", &source.to_string_lossy()], None);
        run(
            &["config", "user.email", "import@example.com"],
            Some(&source),
        );
        run(&["config", "user.name", "Import"], Some(&source));
        std::fs::write(source.join("README.md"), "imported\n").unwrap();
        run(&["add", "-A"], Some(&source));
        run(&["commit", "-m", "initial"], Some(&source));
        run(&["tag", "v1"], Some(&source));
        let head = git
            .run(&["rev-parse", "HEAD"], Some(&source))
            .unwrap()
            .stdout_str()
            .trim()
            .to_owned();

        let target = temp.path().join("staged.git");
        clone_repo(
            &source.to_string_lossy(),
            &target,
            source_open_options(None, &source.to_string_lossy()),
        )
        .unwrap();

        let cloned = gix::open(&target).expect("cloned repository must open");
        assert!(cloned.is_bare(), "the clone must be a bare repository");
        let cloned_head = cloned.head_id().expect("HEAD must be resolvable");
        assert_eq!(cloned_head.detach().to_string(), head);

        // Git is the reference implementation: it must accept the repository
        // and resolve the same branch and tag.
        let branch = git.run(&["rev-parse", "main"], Some(&target)).unwrap();
        assert!(branch.success(), "git must resolve refs/heads/main");
        assert_eq!(branch.stdout_str().trim(), head);
        let tag = git.run(&["rev-parse", "v1"], Some(&target)).unwrap();
        assert!(tag.success(), "tags must be cloned as well");
        assert_eq!(tag.stdout_str().trim(), head);

        let config = std::fs::read_to_string(target.join("config")).unwrap();
        assert!(!config.contains("origin"));
        assert!(!config.contains(&*source.to_string_lossy()));
    }

    #[test]
    fn visibility_evidence_must_describe_the_cloned_repository() {
        let public = "https://forge.example/org/repo.git";
        assert!(same_http_repo("https://forge.example/org/repo/", public));
        assert!(!same_http_repo(
            "https://other.example/org/repo.git",
            public
        ));
        assert!(!same_http_repo(
            "https://forge.example/org/other.git",
            public
        ));
        assert!(!same_http_repo(
            "https://account@forge.example/org/repo.git",
            public
        ));
    }
}
