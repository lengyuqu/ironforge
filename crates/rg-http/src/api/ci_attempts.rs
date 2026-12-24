//! Pipeline attempt history: snapshots, lookup and artifact attribution.
//!
//! Every whole-run retry and every single-job rerun freezes the attempt it is
//! about to replace. The frozen snapshot carries the same pipeline/stages/jobs
//! shape as `GET …/pipelines/{id}`, plus the artifact rows that belonged to
//! that attempt and the source that produced the next attempt. Attempt numbers
//! are 1-based and monotonic per pipeline timeline; the live pipeline is
//! always the last attempt.
//!
//! Pipelines that predate the feature have no history and no source: only
//! attempt 1 (the current row) is viewable, and its source is reported as
//! `null` (unknown) rather than guessed from commit/ref/user.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::api::ci_feedback;
use crate::error::AppError;
use crate::AppState;

/// Parse the stored attempt history. Corrupt or absent JSON is treated as an
/// empty history rather than mixed into current data.
pub(crate) fn history(pipeline: &rg_db::entities::pipeline::Model) -> Vec<Value> {
    pipeline
        .attempt_history_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

pub(crate) fn current_attempt(pipeline: &rg_db::entities::pipeline::Model) -> i64 {
    history(pipeline).len() as i64 + 1
}

pub(crate) fn current_source(pipeline: &rg_db::entities::pipeline::Model) -> Value {
    pipeline
        .attempt_source_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or(Value::Null)
}

fn artifact_json(artifact: &rg_db::entities::artifact::Model) -> Value {
    json!({
        "id": artifact.id,
        "job_id": artifact.job_id,
        "name": artifact.name,
        "file_path": artifact.file_path,
        "size": artifact.size,
        "created_at": artifact.created_at.to_string(),
        "expires_at": artifact.expires_at.map(|t| t.to_string()),
    })
}

/// Build the pipeline detail core (matching `GET …/pipelines/{id}`) for a
/// pipeline row, without attempt metadata injected yet.
async fn detail_core(
    state: &AppState,
    pipeline: &rg_db::entities::pipeline::Model,
) -> Result<Value, AppError> {
    let stages = rg_db::ops::pipeline_ops::list_stages_by_pipeline(&state.db, pipeline.id)
        .await
        .map_err(AppError::from)?;
    let mut stage_values = Vec::with_capacity(stages.len());
    for stage in stages {
        let jobs = rg_db::ops::pipeline_ops::list_jobs_by_stage(&state.db, stage.id)
            .await
            .map_err(AppError::from)?;
        let job_values: Vec<Value> = jobs
            .into_iter()
            .map(|job| {
                let mut value = json!({
                    "id": job.id,
                    "stage_id": job.stage_id,
                    "name": job.name,
                    "image": job.image,
                    "script": job.script,
                    "when_condition": job.when_condition,
                    "if_condition": job.if_condition,
                    "allow_failure": job.allow_failure,
                    "timeout_seconds": job.timeout_seconds,
                    "environment_id": job.environment_id,
                    "environment_name": job.environment_name,
                    "status": job.status,
                    "exit_code": job.exit_code,
                    "started_at": job.started_at.map(|t| t.to_string()),
                    "finished_at": job.finished_at.map(|t| t.to_string()),
                });
                if let Some(log) = job.log {
                    value["log"] = Value::String(log);
                }
                if let Some(summary) = ci_feedback::summary_for_job(
                    &job.status,
                    job.exit_code,
                    value.get("log").and_then(Value::as_str),
                ) {
                    value["failure_summary"] = serde_json::to_value(summary).unwrap_or(Value::Null);
                }
                value
            })
            .collect();
        stage_values.push(json!({
            "stage": {
                "id": stage.id,
                "pipeline_id": stage.pipeline_id,
                "name": stage.name,
                "stage_order": stage.stage_order,
                "status": stage.status,
                "started_at": stage.started_at.map(|t| t.to_string()),
                "finished_at": stage.finished_at.map(|t| t.to_string()),
            },
            "jobs": job_values,
        }));
    }
    let username = match pipeline.triggered_by {
        Some(id) => rg_db::ops::user_ops::find_by_id(&state.db, id)
            .await
            .ok()
            .flatten()
            .map(|user| user.username),
        None => None,
    };
    Ok(json!({
        "pipeline": {
            "id": pipeline.id,
            "repo_id": pipeline.repo_id,
            "commit_sha": pipeline.commit_sha,
            "ref_name": pipeline.ref_name,
            "status": pipeline.status,
            "trigger_type": pipeline.trigger_type,
            "workflow_id": pipeline.workflow_id,
            "triggered_by": pipeline.triggered_by,
            "triggered_by_username": username,
            "started_at": pipeline.started_at.map(|t| t.to_string()),
            "finished_at": pipeline.finished_at.map(|t| t.to_string()),
            "created_at": pipeline.created_at.to_string(),
        },
        "stages": stage_values,
    }))
}

/// Freeze the pipeline's current attempt.
async fn snapshot_attempt(
    state: &AppState,
    pipeline: &rg_db::entities::pipeline::Model,
    entries: &[Value],
) -> Result<Value, AppError> {
    let attempt = entries.len() as i64 + 1;
    let prior = historical_artifact_ids(entries);
    let source = current_source(pipeline);
    let detail = detail_core(state, pipeline).await?;
    let artifacts = rg_db::ops::artifact_ops::list_all_by_pipeline(&state.db, pipeline.id)
        .await
        .map_err(AppError::from)?
        .iter()
        .filter(|a| !prior.contains(&a.id))
        .map(artifact_json)
        .collect::<Vec<_>>();
    Ok(json!({
        "attempt": attempt,
        "source": source,
        "detail": detail,
        "artifacts": artifacts,
    }))
}

/// Append the current attempt to the stored history and return the serialized
/// history plus the attempt number of the source that was frozen.
pub(crate) async fn history_with_current_snapshot(
    state: &AppState,
    pipeline: &rg_db::entities::pipeline::Model,
) -> Result<(String, i64), AppError> {
    // Never overwrite unreadable history with a newly numbered first attempt.
    let mut entries: Vec<Value> = pipeline
        .attempt_history_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| AppError::internal("unreadable pipeline attempt history"))?
        .unwrap_or_default();
    let frozen_attempt = entries.len() as i64 + 1;
    let frozen = snapshot_attempt(state, pipeline, &entries).await?;
    entries.push(frozen);
    let encoded = serde_json::to_string(&entries).map_err(|error| {
        AppError::internal(format!("failed to encode attempt history: {error}"))
    })?;
    Ok((encoded, frozen_attempt))
}

