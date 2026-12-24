use super::repo_access::require_admin;
use crate::{error::AppError, AppState};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Serialize, ToSchema)]
pub struct RetentionPolicyResponse {
    pub artifact_retention_days: i32,
    pub cache_retention_days: i32,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct RetentionPolicyRequest {
    pub artifact_retention_days: i32,
    pub cache_retention_days: i32,
}
#[derive(Debug, Default, Serialize, ToSchema)]
pub struct CleanupResponse {
    pub artifacts_deleted: u64,
    pub caches_deleted: u64,
    pub failures: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExpiredArtifactPreview {
    pub id: i64,
    pub job_id: i64,
    pub name: String,
    pub size: i64,
    pub expires_at: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExpiredCachePreview {
    pub id: i64,
    pub key_hash: String,
    pub size: i64,
    pub expires_at: String,
}

/// Read-only preview of what retention cleanup would delete for one repo.
#[derive(Debug, Serialize, ToSchema)]
pub struct RetentionPreviewResponse {
    pub artifact_retention_days: i32,
    pub cache_retention_days: i32,
    pub artifacts: Vec<ExpiredArtifactPreview>,
    pub caches: Vec<ExpiredCachePreview>,
    pub artifact_count: usize,
    pub cache_count: usize,
    pub artifact_bytes: i64,
    pub cache_bytes: i64,
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/actions/retention", tag = "CI/CD", responses((status = 200, body = RetentionPolicyResponse)))]
pub async fn get_policy(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    match rg_db::ops::ci_retention_ops::get_policy(&state.db, repo.id).await {
        Ok(policy) => Json(RetentionPolicyResponse {
            artifact_retention_days: policy.artifact_retention_days,
            cache_retention_days: policy.cache_retention_days,
        })
        .into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

#[utoipa::path(put, path = "/repos/{owner}/{name}/actions/retention", tag = "CI/CD", request_body = RetentionPolicyRequest, responses((status = 200, body = RetentionPolicyResponse)))]
pub async fn update_policy(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<RetentionPolicyRequest>,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    if !(1..=3650).contains(&body.artifact_retention_days)
        || !(1..=3650).contains(&body.cache_retention_days)
    {
        return AppError::bad_request("retention days must be between 1 and 3650").into_response();
    }
    match rg_db::ops::ci_retention_ops::upsert_policy(
        &state.db,
        repo.id,
        body.artifact_retention_days,
        body.cache_retention_days,
    )
    .await
    {
        Ok(policy) => Json(RetentionPolicyResponse {
            artifact_retention_days: policy.artifact_retention_days,
            cache_retention_days: policy.cache_retention_days,
        })
        .into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/actions/retention/expired
/// Preview expired artifacts and caches without deleting anything.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/actions/retention/expired",
    tag = "CI/CD",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
    ),
    responses(
        (status = 200, body = RetentionPreviewResponse),
        (status = 403, body = serde_json::Value),
        (status = 404, body = serde_json::Value),
    ),
)]
pub async fn preview_expired(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let policy = match rg_db::ops::ci_retention_ops::get_policy(&state.db, repo.id).await {
        Ok(policy) => policy,
        Err(error) => return AppError::internal(error).into_response(),
    };
    let expired_artifacts = match rg_db::ops::artifact_ops::list_expired(&state.db).await {
        Ok(items) => items,
        Err(error) => return AppError::internal(error).into_response(),
    };
    let mut artifacts = Vec::new();
    for artifact in expired_artifacts {
        match artifact_repo_id(&state, artifact.job_id).await {
            Ok(Some(repo_id)) if repo_id == repo.id => artifacts.push(ExpiredArtifactPreview {
                id: artifact.id,
                job_id: artifact.job_id,
                name: artifact.name,
                size: artifact.size,
                expires_at: artifact.expires_at.map(|t| t.to_string()),
            }),
            Ok(_) => {}
            Err(error) => return AppError::internal(error).into_response(),
        }
    }
    let expired_caches = match rg_db::ops::ci_retention_ops::list_expired_cache(&state.db).await {
        Ok(items) => items,
        Err(error) => return AppError::internal(error).into_response(),
    };
    let caches: Vec<ExpiredCachePreview> = expired_caches
        .into_iter()
        .filter(|cache| cache.repo_id == repo.id)
        .map(|cache| ExpiredCachePreview {
            id: cache.id,
            key_hash: cache.key_hash,
            size: cache.size,
            expires_at: cache.expires_at.to_string(),
        })
        .collect();
    let artifact_bytes = artifacts.iter().map(|artifact| artifact.size).sum();
    let cache_bytes = caches.iter().map(|cache| cache.size).sum();
    Json(RetentionPreviewResponse {
        artifact_retention_days: policy.artifact_retention_days,
        cache_retention_days: policy.cache_retention_days,
        artifact_count: artifacts.len(),
        cache_count: caches.len(),
        artifact_bytes,
        cache_bytes,
        artifacts,
        caches,
    })
    .into_response()
}

#[utoipa::path(delete, path = "/repos/{owner}/{name}/actions/retention/expired", tag = "CI/CD", responses((status = 200, body = CleanupResponse)))]
pub async fn cleanup(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    match cleanup_expired_storage(&state, Some(repo.id)).await {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

pub async fn cleanup_expired_storage(
    state: &AppState,
    repo_filter: Option<i64>,
) -> anyhow::Result<CleanupResponse> {
    let mut summary = CleanupResponse::default();
    for artifact in rg_db::ops::artifact_ops::list_expired(&state.db).await? {
        if let Some(repo_id) = repo_filter {
            if artifact_repo_id(state, artifact.job_id).await? != Some(repo_id) {
                continue;
            }
        }
        match crate::api::artifacts::delete_artifact_blob(state, &artifact.file_path).await {
            Ok(()) => {
                rg_db::ops::artifact_ops::delete_by_id(&state.db, artifact.id).await?;
                summary.artifacts_deleted += 1;
            }
            Err(error) => {
                summary.failures += 1;
                tracing::error!(artifact_id = artifact.id, %error, "refused to clean expired artifact");
            }
        }
    }
    for cache in rg_db::ops::ci_retention_ops::list_expired_cache(&state.db).await? {
        if repo_filter.is_some_and(|repo_id| repo_id != cache.repo_id) {
            continue;
        }
        // Hold the same per-key lock runner uploads/downloads and user
        // deletion take, and re-check expiry after acquiring it so a renewed
        // entry is not removed.
        let _guard =
            rg_db::ops::ci_retention_ops::lock_cache_key(cache.repo_id, &cache.key_hash).await;
        let current =
            rg_db::ops::ci_retention_ops::find_cache_entry_by_id(&state.db, cache.id).await?;
        let Some(current) = current else { continue };
        if current.expires_at > chrono::Utc::now() {
            continue;
        }
        match crate::api::ci_caches::remove_entry_archive(state, current.repo_id, &current).await {
            Ok(()) => {
                rg_db::ops::ci_retention_ops::delete_cache_entry(&state.db, current.id).await?;
                summary.caches_deleted += 1;
            }
            Err(error) => {
                summary.failures += 1;
                tracing::error!(cache_id = current.id, %error, "refused to clean expired cache");
            }
        }
    }
    Ok(summary)
}

async fn artifact_repo_id(state: &AppState, job_id: i64) -> anyhow::Result<Option<i64>> {
    let Some(job) = rg_db::ops::pipeline_ops::get_job(&state.db, job_id).await? else {
        return Ok(None);
    };
    let Some(stage) = rg_db::ops::pipeline_ops::get_stage_by_id(&state.db, job.stage_id).await?
    else {
        return Ok(None);
    };
    Ok(
        rg_db::ops::pipeline_ops::get_pipeline(&state.db, stage.pipeline_id)
            .await?
            .map(|pipeline| pipeline.repo_id),
    )
}

pub async fn run_cleanup_loop(state: AppState) {
    loop {
        match cleanup_expired_storage(&state, None).await {
            Ok(summary)
                if summary.artifacts_deleted > 0
                    || summary.caches_deleted > 0
                    || summary.failures > 0 =>
            {
                tracing::info!(
                    artifacts = summary.artifacts_deleted,
                    caches = summary.caches_deleted,
                    failures = summary.failures,
                    "CI retention cleanup completed"
                )
            }
            Ok(_) => {}
            Err(error) => tracing::error!(%error, "CI retention cleanup failed"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    }
}
