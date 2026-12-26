//! Capture workload uploads and bind successful executions to Release assets.

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::Utc;
use rg_core::{
    auth::ci_oidc::{verify_artifact_identity, CiOidcClaims},
    release::{
        build_provenance::{canonical_instance, BuildProof, BuildSigner, BuildStatement, SCHEMA},
        service as releases,
    },
};
use rg_db::{
    entities::{
        artifact, ci_artifact_observation as observation, pipeline, pipeline_job as job, release,
        release_asset, release_asset_provenance as provenance, repository,
    },
    ops::{artifact_ops, ci_retention_ops, pipeline_ops, release_ops},
};
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseTransaction, EntityTrait, QueryFilter, QuerySelect, Select, Set, TransactionTrait,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use utoipa::ToSchema;

use super::{artifacts, ci_oidc, repo_access, workflows};
use crate::{error::AppError, AppState};

const SIGNING_KEY_FILE: &str = "IRONFORGE_BUILD_PROVENANCE_SIGNING_KEY_FILE";

pub(super) fn instance(state: &AppState) -> Option<String> {
    canonical_instance(state.external_url.as_deref()?)
}

fn disabled() -> AppError {
    AppError::coded(
        StatusCode::SERVICE_UNAVAILABLE,
        "BUILD_PROVENANCE_DISABLED",
        "build provenance signing requires external_url and a configured signing key",
    )
}

async fn signing_key() -> Result<BuildSigner, AppError> {
    let path = std::env::var_os(SIGNING_KEY_FILE).ok_or_else(disabled)?;
    let mut pem = String::new();
    tokio::fs::File::open(path)
        .await
        .map_err(|_| AppError::internal("cannot open build provenance signing key"))?
        .take(4097)
        .read_to_string(&mut pem)
        .await
        .map_err(|_| AppError::internal("cannot read build provenance signing key"))?;
    if pem.len() > 4096 {
        return Err(AppError::internal(
            "invalid build provenance signing key length",
        ));
    }
    BuildSigner::from_pem(&pem)
        .ok_or_else(|| AppError::internal("invalid Ed25519 build provenance signing key"))
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/build-provenance", tag = "Releases",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, description = "Build provenance version and signing availability"),
              (status = 403, description = "Repository access denied")))]
pub async fn capability(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    repo_access::require_read(&state, &headers, &owner, &name).await?;
    Ok(Json(json!({
        "version": 1,
        "signing_enabled": instance(&state).is_some() && std::env::var_os(SIGNING_KEY_FILE).is_some(),
    })))
}

async fn lock_execution(
    tx: &DatabaseTransaction,
    pipeline_id: i64,
    job_id: i64,
) -> Result<(), AppError> {
    // Match cancellation's lock order. SQLite obtains its writer lock here
    // before any reads, while PG and MySQL serialize on the selected rows.
    pipeline::Entity::update_many()
        .filter(pipeline::Column::Id.eq(pipeline_id))
        .col_expr(pipeline::Column::Id, Expr::col(pipeline::Column::Id))
        .exec(tx)
        .await?;
    job::Entity::update_many()
        .filter(job::Column::Id.eq(job_id))
        .col_expr(job::Column::Id, Expr::col(job::Column::Id))
        .exec(tx)
        .await?;
    Ok(())
}

async fn live_execution<C: ConnectionTrait>(
    db: &C,
    claims: &CiOidcClaims,
) -> Result<(job::Model, i64, String), AppError> {
    let inactive = || AppError::forbidden("CI identity is no longer bound to a live execution");
    let job = pipeline_ops::get_job(db, claims.job_id)
        .await?
        .ok_or_else(inactive)?;
    let stage = pipeline_ops::get_stage_by_id(db, job.stage_id)
        .await?
        .ok_or_else(inactive)?;
    let pipeline = pipeline_ops::get_pipeline(db, stage.pipeline_id)
        .await?
        .ok_or_else(inactive)?;
    let (attempt, source) =
        pipeline_ops::selected_workflow_attempt(&pipeline).ok_or_else(inactive)?;
    if job.status != "running"
        || job.started_at.is_none()
        || !matches!(pipeline.status.as_str(), "pending" | "running")
        || pipeline.repo_id != claims.repository_id
        || pipeline.id != claims.pipeline_id
        || pipeline.commit_sha != claims.sha
        || pipeline.ref_name != claims.ref_name
        || claims.attempt != Some(attempt)
        || claims.exp <= Utc::now().timestamp()
    {
        return Err(inactive());
    }
    Ok((job, attempt, source))
}

