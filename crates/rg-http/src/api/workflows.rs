//! REST API for workflow *definitions*: what the repository declares, whether
//! each is enabled, and running one by hand.
//!
//! These routes are deliberately separate from `/pipelines`: a pipeline is a
//! run that happened, a workflow is a file that could run. Listing one as the
//! other is the mistake this module exists to prevent.
//!
//! The definitions themselves live in git and are read from the resolved
//! commit; only the enabled flag is stored (`ci_workflow_states`).

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::api::repo_access;
use crate::error::AppError;
use crate::AppState;

// ── Response types ───────────────────────────────────────────────

/// One workflow definition, as the client sees it.
#[derive(Serialize, utoipa::ToSchema)]
pub struct WorkflowResponse {
    /// Stable identifier: the repository-relative path.
    pub id: String,
    pub path: String,
    /// Display name. Not unique: several files may share one.
    pub name: String,
    /// `gitea_actions` or `native`.
    pub format: String,
    pub triggers: WorkflowTriggersResponse,
    /// `none`, `dispatch` or `job`.
    pub manual: String,
    pub inputs: Vec<WorkflowInputResponse>,
    pub jobs: Vec<String>,
    /// Whether the stored state says enabled.
    pub enabled: bool,
    /// Optimistic-concurrency version; 0 when the state was never written.
    pub version: i64,
    /// Whether a dispatch would be accepted right now.
    pub can_run: bool,
    /// Why the file cannot become a pipeline, when it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct WorkflowTriggersResponse {
    pub events: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub push_branches: Vec<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct WorkflowInputResponse {
    pub name: String,
    /// `string`, `boolean` or `choice`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct WorkflowListResponse {
    /// The commit the definitions were read from.
    pub commit_sha: String,
    pub workflows: Vec<WorkflowResponse>,
}

/// The outcome of a state change.
#[derive(Serialize, utoipa::ToSchema)]
pub struct WorkflowStateResponse {
    pub id: String,
    pub enabled: bool,
    /// The version after the write; pass it as `expected_version` next time.
    pub version: i64,
    /// What changed. `false` when the state already had this value.
    pub changed: bool,
}

/// A dispatched run.
#[derive(Serialize, utoipa::ToSchema)]
pub struct WorkflowDispatchResponse {
    pub id: i64,
    pub status: String,
    pub commit_sha: String,
    pub ref_name: String,
    pub workflow_id: String,
}

// ── Request types ────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct WorkflowListQuery {
    /// Git ref or commit SHA to read the definitions from. Defaults to the
    /// repository default branch.
    #[serde(default)]
    pub r#ref: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct WorkflowStateRequest {
    /// Version the caller last read. A mismatch is refused (409) instead of
    /// overwriting a concurrent change.
    pub expected_version: Option<i64>,
}

