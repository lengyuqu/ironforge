//! CI/CD business logic and utilities.

pub mod log_write_queue;
pub mod scopes;
pub mod workflow;
pub mod workflow_inputs;

use anyhow::Result;
use sea_orm::DatabaseConnection;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;

/// Parameters for triggering a CI pipeline.
///
/// M-14: Moved from `rg-ci` to `rg-core` so that `rg-http` can depend
/// only on `rg-core` for CI types, removing the direct `rg-http → rg-ci`
/// dependency.
pub struct TriggerPipelineParams<'a> {
    pub db: &'a DatabaseConnection,
    pub repo_path: &'a Path,
    pub repo_id: i64,
    pub commit_sha: &'a str,
    pub ref_name: &'a str,
    pub trigger_type: &'a str,
    pub triggered_by: Option<i64>,
    pub docker_enabled: bool,
    pub external_runners: bool,
    /// Whether jobs **without** an `image` may run on the host via `sh -c`.
    ///
    /// Defaults to `false`: a CI script is attacker-influenced input (it comes
    /// from a repository), so executing it directly on the server host is
    /// equivalent to remote code execution. Operators that accept that risk can
    /// opt in explicitly.
    pub allow_host_execution: bool,
    pub jwt_secret: Option<&'a str>,
    pub external_url: Option<&'a str>,
}

/// A retry starts a new pipeline but continues the source attempt's history.
/// Both JSON fields must be committed with the new jobs before dispatch.
pub struct PipelineRetry<'a> {
    pub workflow_id: Option<&'a str>,
    pub attempt_history_json: &'a str,
    pub attempt_source_json: &'a str,
}

/// Parameters for resuming an existing pipeline after a manual gate.
pub struct ResumePipelineParams<'a> {
    pub db: &'a DatabaseConnection,
    pub repo_path: &'a Path,
    pub repo_id: i64,
    pub pipeline_id: i64,
    pub docker_enabled: bool,
    pub external_runners: bool,
    /// See [`TriggerPipelineParams::allow_host_execution`].
    pub allow_host_execution: bool,
    pub jwt_secret: Option<&'a str>,
    pub external_url: Option<&'a str>,
}

/// Parameters for dispatching one named workflow by hand.
///
/// A dispatch is not a retry and not a plain trigger: it names a workflow
/// *definition*, carries values for the inputs that definition declares, and
/// must not run any other workflow that happens to match the same event.
pub struct DispatchWorkflowParams<'a> {
    pub db: &'a DatabaseConnection,
    pub repo_path: &'a Path,
    pub repo_id: i64,
    /// Stable id of the workflow (repository-relative path).
    pub workflow_id: &'a str,
    pub commit_sha: &'a str,
    pub ref_name: &'a str,
    /// Declared inputs, already type-checked by the caller.
    pub inputs: std::collections::HashMap<String, String>,
    /// Workflow ids whose stored state is disabled.
    pub disabled: std::collections::HashSet<String>,
    pub triggered_by: Option<i64>,
    pub docker_enabled: bool,
    pub external_runners: bool,
    /// See [`TriggerPipelineParams::allow_host_execution`].
    pub allow_host_execution: bool,
    pub jwt_secret: Option<&'a str>,
    pub external_url: Option<&'a str>,
}

/// Trait for CI pipeline triggering, implemented by `rg-ci`.
///
/// M-14: This trait decouples `rg-http` from `rg-ci`. The HTTP layer
/// calls through this trait instead of directly importing `rg-ci`.
pub trait CiTrigger: Send + Sync {
    /// Check if a repo has CI config at the given commit.
    fn has_ci_config(&self, repo_path: &Path, commit_sha: &str) -> bool;

    /// Trigger a CI pipeline. Returns the pipeline ID.
    fn trigger_pipeline<'a>(
        &'a self,
        params: TriggerPipelineParams<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<i64>> + Send + 'a>>;

    /// Whether this engine can create and execute diagnostic retry attempts.
    fn supports_retry_debug(&self) -> bool {
        false
    }

    /// Publish a new pipeline with the previous attempt's frozen history.
    fn trigger_retry<'a>(
        &'a self,
        _params: TriggerPipelineParams<'a>,
        _retry: PipelineRetry<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<i64>> + Send + 'a>> {
        Box::pin(async { anyhow::bail!("CI engine does not support recorded pipeline retries") })
    }

    /// Resume an existing pipeline whose manual job has been released.
    fn resume_pipeline<'a>(
        &'a self,
        params: ResumePipelineParams<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

    /// Run one named workflow on one ref. Returns the pipeline ID.
    fn dispatch_workflow<'a>(
        &'a self,
        params: DispatchWorkflowParams<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<i64>> + Send + 'a>>;

    /// Read every workflow definition the repository declares at a commit.
    ///
    /// Returns the engine's own error type through `anyhow`: a repository that
    /// cannot be opened is a storage failure, while a file that cannot be
    /// parsed is reported per definition inside the catalog, not as an error
    /// for the whole list.
    fn workflow_catalog(
        &self,
        repo_path: &Path,
        commit_sha: &str,
    ) -> Result<workflow::WorkflowCatalog>;
}

/// Check if a repo has any CI config at the given commit.
///
/// M-14: Moved from `rg-ci` to `rg-core` so it can be used without
/// depending on `rg-ci`.
pub fn has_ci_config(repo_path: &Path, commit_sha: &str) -> bool {
    let repo = match gix::open(repo_path) {
        Ok(r) => r,
        Err(_) => return false,
    };

    // Check Gitea Actions format
    let tree_revspec = format!("{}:.gitea/workflows", commit_sha);
    if repo.rev_parse_single(tree_revspec.as_str()).is_ok() {
        return true;
    }

    // Check native format
    let revspec = format!("{}:.ironforge-ci.yml", commit_sha);
    repo.rev_parse_single(revspec.as_str()).is_ok()
}

/// Record a repository event once a pipeline reaches a terminal status.
///
/// `events wait --run` subscribes to `pipeline.completed` and re-reads the
/// pipeline before deciding, so the event payload is only a wake-up hint and
/// carries the identity fields needed to narrow the re-check.
pub async fn record_pipeline_completed(
    db: &DatabaseConnection,
    pipeline_id: i64,
    status: &str,
) -> Result<()> {
    let Some(pipeline) = rg_db::ops::pipeline_ops::get_pipeline(db, pipeline_id).await? else {
        return Ok(());
    };
    let payload = serde_json::json!({
        "event": "pipeline.completed",
        "pipeline": {
            "id": pipeline.id,
            "repo_id": pipeline.repo_id,
            "status": status,
            "commit_sha": pipeline.commit_sha,
            "ref_name": pipeline.ref_name,
            "trigger_type": pipeline.trigger_type,
            "workflow_id": pipeline.workflow_id,
            "triggered_by": pipeline.triggered_by,
            "finished_at": pipeline.finished_at.map(|t| t.to_string()),
        }
    });
    crate::webhook::service::trigger_event(db, pipeline.repo_id, "pipeline.completed", &payload)
        .await
}