#[utoipa::path(post, path = "/ci/provenance/artifacts", tag = "CI/CD",
    params(("x-artifact-name" = String, Header, description = "Artifact filename")),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"),
    responses((status = 201, description = "Artifact stored for the running job"),
              (status = 200, description = "Identical upload replay"),
              (status = 401, description = "Invalid workload identity"),
              (status = 403, description = "Execution is no longer active"),
              (status = 409, description = "Upload token was used for different bytes")))]
pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let issuer = instance(&state).ok_or_else(disabled)?;
    let issuer = format!("{issuer}/api/v1/ci/oidc");
    let claims = ci_oidc::bearer(&headers)
        .and_then(|token| verify_artifact_identity(&state.jwt_secret, &issuer, token))
        .ok_or_else(|| AppError::unauthorized("valid CI artifact OIDC bearer is required"))?;
    let name = artifacts::artifact_name_from_headers(&headers)
        .map(|name| artifacts::sanitize_artifact_name(&name))
        .filter(|name| name.len() <= 255)
        .ok_or_else(|| AppError::bad_request("a valid artifact name is required"))?;
    let sha256 = hex::encode(Sha256::digest(&body));
    let (job, _, _) = live_execution(&state.db, &claims).await?;
    let policy = ci_retention_ops::get_policy(&state.db, claims.repository_id).await?;
    let key = artifacts::artifact_key(job.id, &name).map_err(AppError::bad_request)?;
    let stored = state
        .blob_storage
        .put(&key, &body)
        .await
        .map_err(AppError::internal)?;
    let tx = match state.db.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            if let Err(cleanup) = state.blob_storage.delete(&key).await {
                tracing::warn!(%cleanup, "failed to remove unused CI artifact blob");
            }
            return Err(error.into());
        }
    };
    let stored_result = async {
        lock_execution(&tx, claims.pipeline_id, claims.job_id).await?;
        let (job, attempt, source) = live_execution(&tx, &claims).await?;
        if let Some(previous) = observed_artifacts(&tx)
            .filter(observation::Column::TokenId.eq(&claims.jti))
            .one(&tx)
            .await?
        {
            let old = artifact::Entity::find_by_id(previous.artifact_id)
                .one(&tx)
                .await?;
            if previous.sha256 == sha256
                && old.is_some_and(|old| {
                    old.job_id == job.id
                        && old.name == name
                        && old.size == stored.size as i64
                        && !expired(&old)
                })
            {
                return Ok((previous.artifact_id, false));
            }
            return Err(AppError::conflict("OIDC upload token already used"));
        }
        let inserted = artifact_ops::create_artifact(
            &tx,
            job.id,
            &name,
            &key.to_string(),
            stored.size as i64,
            Some(ci_retention_ops::expires_after(
                policy.artifact_retention_days,
            )),
        )
        .await?;
        observation::Entity::insert(observation::ActiveModel {
            artifact_id: Set(inserted.id),
            pipeline_id: Set(claims.pipeline_id),
            attempt: Set(attempt),
            workflow_path: Set(source),
            runner_id: Set(job.runner_id),
            job_started_at: Set(job.started_at.expect("live job has a start time")),
            token_id: Set(claims.jti),
            sha256: Set(sha256),
        })
        .exec_without_returning(&tx)
        .await?;
        Ok((inserted.id, true))
    }
    .await;
    match stored_result {
        Ok((id, true)) => {
            // An ambiguous commit failure must not remove potentially referenced bytes.
            tx.commit().await?;
            Ok((StatusCode::CREATED, Json(json!({"id":id}))))
        }
        result => {
            drop(tx);
            if let Err(error) = state.blob_storage.delete(&key).await {
                tracing::warn!(%error, "failed to remove unused CI artifact blob");
            }
            result.map(|(id, _)| (StatusCode::OK, Json(json!({"id":id}))))
        }
    }
}

fn expired(artifact: &artifact::Model) -> bool {
    artifact
        .expires_at
        .is_some_and(|expires| expires <= Utc::now())
}

