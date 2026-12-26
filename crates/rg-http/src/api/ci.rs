//! REST API handlers for CI/CD pipelines.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::api::ci_feedback;
use crate::api::repo_access;
use crate::error::AppError;
use crate::pagination::{PaginatedResponse, PaginationParams};
use crate::AppState;

// ── Response types ───────────────────────────────────────────────

#[derive(Serialize)]
struct PipelineResponse {
    id: i64,
    repo_id: i64,
    commit_sha: String,
    ref_name: String,
    status: String,
    trigger_type: String,
    /// Stable workflow id this run belongs to, or null. Always serialized so
    /// clients can tell an unfiltered old server from a null attribution.
    workflow_id: Option<String>,
    triggered_by: Option<i64>,
    /// Triggering account login when the server can resolve it. Always
    /// serialized (possibly null) so clients can verify `?user=` filtering.
    triggered_by_username: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    created_at: String,
    /// Current attempt number of this pipeline timeline (1-based).
    attempt: i64,
    /// How the current attempt was produced (`initial`, `pipeline_retry`,
    /// `job_rerun`); null when the pipeline predates attempt history.
    attempt_source: serde_json::Value,
    /// Total attempts recorded for this timeline.
    attempt_count: i64,
}

#[derive(Serialize)]
struct JobResponse {
    id: i64,
    stage_id: i64,
    name: String,
    image: Option<String>,
    script: String,
    when_condition: String,
    if_condition: Option<String>,
    allow_failure: bool,
    timeout_seconds: Option<i64>,
    environment_id: Option<i64>,
    environment_name: Option<String>,
    status: String,
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log: Option<String>,
    /// Present only for failed jobs: bounded tail and error-looking lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_summary: Option<ci_feedback::FailureSummary>,
    started_at: Option<String>,
    finished_at: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TriggerPipelineResponse {
    pub id: i64,
    pub status: String,
    pub commit_sha: String,
    pub ref_name: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct TriggerPipelineRequest {
    ref_name: Option<String>,
}

#[derive(Deserialize)]
pub struct ListPipelinesQuery {
    #[serde(flatten)]
    pagination: PaginationParams,
    status: Option<String>,
    trigger: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// Exact commit SHA; never resolved through a branch name.
    commit: Option<String>,
    /// Exact workflow definition id (repository-stable path).
    workflow: Option<String>,
    /// Triggering username (login).
    user: Option<String>,
    /// Inclusive lower bound on created_at (RFC 3339).
    created_after: Option<String>,
    /// Exclusive upper bound on created_at (RFC 3339).
    created_before: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct GetPipelineQuery {
    /// 1-based attempt number; omitted means the current attempt.
    attempt: Option<i64>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PipelineRunSummary {
    id: i64,
    status: String,
}

/// Recent runs in the target repository for this pull request's current head.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/pipelines",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("number" = i64, Path, description = "Pull request number"),
    ),
    responses(
        (status = 200, description = "Recent runs for the current pull request head", body = [PipelineRunSummary]),
        (status = 404, description = "Pull request or repository not found"),
    ),
)]
pub async fn list_pull_pipelines(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Result<Json<Vec<PipelineRunSummary>>, AppError> {
    let repo = repo_access::require_read(&state, &headers, &owner, &name).await?;
    let pull = rg_db::ops::pull_request_ops::find_by_repo_and_number(&state.db, repo.id, number)
        .await?
        .ok_or_else(|| AppError::not_found("pull request not found"))?;
    let Some(head_sha) = pull.head_sha else {
        return Ok(Json(Vec::new()));
    };
    Ok(Json(runs_for_commit(&state.db, repo.id, &head_sha).await?))
}

/// Recent runs for the commit identified by the release tag.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/{id}/pipelines",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("id" = i64, Path, description = "Release ID"),
    ),
    responses(
        (status = 200, description = "Recent runs for the release tag commit", body = [PipelineRunSummary]),
        (status = 404, description = "Release or repository not found"),
    ),
)]
pub async fn list_release_pipelines(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Result<Json<Vec<PipelineRunSummary>>, AppError> {
    let repo = repo_access::require_read(&state, &headers, &owner, &name).await?;
    let release = rg_core::release::service::get_release(&state.db, repo.id, id).await?;
    if release.is_draft {
        return Ok(Json(Vec::new()));
    }
    let namespace = rg_core::repo::service::repo_namespace(&state.db, &repo).await?;
    let path = state
        .repo_root
        .join(namespace)
        .join(format!("{}.git", repo.name));
    let sha = crate::api::repo_content::run_blocking(move || {
        rg_git::ops::try_rev_parse(&path, &format!("refs/tags/{}^{{commit}}", release.tag_name))
            .map_err(rg_core::error::CoreError::internal)
    })
    .await?;
    match sha {
        Some(sha) => Ok(Json(runs_for_commit(&state.db, repo.id, &sha).await?)),
        None => Ok(Json(Vec::new())),
    }
}

async fn runs_for_commit(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    sha: &str,
) -> Result<Vec<PipelineRunSummary>, AppError> {
    let runs = rg_db::ops::pipeline_ops::list_by_repo_and_commit(db, repo_id, sha, 10).await?;
    Ok(runs
        .into_iter()
        .map(|run| PipelineRunSummary {
            id: run.id,
            status: run.status,
        })
        .collect())
}

// ── Handlers ─────────────────────────────────────────────────────

fn trimmed(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
/// GET /api/v1/repos/:owner/:name/pipelines
/// List pipelines for a repository with optional filters.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pipelines",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("status" = Option<String>, Query, description = "Pipeline status"),
        ("trigger" = Option<String>, Query, description = "Pipeline trigger type"),
        ("ref" = Option<String>, Query, description = "Branch name or full Git ref"),
        ("commit" = Option<String>, Query, description = "Exact commit SHA (no branch resolution)"),
        ("workflow" = Option<String>, Query, description = "Exact workflow definition id (repository-relative path)"),
        ("user" = Option<String>, Query, description = "Triggering username (login)"),
        ("created_after" = Option<String>, Query, description = "Inclusive lower bound on created_at (RFC 3339)"),
        ("created_before" = Option<String>, Query, description = "Exclusive upper bound on created_at (RFC 3339)"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_pipelines(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(params): Query<ListPipelinesQuery>,
) -> impl IntoResponse {
    let pagination = params.pagination.clamp();
    let limit = pagination.limit();
    let offset = (pagination.page - 1).saturating_mul(limit);

    let repo = match repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    let status = trimmed(&params.status);
    let trigger = trimmed(&params.trigger);
    let reference = trimmed(&params.reference);
    let commit = trimmed(&params.commit);
    let workflow = trimmed(&params.workflow);
    let user = trimmed(&params.user);
    let created_after_raw = trimmed(&params.created_after);
    let created_before_raw = trimmed(&params.created_before);
    let created_after = match created_after_raw.as_deref() {
        Some(raw) => match chrono::DateTime::parse_from_rfc3339(raw) {
            Ok(value) => Some(value.with_timezone(&chrono::Utc)),
            Err(_) => {
                return AppError::bad_request("created_after must be an RFC 3339 timestamp")
                    .into_response()
            }
        },
        None => None,
    };
    let created_before = match created_before_raw.as_deref() {
        Some(raw) => match chrono::DateTime::parse_from_rfc3339(raw) {
            Ok(value) => Some(value.with_timezone(&chrono::Utc)),
            Err(_) => {
                return AppError::bad_request("created_before must be an RFC 3339 timestamp")
                    .into_response()
            }
        },
        None => None,
    };

    let mut applied: Vec<&str> = Vec::new();
    if status.is_some() {
        applied.push("status");
    }
    if trigger.is_some() {
        applied.push("trigger");
    }
    if reference.is_some() {
        applied.push("ref");
    }
    if commit.is_some() {
        applied.push("commit");
    }
    if workflow.is_some() {
        applied.push("workflow");
    }
    if user.is_some() {
        applied.push("user");
    }
    if created_after.is_some() {
        applied.push("created_after");
    }
    if created_before.is_some() {
        applied.push("created_before");
    }

    // An unknown username matches no run; do not silently drop the filter.
    let triggered_by = match user.as_deref() {
        Some(username) => match rg_db::ops::user_ops::find_by_username(&state.db, username).await {
            Ok(Some(found)) => Some(found.id),
            Ok(None) => {
                let body = serde_json::json!({
                    "data": Vec::<serde_json::Value>::new(),
                    "pagination": crate::pagination::PaginationMeta::from_params(&pagination, 0),
                    "applied_filters": applied,
                });
                return (StatusCode::OK, Json(body)).into_response();
            }
            Err(error) => return AppError::from(error).into_response(),
        },
        None => None,
    };

    let filters = rg_db::ops::pipeline_ops::PipelineListFilters {
        status: status.as_deref(),
        trigger: trigger.as_deref(),
        reference: reference.as_deref(),
        commit: commit.as_deref(),
        workflow: workflow.as_deref(),
        triggered_by,
        created_after,
        created_before,
    };
    match rg_db::ops::pipeline_ops::list_pipelines_by_repo_paginated(
        &state.db, repo.id, filters, offset, limit,
    )
    .await
    {
        Ok((pipelines, total)) => {
            let ids: Vec<i64> = pipelines
                .iter()
                .filter_map(|pipeline| pipeline.triggered_by)
                .collect();
            let usernames = lookup_usernames(&state, ids).await;
            let resp: Vec<PipelineResponse> = pipelines
                .iter()
                .map(|p| pipeline_response(p, usernames.get(&p.triggered_by.unwrap_or(0)).cloned()))
                .collect();
            if applied.is_empty() {
                Json(PaginatedResponse::new(resp, &pagination, total)).into_response()
            } else {
                Json(serde_json::json!({
                    "data": resp,
                    "pagination": crate::pagination::PaginationMeta::from_params(&pagination, total),
                    "applied_filters": applied,
                }))
                .into_response()
            }
        }
        Err(e) => {
            tracing::error!(%e, "handler error");
            AppError::from(e).into_response()
        }
    }
}

/// Resolve distinct triggering account ids to usernames for list/detail
/// responses. Lookup failures leave the login null; they never hide rows.
async fn lookup_usernames(
    state: &AppState,
    ids: Vec<i64>,
) -> std::collections::HashMap<i64, String> {
    let mut map = std::collections::HashMap::new();
    for id in ids {
        if map.contains_key(&id) {
            continue;
        }
        if let Ok(Some(user)) = rg_db::ops::user_ops::find_by_id(&state.db, id).await {
            map.insert(id, user.username);
        }
    }
    map
}

/// Map a pipeline row to the list/detail wire shape, including attempt
/// metadata and the resolved triggering username when known.
fn pipeline_response(
    pipeline: &rg_db::entities::pipeline::Model,
    triggered_by_username: Option<String>,
) -> PipelineResponse {
    let attempt = crate::api::ci_attempts::current_attempt(pipeline);
    PipelineResponse {
        id: pipeline.id,
        repo_id: pipeline.repo_id,
        commit_sha: pipeline.commit_sha.clone(),
        ref_name: pipeline.ref_name.clone(),
        status: pipeline.status.clone(),
        trigger_type: pipeline.trigger_type.clone(),
        workflow_id: pipeline.workflow_id.clone(),
        triggered_by: pipeline.triggered_by,
        triggered_by_username,
        started_at: pipeline.started_at.map(|t| t.to_string()),
        finished_at: pipeline.finished_at.map(|t| t.to_string()),
        created_at: pipeline.created_at.to_string(),
        attempt,
        attempt_source: crate::api::ci_attempts::current_source(pipeline),
        attempt_count: attempt,
    }
}

/// GET /api/v1/repos/:owner/:name/pipelines/:id
/// Get pipeline detail with stages and jobs. An explicit `?attempt=N` returns
/// the frozen snapshot of that attempt instead of the current row.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pipelines/{id}",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
        ("attempt" = Option<i64>, Query, description = "1-based attempt number; omit for the current attempt"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "Pipeline or attempt not found", body = serde_json::Value),
    ),
)]
pub async fn get_pipeline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
    Query(query): Query<GetPipelineQuery>,
) -> impl IntoResponse {
    let repo = match repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    let pipeline = match rg_db::ops::pipeline_ops::get_pipeline(&state.db, id).await {
        Ok(Some(p)) => p,
        Ok(None) => return AppError::not_found("pipeline not found").into_response(),
        Err(e) => {
            tracing::error!(%e, "handler error");
            return AppError::from(e).into_response();
        }
    };
    if pipeline.repo_id != repo.id {
        return AppError::not_found("pipeline not found").into_response();
    }

    let result = match query.attempt {
        Some(attempt) => {
            crate::api::ci_attempts::detail_for_attempt(&state, &pipeline, attempt).await
        }
        None => crate::api::ci_attempts::current_detail(&state, &pipeline, false).await,
    };
    match result {
        Ok(mut value) => {
            if state.ci_engine.supports_retry_debug() {
                value["capabilities"] = serde_json::json!({"retry_debug_v1": true});
            }
            Json(value).into_response()
        }
        Err(error) => error.into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/pipelines/:id/jobs/:job_id
/// Get job detail with log.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
        ("job_id" = i64, Path, description = "job_id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, pipeline_id, job_id)): Path<(String, String, i64, i64)>,
) -> impl IntoResponse {
    let repo = match repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    let pipeline = match rg_db::ops::pipeline_ops::get_pipeline(&state.db, pipeline_id).await {
        Ok(Some(p)) if p.repo_id == repo.id => p,
        Ok(Some(_)) | Ok(None) => return AppError::not_found("pipeline not found").into_response(),
        Err(e) => {
            tracing::error!(%e, "handler error");
            return AppError::from(e).into_response();
        }
    };

    match rg_db::ops::pipeline_ops::get_job(&state.db, job_id).await {
        Ok(Some(j)) => {
            if !job_belongs_to_pipeline(&state, pipeline.id, j.stage_id).await {
                return AppError::not_found("job not found").into_response();
            }
            Json(JobResponse {
                id: j.id,
                stage_id: j.stage_id,
                name: j.name,
                image: j.image,
                script: j.script,
                when_condition: j.when_condition,
                if_condition: j.if_condition,
                allow_failure: j.allow_failure,
                timeout_seconds: j.timeout_seconds,
                environment_id: j.environment_id,
                environment_name: j.environment_name,
                failure_summary: ci_feedback::summary_for_job(
                    &j.status,
                    j.exit_code,
                    j.log.as_deref(),
                ),
                status: j.status,
                exit_code: j.exit_code,
                log: j.log,
                started_at: j.started_at.map(|t| t.to_string()),
                finished_at: j.finished_at.map(|t| t.to_string()),
            })
            .into_response()
        }
        Ok(None) => AppError::not_found("job not found").into_response(),
        Err(e) => {
            tracing::error!(%e, "handler error");
            AppError::from(e).into_response()
        }
    }
}

/// POST /api/v1/repos/:owner/:name/pipelines/:id/jobs/:job_id/play
/// Release a manual job and resume its persisted pipeline.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}/play",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "pipeline id"),
        ("job_id" = i64, Path, description = "manual job id"),
    ),
    responses(
        (status = 200, description = "Manual job released", body = serde_json::Value),
        (status = 400, description = "Job is not awaiting manual action", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn play_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, pipeline_id, job_id)): Path<(String, String, i64, i64)>,
) -> impl IntoResponse {
    let (repo, _) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    let pipeline = match rg_db::ops::pipeline_ops::get_pipeline(&state.db, pipeline_id).await {
        Ok(Some(pipeline)) if pipeline.repo_id == repo.id => pipeline,
        Ok(Some(_)) | Ok(None) => return AppError::not_found("pipeline not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    let job = match rg_db::ops::pipeline_ops::get_job(&state.db, job_id).await {
        Ok(Some(job)) if job_belongs_to_pipeline(&state, pipeline_id, job.stage_id).await => job,
        Ok(Some(_)) | Ok(None) => return AppError::not_found("job not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    if pipeline.status != "manual" || job.status != "manual" || job.when_condition != "manual" {
        return AppError::bad_request("job is not awaiting manual action").into_response();
    }
    let released = match rg_db::ops::pipeline_ops::play_manual_job(&state.db, job.id).await {
        Ok(released) => released,
        Err(error) => return AppError::from(error).into_response(),
    };
    if !released {
        return AppError::bad_request("manual job was already released").into_response();
    }
    if let Err(error) =
        rg_db::ops::pipeline_ops::resume_pipeline_chain(&state.db, pipeline_id, job.stage_id).await
    {
        return AppError::from(error).into_response();
    }

    let owner_display = match resolve_repo_storage_owner(&state, &repo, &owner).await {
        Ok(owner) => owner,
        Err(error) => return error.into_response(),
    };
    let repo_path = state
        .repo_root
        .join(format!("{}/{}.git", owner_display, name));
    if !repo_path.exists() {
        return missing_repo_storage(&repo).into_response();
    }
    if let Err(error) = state
        .ci_engine
        .resume_pipeline(rg_core::ci::ResumePipelineParams {
            db: &state.db,
            repo_path: &repo_path,
            repo_id: repo.id,
            pipeline_id,
            docker_enabled: state.docker_enabled,
            external_runners: state.external_runners,
            allow_host_execution: state.allow_host_execution,
            jwt_secret: Some(&state.jwt_secret),
            external_url: state.external_url.as_deref(),
        })
        .await
    {
        return engine_error(error).into_response();
    }

    Json(serde_json::json!({
        "id": job_id,
        "pipeline_id": pipeline_id,
        "status": "pending"
    }))
    .into_response()
}

/// POST /api/v1/repos/:owner/:name/pipelines
/// Manually trigger a pipeline.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pipelines",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = TriggerPipelineRequest),
    responses(
        (status = 201, description = "Created", body = TriggerPipelineResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Conflict", body = crate::error::ErrorResponse),
        (status = 415, description = "Expected application/json content type"),
        (status = 422, description = "Malformed request fields"),
    ),
)]
pub async fn trigger_pipeline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<TriggerPipelineRequest>,
) -> impl IntoResponse {
    let (repo, actor_id) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(e) => return e.into_response(),
    };

    let owner_display = match resolve_repo_storage_owner(&state, &repo, &owner).await {
        Ok(owner) => owner,
        Err(e) => return e.into_response(),
    };

    let repo_path = {
        // H-02: Validate owner/name before constructing repository path
        if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
            return AppError::bad_request(e.to_string()).into_response();
        }
        if let Err(e) = rg_core::platform::validate_repo_path(&name) {
            return AppError::bad_request(e.to_string()).into_response();
        }
        state
            .repo_root
            .join(format!("{}/{}.git", owner_display, name))
    };
    if !repo_path.exists() {
        return missing_repo_storage(&repo).into_response();
    }

    // Resolve HEAD commit SHA
    let ref_name = body
        .ref_name
        .unwrap_or_else(|| format!("refs/heads/{}", repo.default_branch));
    let commit_sha = match resolve_commit_sha(&repo_path, &ref_name) {
        Some(sha) => sha,
        None => return AppError::bad_request("cannot resolve commit SHA for ref").into_response(),
    };

    // Check if CI config exists
    if !state.ci_engine.has_ci_config(&repo_path, &commit_sha) {
        return AppError::bad_request("no .ironforge-ci.yml found").into_response();
    }

    match state
        .ci_engine
        .trigger_pipeline(rg_core::ci::TriggerPipelineParams {
            db: &state.db,
            repo_path: &repo_path,
            repo_id: repo.id,
            commit_sha: &commit_sha,
            ref_name: &ref_name,
            trigger_type: "manual",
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
            StatusCode::CREATED,
            Json(TriggerPipelineResponse {
                id: pipeline_id,
                status: "pending".into(),
                commit_sha,
                ref_name,
            }),
        )
            .into_response(),
        Err(e) => engine_error(e).into_response(),
    }
}