fn historical_artifact_ids(entries: &[Value]) -> HashSet<i64> {
    entries
        .iter()
        .filter_map(|entry| entry.get("artifacts").and_then(Value::as_array))
        .flatten()
        .filter_map(|artifact| artifact.get("id").and_then(Value::as_i64))
        .collect()
}

/// Map artifact id → the attempt that produced it. Unmapped artifacts belong
/// to the current attempt (they were uploaded after the last snapshot).
pub(crate) fn artifact_attempt_map(
    pipeline: &rg_db::entities::pipeline::Model,
) -> HashMap<i64, i64> {
    let entries = history(pipeline);
    let mut map = HashMap::new();
    for entry in &entries {
        let Some(attempt) = entry.get("attempt").and_then(Value::as_i64) else {
            continue;
        };
        for artifact in entry
            .get("artifacts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = artifact.get("id").and_then(Value::as_i64) {
                map.entry(id).or_insert(attempt);
            }
        }
    }
    map
}

pub(crate) fn artifact_attempt(
    map: &HashMap<i64, i64>,
    pipeline: &rg_db::entities::pipeline::Model,
    artifact_id: i64,
) -> i64 {
    map.get(&artifact_id)
        .copied()
        .unwrap_or_else(|| current_attempt(pipeline))
}