fn observed_artifacts(db: &impl ConnectionTrait) -> Select<observation::Entity> {
    use observation::Column;
    let query = observation::Entity::find();
    if db.get_database_backend() != DatabaseBackend::MySql {
        return query;
    }
    // SQLx decodes a naive job start time from MySQL DATETIME. The migration
    // stores it as TIMESTAMP, so use the same projection as CI job queries.
    query
        .select_only()
        .columns([
            Column::ArtifactId,
            Column::PipelineId,
            Column::Attempt,
            Column::WorkflowPath,
            Column::RunnerId,
            Column::TokenId,
            Column::Sha256,
        ])
        .expr_as(
            Expr::cust("CAST(job_started_at AS DATETIME)"),
            "job_started_at",
        )
}

struct Source {
    artifact: artifact::Model,
    job: job::Model,
    pipeline: pipeline::Model,
    observation: Option<observation::Model>,
}

impl Source {
    fn status(&self) -> &'static str {
        let Some(record) = &self.observation else {
            return "not_attested";
        };
        let same_attempt = pipeline_ops::selected_workflow_attempt(&self.pipeline).is_some_and(
            |(attempt, workflow)| attempt == record.attempt && workflow == record.workflow_path,
        );
        if expired(&self.artifact)
            || !same_attempt
            || record.pipeline_id != self.pipeline.id
            || self.job.runner_id != record.runner_id
            || self.job.started_at.is_none_or(|started| {
                started.and_utc().timestamp() != record.job_started_at.and_utc().timestamp()
            })
        {
            return "stale";
        }
        match (self.job.status.as_str(), self.pipeline.status.as_str()) {
            ("success", "success")
                if self.job.exit_code == Some(0)
                    && self.job.finished_at.is_some()
                    && self.pipeline.finished_at.is_some() =>
            {
                "eligible"
            }
            ("running" | "success", "pending" | "running") => "pending",
            _ => "failed_run",
        }
    }
}

async fn load_source<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    artifact_id: i64,
) -> Result<Source, AppError> {
    let missing = || AppError::not_found("CI artifact not found");
    let artifact = artifact::Entity::find_by_id(artifact_id)
        .one(db)
        .await?
        .ok_or_else(missing)?;
    let job = pipeline_ops::get_job(db, artifact.job_id)
        .await?
        .ok_or_else(missing)?;
    let stage = pipeline_ops::get_stage_by_id(db, job.stage_id)
        .await?
        .ok_or_else(missing)?;
    let pipeline = pipeline_ops::get_pipeline(db, stage.pipeline_id)
        .await?
        .filter(|pipeline| pipeline.repo_id == repo_id)
        .ok_or_else(missing)?;
    let observation = observed_artifacts(db)
        .filter(observation::Column::ArtifactId.eq(artifact_id))
        .one(db)
        .await?;
    Ok(Source {
        artifact,
        job,
        pipeline,
        observation,
    })
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/artifacts/{artifact_id}/provenance", tag = "CI/CD",
    params(("owner" = String, Path), ("name" = String, Path), ("artifact_id" = i64, Path)),
    responses((status = 200, description = "Observed upload and eligibility for signing"),
              (status = 404, description = "Artifact not found in this repository")))]