/// POST /api/v1/repos/:owner/:name/pipelines/:id/retry
/// Retry a failed pipeline.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pipelines/{id}/retry",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn retry_pipeline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<(String, String, i64)>,
) -> impl IntoResponse {
    retry_pipeline_with_mode(state, headers, target, false).await
}

/// Request a diagnostic retry without falling back to the normal retry route.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pipelines/{id}/retry-debug",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "pipeline id"),
    ),
    responses(
        (status = 201, description = "Diagnostic retry created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Pipeline not found", body = serde_json::Value),
    ),
)]
pub async fn retry_pipeline_debug(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<(String, String, i64)>,
) -> impl IntoResponse {
    retry_pipeline_with_mode(state, headers, target, true).await
}

fn with_retry_mode(mut value: serde_json::Value, debug: bool) -> serde_json::Value {
    if debug {
        value["debug"] = serde_json::Value::Bool(true);
    }
    value
}

async fn retry_pipeline_with_mode(
    state: AppState,
    headers: HeaderMap,
    (owner, name, id): (String, String, i64),
    debug: bool,
) -> Response {
    let (repo, actor_id) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(e) => return e.into_response(),
    };
    if debug && !state.ci_engine.supports_retry_debug() {
        return AppError::bad_request("CI engine does not support diagnostic retries")
            .into_response();
    }

    let pipeline = match rg_db::ops::pipeline_ops::get_pipeline(&state.db, id).await {
        Ok(Some(p)) => p,
        Ok(None) => return AppError::not_found("pipeline not found").into_response(),
        Err(e) => {
            return {
                tracing::error!(%e, "handler error");
                AppError::from(e).into_response()
            };
        }
    };
    if pipeline.repo_id != repo.id {
        return AppError::not_found("pipeline not found").into_response();
    }

    let owner_display = match resolve_repo_storage_owner(&state, &repo, &owner).await {
        Ok(owner) => owner,
        Err(e) => return e.into_response(),
    };

    let repo_path = {
        // H-02: Validate owner/name before constructing repository path
        if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
            return AppError::bad_request(e.to_string()).into_response();
        }
        if let Err(e) = rg_core::platform::validate_repo_path(&name) {
            return AppError::bad_request(e.to_string()).into_response();
        }
        state
            .repo_root
            .join(format!("{}/{}.git", owner_display, name))
    };
    if !repo_path.exists() {
        return missing_repo_storage(&repo).into_response();
    }

    let (attempt_history, frozen_attempt) =
        match crate::api::ci_attempts::history_with_current_snapshot(&state, &pipeline).await {
            Ok(value) => value,
            Err(error) => return error.into_response(),
        };
    let attempt_source = with_retry_mode(
        serde_json::json!({
            "kind": "pipeline_retry",
            "from_pipeline_id": id,
            "from_attempt": frozen_attempt,
        }),
        debug,
    )
    .to_string();
    match state
        .ci_engine
        .trigger_retry(
            rg_core::ci::TriggerPipelineParams {
                db: &state.db,
                repo_path: &repo_path,
                repo_id: pipeline.repo_id,
                commit_sha: &pipeline.commit_sha,
                ref_name: &pipeline.ref_name,
                trigger_type: &pipeline.trigger_type,
                triggered_by: Some(actor_id),
                docker_enabled: state.docker_enabled,
                external_runners: state.external_runners,
                allow_host_execution: state.allow_host_execution,
                jwt_secret: Some(&state.jwt_secret),
                external_url: state.external_url.as_deref(),
            },
            rg_core::ci::PipelineRetry {
                workflow_id: pipeline.workflow_id.as_deref(),
                attempt_history_json: &attempt_history,
                attempt_source_json: &attempt_source,
            },
        )
        .await
    {
        Ok(new_id) => (
            StatusCode::CREATED,
            Json(with_retry_mode(
                serde_json::json!({
                    "id": new_id,
                    "status": "pending",
                    "original_pipeline_id": id,
                }),
                debug,
            )),
        )
            .into_response(),
        Err(e) => engine_error(e).into_response(),
    }
}