/// The same version, for the verbs that carry no body.
#[derive(Deserialize)]
pub struct WorkflowStateQuery {
    #[serde(default)]
    pub expected_version: Option<i64>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct DispatchWorkflowRequest {
    /// Git ref or commit SHA to run on. Defaults to the default branch.
    pub r#ref: Option<String>,
    /// Values for the workflow's declared `workflow_dispatch` inputs.
    #[serde(default)]
    pub inputs: std::collections::HashMap<String, String>,
}

// ── Handlers ─────────────────────────────────────────────────────

/// GET /api/v1/repos/:owner/:name/workflows
///
/// Lists the workflow definitions at a commit, with their enabled state.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/workflows",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("ref" = Option<String>, Query, description = "Git ref or commit SHA; defaults to the default branch"),
    ),
    responses(
        (status = 200, description = "Workflow definitions at the commit", body = WorkflowListResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository or ref not found", body = crate::error::ErrorResponse),
    ),
)]
pub async fn list_workflows(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<WorkflowListQuery>,
) -> impl IntoResponse {
    let repo = match repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    match catalog_for(&state, &repo, &owner, &name, query.r#ref.as_deref()).await {
        Ok((commit_sha, workflows)) => Json(WorkflowListResponse {
            commit_sha,
            workflows,
        })
        .into_response(),
        Err(error) => error.into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/workflows/{workflow_id}
///
/// One definition. `workflow_id` is the stable id (a repository-relative path
/// such as `.gitea/workflows/ci.yml`), percent-encoded so the slashes survive
/// routing.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/workflows/{workflow_id}",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("workflow_id" = String, Path, description = "Stable workflow id (repository-relative path)"),
        ("ref" = Option<String>, Query, description = "Git ref or commit SHA; defaults to the default branch"),
    ),
    responses(
        (status = 200, description = "One workflow definition", body = WorkflowResponse),
        (status = 404, description = "Repository, ref or workflow not found", body = crate::error::ErrorResponse),
    ),
)]
pub async fn get_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, workflow_id)): Path<(String, String, String)>,
    Query(query): Query<WorkflowListQuery>,
) -> impl IntoResponse {
    let repo = match repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let (_, workflows) =
        match catalog_for(&state, &repo, &owner, &name, query.r#ref.as_deref()).await {
            Ok(found) => found,
            Err(error) => return error.into_response(),
        };
    let wanted = decode_workflow_id(&workflow_id);
    match workflows.into_iter().find(|workflow| workflow.id == wanted) {
        Some(workflow) => Json(workflow).into_response(),
        None => AppError::not_found(format!("workflow '{wanted}' not found at this commit"))
            .into_response(),
    }
}

/// PUT /api/v1/repos/:owner/:name/workflows/{workflow_id}/enabled
///
/// Switch a workflow on. Idempotent; `expected_version` guards a concurrent
/// change.
#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/workflows/{workflow_id}/enabled",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("workflow_id" = String, Path, description = "Stable workflow id"),
    ),
    request_body(content = WorkflowStateRequest),
    responses(
        (status = 200, description = "The workflow is enabled", body = WorkflowStateResponse),
        (status = 403, description = "Write access denied", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository or workflow not found", body = crate::error::ErrorResponse),
        (status = 409, description = "The state changed; re-read and retry", body = crate::error::ErrorResponse),
    ),
)]
pub async fn enable_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, workflow_id)): Path<(String, String, String)>,
    Json(body): Json<WorkflowStateRequest>,
) -> impl IntoResponse {
    set_enabled(
        state,
        headers,
        owner,
        name,
        workflow_id,
        true,
        body.expected_version,
    )
    .await
}

/// DELETE /api/v1/repos/:owner/:name/workflows/{workflow_id}/enabled
///
/// Switch a workflow off. A disabled workflow does not run, whatever triggers
/// it.
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/workflows/{workflow_id}/enabled",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("workflow_id" = String, Path, description = "Stable workflow id"),
        ("expected_version" = Option<i64>, Query, description = "Version the caller last read; a mismatch is refused"),
    ),
    responses(
        (status = 200, description = "The workflow is disabled", body = WorkflowStateResponse),
        (status = 403, description = "Write access denied", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository or workflow not found", body = crate::error::ErrorResponse),
        (status = 409, description = "The state changed; re-read and retry", body = crate::error::ErrorResponse),
    ),
)]
pub async fn disable_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, workflow_id)): Path<(String, String, String)>,
    Query(query): Query<WorkflowStateQuery>,
) -> impl IntoResponse {
    // DELETE carries no body, so the version a client read travels as a query
    // parameter. Reading it is what makes a concurrent change detectable on
    // this verb too; ignoring it would let a stale DELETE win.
    set_enabled(
        state,
        headers,
        owner,
        name,
        workflow_id,
        false,
        query.expected_version,
    )
    .await
}