pub async fn get_artifact(
    State(state): State<AppState>,
    Path((owner, name, artifact_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let repo = repo_access::require_read(&state, &headers, &owner, &name).await?;
    let source = load_source(&state.db, repo.id, artifact_id).await?;
    Ok(Json(json!({
        "status": source.status(),
        "artifact_id": artifact_id, "artifact_name": source.artifact.name,
        "size": source.artifact.size, "pipeline_id": source.pipeline.id,
        "job_id": source.job.id, "runner_id": source.job.runner_id, "repo_id": repo.id,
        "commit_sha": source.pipeline.commit_sha, "ref_name": source.pipeline.ref_name,
        "workflow_path": source.observation.as_ref().map(|record| &record.workflow_path),
        "attempt": source.observation.as_ref().map(|record| record.attempt),
        "sha256": source.observation.as_ref().map(|record| &record.sha256),
    })))
}

fn current_tag(path: &std::path::Path, release: &release::Model) -> Option<String> {
    let tag = releases::tag_source(path, &release.tag_name).ok()?;
    (tag["commit_sha"] == release.target_commitish)
        .then(|| tag["object_sha"].as_str().map(str::to_owned))
        .flatten()
}

async fn report_asset(
    db: &impl ConnectionTrait,
    repo: &repository::Model,
    repository: &str,
    repo_path: &std::path::Path,
    asset: &release_asset::Model,
    release: &release::Model,
) -> Result<Json<Value>, AppError> {
    let Some(row) = provenance::Entity::find_by_id(asset.id).one(db).await? else {
        return Ok(Json(json!({"status":"not_attested","proof":null})));
    };
    let proof: BuildProof = serde_json::from_str(&row.proof_json).map_err(AppError::internal)?;
    let source: BuildStatement =
        serde_json::from_str(&proof.statement).map_err(AppError::internal)?;
    let current = source.repo_id == repo.id
        && source.repository == repository
        && source.release_id == release.id
        && source.release_tag == release.tag_name
        && source.commit_sha == release.target_commitish
        && source.asset_id == asset.id
        && source.asset_name == asset.filename
        && source.size == asset.size as u64
        && Some(source.sha256.as_str()) == asset.sha256.as_deref()
        && current_tag(repo_path, release).as_deref() == Some(&source.tag_object_sha);
    Ok(Json(
        json!({"status": if current { "current" } else { "stale" }, "proof": proof}),
    ))
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/releases/assets/{asset_id}/provenance", tag = "Releases",
    params(("owner" = String, Path), ("name" = String, Path), ("asset_id" = i64, Path)),
    responses((status = 200, description = "Stored build proof and current binding status"),
              (status = 404, description = "Release asset not found")))]
pub async fn get_asset(
    State(state): State<AppState>,
    Path((owner, name, asset_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let repo = repo_access::require_read(&state, &headers, &owner, &name).await?;
    let asset = releases::get_asset(&state.db, repo.id, asset_id).await?;
    let release = releases::get_release(&state.db, repo.id, asset.release_id).await?;
    let path = workflows::repo_storage_path(&state, &repo, &owner, &name).await?;
    report_asset(
        &state.db,
        &repo,
        &format!("{owner}/{name}"),
        &path,
        &asset,
        &release,
    )
    .await
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BindRequest {
    release_id: i64,
    artifact_id: i64,
}

#[utoipa::path(put, path = "/repos/{owner}/{name}/releases/assets/{asset_id}/provenance", tag = "Releases",
    params(("owner" = String, Path), ("name" = String, Path), ("asset_id" = i64, Path)),
    request_body = BindRequest,
    responses((status = 200, description = "Signed CI provenance bound to this asset"),
              (status = 403, description = "Repository write access denied"),
              (status = 404, description = "Asset or artifact not found in this repository"),
              (status = 409, description = "Bytes, successful attempt, tag or binding did not match")))]
pub async fn bind_asset(
    State(state): State<AppState>,
    Path((owner, name, asset_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(body): Json<BindRequest>,
) -> Result<Json<Value>, AppError> {
    let (repo, _) = repo_access::require_write(&state, &headers, &owner, &name).await?;
    let asset = releases::get_asset(&state.db, repo.id, asset_id).await?;
    if asset.release_id != body.release_id {
        return Err(AppError::not_found("asset not found in this release"));
    }
    let release = releases::get_release(&state.db, repo.id, asset.release_id).await?;
    let repo_path = workflows::repo_storage_path(&state, &repo, &owner, &name).await?;
    let repository = format!("{owner}/{name}");
    if let Some(row) = provenance::Entity::find_by_id(asset.id)
        .one(&state.db)
        .await?
    {
        let existing = existing_artifact(&row)?;
        if existing == body.artifact_id {
            return report_asset(&state.db, &repo, &repository, &repo_path, &asset, &release).await;
        }
        load_source(&state.db, repo.id, body.artifact_id).await?;
        return Err(AppError::conflict(
            "this asset already has a different build binding",
        ));
    }
    let source = load_source(&state.db, repo.id, body.artifact_id).await?;
    let tag_object = current_tag(&repo_path, &release)
        .ok_or_else(|| AppError::conflict("release tag must resolve to the recorded target"))?;
    let record = source
        .observation
        .as_ref()
        .filter(|_| {
            source.status() == "eligible" && source.pipeline.commit_sha == release.target_commitish
        })
        .ok_or_else(|| {
            AppError::conflict(
                "CI artifact has no eligible successful execution for this release commit",
            )
        })?;
    if source.artifact.size != asset.size || asset.sha256.as_deref() != Some(&record.sha256) {
        return Err(AppError::conflict(
            "stored CI artifact and release asset contents do not match",
        ));
    }
    let source_bytes = artifacts::read_artifact_bytes(&state, &source.artifact.file_path).await?;
    let (_, asset_bytes) = releases::read_asset(
        &state.db,
        repo.id,
        asset.id,
        state.blob_storage.as_ref(),
        &state.repo_root,
        &owner,
        &name,
        false,
    )
    .await?;
    if source_bytes.len() as i64 != source.artifact.size
        || source_bytes != asset_bytes
        || asset_bytes.len() as i64 != asset.size
        || hex::encode(Sha256::digest(&source_bytes)) != record.sha256
        || asset.sha256.as_deref() != Some(&record.sha256)
    {
        return Err(AppError::conflict(
            "stored CI artifact and release asset contents do not match",
        ));
    }
    let issuer = instance(&state).ok_or_else(disabled)?;
    let key = signing_key().await?;
    let tx = releases::begin_locked_release(&state.db, repo.id).await?;
    if !release_ops::lock_release(&tx, repo.id, release.id).await? {
        return Err(AppError::not_found("release not found"));
    }
    let fresh_asset = release_asset::Entity::find_by_id(asset.id)
        .one(&tx)
        .await?
        .ok_or_else(|| AppError::not_found("release asset no longer exists"))?;
    let fresh_release = release::Entity::find_by_id(release.id)
        .one(&tx)
        .await?
        .ok_or_else(|| AppError::not_found("release no longer exists"))?;
    if fresh_asset.release_id != release.id
        || fresh_asset.sha256 != asset.sha256
        || fresh_asset.filename != asset.filename
        || fresh_asset.size != asset.size
        || current_tag(&repo_path, &fresh_release).as_deref() != Some(&tag_object)
        || fresh_release.tag_name != release.tag_name
        || fresh_release.target_commitish != release.target_commitish
    {
        return Err(AppError::conflict(
            "release or asset changed while binding provenance",
        ));
    }
    if let Some(row) = provenance::Entity::find_by_id(asset.id).one(&tx).await? {
        if existing_artifact(&row)? != body.artifact_id {
            return Err(AppError::conflict(
                "this asset already has a different build binding",
            ));
        }
    } else {
        lock_execution(&tx, source.pipeline.id, source.job.id).await?;
        // ARTIFACT deletion races independently of the pipeline and job.
        artifact::Entity::update_many()
            .filter(artifact::Column::Id.eq(body.artifact_id))
            .col_expr(artifact::Column::Id, Expr::col(artifact::Column::Id))
            .exec(&tx)
            .await?;
        let checked = load_source(&tx, repo.id, body.artifact_id).await?;
        if checked.status() != "eligible"
            || checked.artifact != source.artifact
            || checked.observation != source.observation
            || checked.pipeline.commit_sha != release.target_commitish
        {
            return Err(AppError::conflict(
                "CI artifact changed while binding provenance",
            ));
        }
        let statement = BuildStatement {
            schema: SCHEMA.into(),
            issuer,
            repo_id: repo.id,
            repository: repository.clone(),
            workflow_path: record.workflow_path.clone(),
            workflow_commit: checked.pipeline.commit_sha.clone(),
            pipeline_id: checked.pipeline.id,
            attempt: record.attempt,
            job_id: checked.job.id,
            runner_id: record.runner_id,
            commit_sha: checked.pipeline.commit_sha,
            ref_name: checked.pipeline.ref_name,
            artifact_id: checked.artifact.id,
            artifact_name: checked.artifact.name,
            size: checked.artifact.size as u64,
            sha256: record.sha256.clone(),
            issued_at: Utc::now().timestamp(),
            release_id: release.id,
            release_tag: release.tag_name.clone(),
            tag_object_sha: tag_object,
            asset_id: asset.id,
            asset_name: asset.filename.clone(),
        };
        let proof = key.sign(&statement).map_err(AppError::internal)?;
        provenance::ActiveModel {
            asset_id: Set(asset.id),
            proof_json: Set(serde_json::to_string(&proof).map_err(AppError::internal)?),
        }
        .insert(&tx)
        .await?;
    }
    let result = report_asset(
        &tx,
        &repo,
        &repository,
        &repo_path,
        &fresh_asset,
        &fresh_release,
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}

fn existing_artifact(row: &provenance::Model) -> Result<i64, AppError> {
    let proof: BuildProof = serde_json::from_str(&row.proof_json).map_err(AppError::internal)?;
    let source: BuildStatement =
        serde_json::from_str(&proof.statement).map_err(AppError::internal)?;
    Ok(source.artifact_id)
}