/// POST /api/v1/repos/:owner/:name/pipelines/:id/cancel
/// Cancel a running pipeline.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pipelines/{id}/cancel",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn cancel_pipeline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let (repo, _) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(e) => return e.into_response(),
    };

    let pipeline = match rg_db::ops::pipeline_ops::get_pipeline(&state.db, id).await {
        Ok(Some(p)) => p,
        Ok(None) => return AppError::not_found("pipeline not found").into_response(),
        Err(e) => {
            return {
                tracing::error!(%e, "handler error");
                AppError::from(e).into_response()
            };
        }
    };
    if pipeline.repo_id != repo.id {
        return AppError::not_found("pipeline not found").into_response();
    }

    match rg_db::ops::pipeline_ops::cancel_pipeline_chain(&state.db, id).await {
        Ok(true) => {
            if let Err(error) =
                rg_core::ci::record_pipeline_completed(&state.db, id, "canceled").await
            {
                tracing::warn!(%error, pipeline_id = id, "failed to record pipeline.completed event");
            }
            Json(serde_json::json!({"id": id, "status": "canceled"})).into_response()
        }
        Ok(false) => AppError::bad_request("pipeline is not active").into_response(),
        Err(error) => {
            tracing::error!(%error, "failed to cancel pipeline");
            AppError::from(error).into_response()
        }
    }
}