fn annotate(detail: &mut Value, attempt: i64, source: Value, count: i64) {
    if let Some(pipeline) = detail.get_mut("pipeline").and_then(Value::as_object_mut) {
        pipeline.insert("attempt".into(), json!(attempt));
        pipeline.insert("attempt_source".into(), source);
        pipeline.insert("attempt_count".into(), json!(count));
    }
}

/// Build the current-attempt detail response. When `with_artifacts` is true
/// (an explicit `?attempt=` request) the response also carries the artifacts
/// that belong to this attempt, each labelled with its attempt number.
pub(crate) async fn current_detail(
    state: &AppState,
    pipeline: &rg_db::entities::pipeline::Model,
    with_artifacts: bool,
) -> Result<Value, AppError> {
    let entries = history(pipeline);
    let attempt = entries.len() as i64 + 1;
    let source = current_source(pipeline);
    let mut detail = detail_core(state, pipeline).await?;
    annotate(&mut detail, attempt, source, attempt);
    detail["attempt"] = json!(attempt);
    detail["attempt_count"] = json!(attempt);
    detail["historical"] = Value::Bool(false);
    if with_artifacts {
        let historical = historical_artifact_ids(&entries);
        let mut artifacts: Vec<Value> =
            rg_db::ops::artifact_ops::list_all_by_pipeline(&state.db, pipeline.id)
                .await
                .map_err(AppError::from)?
                .iter()
                .map(artifact_json)
                .filter(|artifact| {
                    !artifact
                        .get("id")
                        .and_then(Value::as_i64)
                        .is_some_and(|id| historical.contains(&id))
                })
                .collect();
        for artifact in &mut artifacts {
            artifact["attempt"] = json!(attempt);
        }
        detail["artifacts"] = Value::Array(artifacts);
    }
    Ok(detail)
}

/// Resolve `GET …/pipelines/{id}?attempt=N`.
pub(crate) async fn detail_for_attempt(
    state: &AppState,
    pipeline: &rg_db::entities::pipeline::Model,
    wanted: i64,
) -> Result<Value, AppError> {
    if wanted < 1 {
        return Err(AppError::bad_request("attempt must be at least 1"));
    }
    let entries = history(pipeline);
    let count = entries.len() as i64 + 1;
    if wanted > count {
        let reason = if pipeline.attempt_history_json.is_none() && count == 1 {
            format!(
                "attempt {wanted} is unknown for pipeline {}: this pipeline has no recorded attempt history",
                pipeline.id
            )
        } else {
            format!(
                "attempt {wanted} does not exist for pipeline {} (available: 1..={count})",
                pipeline.id
            )
        };
        return Err(AppError::not_found(reason));
    }
    if wanted == count {
        return current_detail(state, pipeline, true).await;
    }
    let Some(entry) = entries
        .iter()
        .find(|entry| entry.get("attempt").and_then(Value::as_i64) == Some(wanted))
    else {
        return Err(AppError::not_found(format!(
            "attempt {wanted} is unknown for pipeline {}: the recorded history does not contain it",
            pipeline.id
        )));
    };
    let mut detail = entry.get("detail").cloned().unwrap_or_else(|| json!({}));
    if !detail.is_object() {
        return Err(AppError::not_found(format!(
            "attempt {wanted} is unknown for pipeline {}: the recorded snapshot is unreadable",
            pipeline.id
        )));
    }
    let source = entry.get("source").cloned().unwrap_or(Value::Null);
    annotate(&mut detail, wanted, source, count);
    detail["attempt"] = json!(wanted);
    detail["attempt_count"] = json!(count);
    detail["historical"] = Value::Bool(true);
    let mut artifacts: Vec<Value> = entry
        .get("artifacts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for artifact in &mut artifacts {
        artifact["attempt"] = json!(wanted);
    }
    detail["artifacts"] = Value::Array(artifacts);
    Ok(detail)
}