/// POST /api/v1/repos/:owner/:name/workflows/{workflow_id}/dispatches
///
/// Run one named workflow on one ref. Returns the pipeline id, which
/// `GET …/pipelines/{id}` and `ifg ci wait` accept.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/workflows/{workflow_id}/dispatches",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("workflow_id" = String, Path, description = "Stable workflow id"),
    ),
    request_body(content = DispatchWorkflowRequest),
    responses(
        (status = 201, description = "Pipeline created", body = WorkflowDispatchResponse),
        (status = 400, description = "Bad ref, undeclared or mistyped input, disabled or not dispatchable", body = crate::error::ErrorResponse),
        (status = 403, description = "Write access denied", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository or workflow not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Concurrency group busy", body = crate::error::ErrorResponse),
    ),
)]
pub async fn dispatch_workflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, workflow_id)): Path<(String, String, String)>,
    Json(body): Json<DispatchWorkflowRequest>,
) -> impl IntoResponse {
    let (repo, actor_id) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    let repo_path = match repo_storage_path(&state, &repo, &owner, &name).await {
        Ok(path) => path,
        Err(error) => return error.into_response(),
    };
    let wanted = decode_workflow_id(&workflow_id);

    let (commit_sha, ref_name) =
        match resolve_dispatch_target(&repo_path, &repo, body.r#ref.as_deref()) {
            Ok(target) => target,
            Err(error) => return error.into_response(),
        };

    // The definition must exist at the commit being run, and must be the kind
    // that can be dispatched.
    let definition = match state.ci_engine.workflow_catalog(&repo_path, &commit_sha) {
        Ok(catalog) => catalog
            .workflows
            .into_iter()
            .find(|workflow| workflow.id == wanted),
        Err(error) => return crate::api::ci::engine_error(error).into_response(),
    };
    let Some(definition) = definition else {
        return AppError::not_found(format!(
            "workflow '{wanted}' not found at commit {commit_sha}"
        ))
        .into_response();
    };
    if let Some(error) = definition.error.as_deref() {
        return AppError::bad_request(format!("workflow '{wanted}' cannot run: {error}"))
            .into_response();
    }
    if definition.manual == rg_core::ci::workflow::ManualTrigger::None {
        return AppError::bad_request(format!(
            "workflow '{wanted}' does not declare workflow_dispatch, so it cannot be run by hand"
        ))
        .into_response();
    }
    if definition.manual == rg_core::ci::workflow::ManualTrigger::Job {
        return AppError::bad_request(format!(
            "workflow '{wanted}' has a manual job, not a manual trigger; push to its branch and release the job with `ci approve`"
        ))
        .into_response();
    }

    // A disabled workflow never runs.
    let state_row = match rg_db::ops::ci_workflow_state_ops::find(&state.db, repo.id, &wanted).await
    {
        Ok(row) => row,
        Err(error) => return AppError::from(error).into_response(),
    };
    if state_row.as_ref().is_some_and(|row| !row.enabled) {
        return AppError::conflict(format!(
            "workflow '{wanted}' is disabled; enable it before dispatching"
        ))
        .into_response();
    }

    // Inputs are checked against the declaration before anything is created:
    // an undeclared or mistyped value is the caller's mistake, not a runtime
    // failure in the job.
    let inputs = match rg_core::ci::workflow_inputs::resolve(&definition.inputs, &body.inputs) {
        Ok(inputs) => inputs
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(),
        Err(error) => return AppError::bad_request(error.to_string()).into_response(),
    };

    let disabled = match rg_db::ops::ci_workflow_state_ops::disabled_ids(&state.db, repo.id).await {
        Ok(ids) => ids.into_iter().collect(),
        Err(error) => return AppError::from(error).into_response(),
    };

    match state
        .ci_engine
        .dispatch_workflow(rg_core::ci::DispatchWorkflowParams {
            db: &state.db,
            repo_path: &repo_path,
            repo_id: repo.id,
            workflow_id: &wanted,
            commit_sha: &commit_sha,
            ref_name: &ref_name,
            inputs,
            disabled,
            triggered_by: Some(actor_id),
            docker_enabled: state.docker_enabled,
            external_runners: state.external_runners,
            allow_host_execution: state.allow_host_execution,
            jwt_secret: Some(&state.jwt_secret),
            external_url: state.external_url.as_deref(),
        })
        .await
    {
        Ok(pipeline_id) => (
            axum::http::StatusCode::CREATED,
            Json(WorkflowDispatchResponse {
                id: pipeline_id,
                status: "pending".into(),
                commit_sha,
                ref_name,
                workflow_id: wanted,
            }),
        )
            .into_response(),
        Err(error) => crate::api::ci::engine_error(error).into_response(),
    }
}