/// POST /api/v1/repos/:owner/:name/pipelines/:pipeline_id/jobs/:job_id/rerun
/// Rerun a single failed/errored/canceled job within a pipeline.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/rerun",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("pipeline_id" = i64, Path, description = "pipeline id"),
        ("job_id" = i64, Path, description = "job id"),
    ),
    responses(
        (status = 200, description = "Job rerun triggered", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
    ),
)]
pub async fn rerun_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<(String, String, i64, i64)>,
) -> impl IntoResponse {
    rerun_job_with_mode(state, headers, target, false).await
}

/// Rerun one failed job in a diagnostic attempt.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/rerun-debug",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("pipeline_id" = i64, Path, description = "pipeline id"),
        ("job_id" = i64, Path, description = "job id"),
    ),
    responses(
        (status = 200, description = "Diagnostic job rerun queued", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Pipeline or job not found", body = serde_json::Value),
    ),
)]
pub async fn rerun_job_debug(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<(String, String, i64, i64)>,
) -> impl IntoResponse {
    rerun_job_with_mode(state, headers, target, true).await
}

async fn rerun_job_with_mode(
    state: AppState,
    headers: HeaderMap,
    (owner, name, pipeline_id, job_id): (String, String, i64, i64),
    debug: bool,
) -> Response {
    let (repo, _) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(e) => return e.into_response(),
    };
    if debug && !state.ci_engine.supports_retry_debug() {
        return AppError::bad_request("CI engine does not support diagnostic retries")
            .into_response();
    }

    // Verify pipeline belongs to this repo
    let pipeline = match rg_db::ops::pipeline_ops::get_pipeline(&state.db, pipeline_id).await {
        Ok(Some(p)) => p,
        Ok(None) => return AppError::not_found("pipeline not found").into_response(),
        Err(e) => return AppError::from(e).into_response(),
    };
    if pipeline.repo_id != repo.id {
        return AppError::not_found("pipeline not found").into_response();
    }

    // Verify job belongs to this pipeline (via stage)
    let job = match rg_db::ops::pipeline_ops::get_job(&state.db, job_id).await {
        Ok(Some(j)) => j,
        Ok(None) => return AppError::not_found("job not found").into_response(),
        Err(e) => return AppError::from(e).into_response(),
    };
    if !job_belongs_to_pipeline(&state, pipeline_id, job.stage_id).await {
        return AppError::not_found("job not found").into_response();
    }

    if !matches!(
        job.status.as_str(),
        "error" | "failure" | "failed" | "canceled"
    ) {
        return AppError::bad_request(format!(
            "job is not in a failed/error/canceled state (current: {})",
            job.status
        ))
        .into_response();
    }

    let repo_path = if state.external_runners {
        None
    } else {
        let owner_display = match resolve_repo_storage_owner(&state, &repo, &owner).await {
            Ok(owner) => owner,
            Err(error) => return error.into_response(),
        };
        let path = state.repo_root.join(format!("{owner_display}/{name}.git"));
        if !path.exists() {
            return missing_repo_storage(&repo).into_response();
        }
        Some(path)
    };

    // Freeze the attempt that is about to be replaced before mutating the
    // job. The metadata travels in the rerun transaction, so a refused rerun
    // leaves the history untouched.
    let (attempt_history, _frozen_attempt) =
        match crate::api::ci_attempts::history_with_current_snapshot(&state, &pipeline).await {
            Ok(value) => value,
            Err(error) => return error.into_response(),
        };
    let attempt_source = with_retry_mode(
        serde_json::json!({
            "kind": "job_rerun",
            "job_id": job.id,
            "job_name": job.name,
            "pipeline_id": pipeline_id,
        }),
        debug,
    )
    .to_string();

    // Attempt to rerun the failed job
    match rg_db::ops::pipeline_ops::rerun_failed_job_recorded(
        &state.db,
        job_id,
        pipeline.attempt_history_json.as_deref(),
        Some(&attempt_history),
        Some(&attempt_source),
    )
    .await
    {
        Ok(()) => {
            if let Some(repo_path) = repo_path.as_deref() {
                if let Err(error) = state
                    .ci_engine
                    .resume_pipeline(rg_core::ci::ResumePipelineParams {
                        db: &state.db,
                        repo_path,
                        repo_id: repo.id,
                        pipeline_id,
                        docker_enabled: state.docker_enabled,
                        external_runners: state.external_runners,
                        allow_host_execution: state.allow_host_execution,
                        jwt_secret: Some(&state.jwt_secret),
                        external_url: state.external_url.as_deref(),
                    })
                    .await
                {
                    return engine_error(error).into_response();
                }
            }
            tracing::info!(pipeline_id, job_id, "job rerun triggered by user");
            Json(with_retry_mode(
                serde_json::json!({
                    "job_id": job_id,
                    "pipeline_id": pipeline_id,
                    "status": "pending",
                    "message": "job queued for rerun"
                }),
                debug,
            ))
            .into_response()
        }
        // A refusal by state (job not failed, an earlier stage did not
        // succeed) is the caller's mistake, not a storage failure.
        Err(e)
            if e.downcast_ref::<rg_db::ops::pipeline_ops::RerunRefused>()
                .is_some() =>
        {
            AppError::bad_request(e.to_string()).into_response()
        }
        Err(e) => {
            tracing::error!(%e, job_id, "failed to rerun job");
            AppError::from(e).into_response()
        }
    }
}

/// DELETE /api/v1/repos/:owner/:name/pipelines/:id
/// Delete a finished pipeline together with its stages, jobs, approvals and
/// artifacts. Active pipelines are refused until canceled; repository write
/// access is required. This differs from `ci artifact delete`, which removes
/// one artifact and keeps the run and its history.
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pipelines/{id}",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("id" = i64, Path, description = "Pipeline id"),
    ),
    responses(
        (status = 200, description = "Pipeline deleted", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Write access denied", body = crate::error::ErrorResponse),
        (status = 404, description = "Pipeline not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Pipeline is still active", body = crate::error::ErrorResponse),
    ),
)]
pub async fn delete_pipeline(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let (repo, actor_id) = match repo_access::require_write(&state, &headers, &owner, &name).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    let pipeline = match rg_db::ops::pipeline_ops::get_pipeline(&state.db, id).await {
        Ok(Some(pipeline)) if pipeline.repo_id == repo.id => pipeline,
        Ok(Some(_)) | Ok(None) => return AppError::not_found("pipeline not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    if matches!(
        pipeline.status.as_str(),
        "pending" | "running" | "manual" | "waiting_approval"
    ) {
        return AppError::conflict(format!(
            "pipeline {id} is still active (status: {}); cancel it before deleting",
            pipeline.status
        ))
        .into_response();
    }
    let artifacts = match rg_db::ops::artifact_ops::list_all_by_pipeline(&state.db, id).await {
        Ok(artifacts) => artifacts,
        Err(error) => return AppError::from(error).into_response(),
    };
    for artifact in &artifacts {
        if let Err(error) =
            crate::api::artifacts::delete_artifact_blob(&state, &artifact.file_path).await
        {
            tracing::error!(artifact_id = artifact.id, pipeline_id = id, %error, "failed to delete artifact blob for pipeline delete");
            return AppError::internal(error).into_response();
        }
    }
    match rg_db::ops::pipeline_ops::delete_pipeline_cascade(&state.db, id).await {
        Ok(artifacts_deleted) => {
            crate::api::audit::record_write(
                &state.db,
                actor_id,
                "ci.pipeline.delete",
                "pipeline",
                Some(id),
                &format!("{owner}/{name}#{id}"),
                &headers,
                serde_json::json!({
                    "pipeline_id": id,
                    "status": pipeline.status,
                    "commit_sha": pipeline.commit_sha,
                    "ref_name": pipeline.ref_name,
                    "artifacts_deleted": artifacts_deleted,
                }),
            )
            .await;
            Json(serde_json::json!({
                "id": id,
                "deleted": true,
                "artifacts_deleted": artifacts_deleted,
            }))
            .into_response()
        }
        Err(error) => {
            tracing::error!(%error, pipeline_id = id, "failed to delete pipeline rows");
            AppError::from(error).into_response()
        }
    }
}

// ── Helpers ──────────────────────────────────────────────────────

/// Map an error from the CI engine (`CiTrigger` returns `anyhow`) to an HTTP
/// error. A `CoreError` the engine raised on purpose (invalid CI config,
/// concurrency conflict) is recovered from the `anyhow` wrapper so the caller
/// sees 400/409; anything else is an internal failure.
pub(crate) fn engine_error(error: anyhow::Error) -> AppError {
    match error.downcast::<rg_core::error::CoreError>() {
        Ok(core) => AppError::from(core),
        Err(other) => AppError::from(other),
    }
}

/// The repository row exists but its git directory does not: nothing the
/// caller did, so this is a server fault (500), not a missing resource.
fn missing_repo_storage(repo: &rg_db::entities::repository::Model) -> AppError {
    tracing::error!(
        repo_id = repo.id,
        "repository exists in the database but its git directory is missing"
    );
    AppError::internal("repository storage is missing")
}

// Repo resolution + read/write authorization is centralized in
// [`crate::api::repo_access`] (`require_read` / `require_write`).

pub(crate) async fn resolve_repo_storage_owner(
    state: &AppState,
    repo: &rg_db::entities::repository::Model,
    route_owner: &str,
) -> Result<String, AppError> {
    if repo.org_id.is_some() {
        return Ok(route_owner.to_string());
    }

    rg_db::ops::user_ops::find_by_id(&state.db, repo.owner_id)
        .await
        .map_err(AppError::from)?
        .map(|user| user.username)
        .ok_or_else(|| AppError::internal("repository owner not found"))
}

pub(crate) async fn job_belongs_to_pipeline(
    state: &AppState,
    pipeline_id: i64,
    stage_id: i64,
) -> bool {
    match rg_db::ops::pipeline_ops::list_stages_by_pipeline(&state.db, pipeline_id).await {
        Ok(stages) => stages.iter().any(|stage| stage.id == stage_id),
        Err(e) => {
            tracing::error!(%e, pipeline_id, stage_id, "failed to verify job pipeline ownership");
            false
        }
    }
}

fn resolve_commit_sha(repo_path: &std::path::Path, ref_name: &str) -> Option<String> {
    let repo = gix::open(repo_path).ok()?;

    // Try to parse the ref directly
    let ref_name_normalized = if ref_name.starts_with("refs/") {
        ref_name.to_string()
    } else {
        format!("refs/heads/{}", ref_name)
    };

    match repo.rev_parse_single(ref_name_normalized.as_str()) {
        Ok(id) => Some(id.to_string()),
        Err(_) => {
            // Try without refs/heads/ prefix
            let short = ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name);
            repo.rev_parse_single(short).ok().map(|id| id.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rg_core::error::CoreError;

    #[test]
    fn engine_errors_keep_their_http_class_across_the_anyhow_boundary() {
        // The CI engine returns `anyhow`; a deliberate CoreError inside it must
        // come back as 400/409 rather than an opaque 500.
        let invalid = anyhow::Error::new(CoreError::invalid_input("bad ci file"));
        assert!(matches!(engine_error(invalid), AppError::BadRequest(m) if m == "bad ci file"));

        let conflict =
            anyhow::Error::new(CoreError::conflict("group busy")).context("while triggering");
        assert!(matches!(engine_error(conflict), AppError::Conflict(m) if m == "group busy"));

        let internal = anyhow::anyhow!("disk exploded at /var/lib/ironforge");
        assert!(matches!(engine_error(internal), AppError::InternalError(_)));
    }
}