// ── Helpers ──────────────────────────────────────────────────────

/// Percent-decode a path parameter, then treat it as the stable id.
///
/// A workflow id contains `/`, which a client must encode so it stays one path
/// segment. Decoding here means an unencoded id — which the router would have
/// split — is still refused as "not found" rather than silently matching
/// something else.
fn decode_workflow_id(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let raw = raw.as_bytes();
    let mut index = 0;
    while index < raw.len() {
        match raw[index] {
            b'%' if index + 2 < raw.len() => {
                let hex = std::str::from_utf8(&raw[index + 1..index + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        bytes.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        bytes.push(raw[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                bytes.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Resolve a repository's bare git directory, or fail with the reason.
pub(crate) async fn repo_storage_path(
    state: &AppState,
    repo: &rg_db::entities::repository::Model,
    owner: &str,
    name: &str,
) -> Result<std::path::PathBuf, AppError> {
    if let Err(error) = rg_core::platform::validate_repo_path(owner) {
        return Err(AppError::bad_request(error.to_string()));
    }
    if let Err(error) = rg_core::platform::validate_repo_path(name) {
        return Err(AppError::bad_request(error.to_string()));
    }
    let owner_display = crate::api::ci::resolve_repo_storage_owner(state, repo, owner).await?;
    let path = state.repo_root.join(format!("{owner_display}/{name}.git"));
    if !path.exists() {
        return Err(AppError::internal("repository storage is missing"));
    }
    Ok(path)
}

/// Build the enabled-aware list of definitions at a commit.
async fn catalog_for(
    state: &AppState,
    repo: &rg_db::entities::repository::Model,
    owner: &str,
    name: &str,
    git_ref: Option<&str>,
) -> Result<(String, Vec<WorkflowResponse>), AppError> {
    let repo_path = repo_storage_path(state, repo, owner, name).await?;
    let commit_sha = resolve_commit(&repo_path, repo, git_ref)?;
    let catalog = state
        .ci_engine
        .workflow_catalog(&repo_path, &commit_sha)
        .map_err(|error| AppError::bad_request(format!("{error:#}")))?;
    let states = rg_db::ops::ci_workflow_state_ops::list_by_repo(&state.db, repo.id)
        .await
        .map_err(AppError::from)?;
    let by_id: std::collections::HashMap<&str, &rg_db::entities::ci_workflow_state::Model> = states
        .iter()
        .map(|row| (row.workflow_id.as_str(), row))
        .collect();
    let workflows = catalog
        .workflows
        .into_iter()
        .map(|definition| {
            let state_row = by_id.get(definition.id.as_str());
            let enabled = state_row.is_none_or(|row| row.enabled);
            WorkflowResponse {
                can_run: definition.can_run() && enabled,
                id: definition.id,
                path: definition.path,
                name: definition.name,
                format: definition.format.as_str().to_string(),
                triggers: WorkflowTriggersResponse {
                    events: definition.triggers.events,
                    schedules: definition.triggers.schedules,
                    push_branches: definition.triggers.push_branches,
                },
                manual: match definition.manual {
                    rg_core::ci::workflow::ManualTrigger::None => "none",
                    rg_core::ci::workflow::ManualTrigger::Dispatch => "dispatch",
                    rg_core::ci::workflow::ManualTrigger::Job => "job",
                }
                .to_string(),
                inputs: definition
                    .inputs
                    .into_iter()
                    .map(|input| WorkflowInputResponse {
                        name: input.name,
                        kind: input.kind.as_str().to_string(),
                        description: input.description,
                        required: input.required,
                        default: input.default,
                        options: input.options,
                    })
                    .collect(),
                jobs: definition.jobs,
                enabled,
                version: state_row.map_or(0, |row| row.version),
                error: definition.error,
            }
        })
        .collect();
    Ok((commit_sha, workflows))
}

/// Resolve a ref (or the default branch) to a commit SHA.
fn resolve_commit(
    repo_path: &std::path::Path,
    repo: &rg_db::entities::repository::Model,
    git_ref: Option<&str>,
) -> Result<String, AppError> {
    let reference = git_ref
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("refs/heads/{}", repo.default_branch));
    let git = gix::open(repo_path)
        .map_err(|error| AppError::internal(format!("failed to open repository: {error}")))?;
    for candidate in [
        reference.clone(),
        format!("refs/heads/{reference}"),
        format!("refs/tags/{reference}"),
    ] {
        if let Ok(id) = git.rev_parse_single(candidate.as_str()) {
            return Ok(id.to_string());
        }
    }
    Err(AppError::not_found(format!("ref '{reference}' not found")))
}

/// Resolve the ref a dispatch runs on, returning the commit and the full ref
/// name to record on the pipeline.
fn resolve_dispatch_target(
    repo_path: &std::path::Path,
    repo: &rg_db::entities::repository::Model,
    git_ref: Option<&str>,
) -> Result<(String, String), AppError> {
    let raw = git_ref
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| repo.default_branch.clone());
    let commit_sha = resolve_commit(repo_path, repo, Some(&raw))?;
    // A pipeline records a full ref so `only:` filters and `CI_REF` agree; a
    // bare name becomes `refs/heads/<name>` unless it is already a full ref.
    let ref_name = if raw.starts_with("refs/") {
        raw
    } else if resolve_commit(repo_path, repo, Some(&format!("refs/tags/{raw}"))).is_ok()
        && resolve_commit(repo_path, repo, Some(&format!("refs/heads/{raw}"))).is_err()
    {
        format!("refs/tags/{raw}")
    } else {
        format!("refs/heads/{raw}")
    };
    Ok((commit_sha, ref_name))
}

/// Shared enable/disable body: verify the workflow exists, then write.
async fn set_enabled(
    state: AppState,
    headers: HeaderMap,
    owner: String,
    name: String,
    workflow_id: String,
    enabled: bool,
    expected_version: Option<i64>,
) -> axum::response::Response {
    let (repo, actor_id) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    let repo_path = match repo_storage_path(&state, &repo, &owner, &name).await {
        Ok(path) => path,
        Err(error) => return error.into_response(),
    };
    let wanted = decode_workflow_id(&workflow_id);

    // The workflow must exist at the default branch: enabling a path that is
    // not a workflow would store a decision about nothing.
    let commit_sha = match resolve_commit(&repo_path, &repo, None) {
        Ok(sha) => sha,
        Err(error) => return error.into_response(),
    };
    let exists = match state.ci_engine.workflow_catalog(&repo_path, &commit_sha) {
        Ok(catalog) => catalog
            .workflows
            .iter()
            .any(|workflow| workflow.id == wanted),
        Err(error) => return AppError::bad_request(format!("{error:#}")).into_response(),
    };
    if !exists {
        return AppError::not_found(format!(
            "workflow '{wanted}' not found at commit {commit_sha}"
        ))
        .into_response();
    }

    let before = match rg_db::ops::ci_workflow_state_ops::find(&state.db, repo.id, &wanted).await {
        Ok(row) => row,
        Err(error) => return AppError::from(error).into_response(),
    };
    let changed = before.as_ref().is_none_or(|row| row.enabled != enabled);

    match rg_db::ops::ci_workflow_state_ops::set_enabled(
        &state.db,
        repo.id,
        &wanted,
        enabled,
        expected_version,
        Some(actor_id),
    )
    .await
    {
        Ok(row) => Json(WorkflowStateResponse {
            id: wanted,
            enabled: row.enabled,
            version: row.version,
            changed,
        })
        .into_response(),
        Err(error) => {
            match error.downcast_ref::<rg_db::ops::ci_workflow_state_ops::VersionConflict>() {
                Some(conflict) => AppError::coded(
                    axum::http::StatusCode::CONFLICT,
                    "VERSION_CONFLICT",
                    conflict.to_string(),
                )
                .with_details(serde_json::json!({
                    "current_version": conflict.current_version,
                    "current_enabled": conflict.current_enabled,
                }))
                .with_reason(
                    "VERSION_CONFLICT",
                    true,
                    "re-read the workflow and retry with its current version",
                )
                .into_response(),
                None => AppError::from(error).into_response(),
            }
        }
    }
}
