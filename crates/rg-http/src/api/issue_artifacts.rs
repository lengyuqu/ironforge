//! REST routes for versioned issue documents and links.

use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use rg_core::issue::artifact::{self, Actor, Change, Snapshot};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::AppError;
use crate::idempotency::IDEMPOTENCY_KEY_HEADER;
use crate::pagination::{PaginatedResponse, PaginationParams};
use crate::AppState;

use super::{audit::ACCESS_TOKEN_ID_HEADER, repo_access};

#[derive(Serialize, ToSchema)]
pub struct ArtifactMetadata {
    id: i64,
    issue_id: i64,
    kind: String,
    title: String,
    version: i64,
    deleted: bool,
    created_by: Option<i64>,
    updated_by: Option<i64>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl From<rg_db::entities::issue_artifact::Model> for ArtifactMetadata {
    fn from(row: rg_db::entities::issue_artifact::Model) -> Self {
        Self {
            id: row.id,
            issue_id: row.issue_id,
            kind: row.kind,
            title: row.title,
            version: row.version,
            deleted: row.deleted,
            created_by: row.created_by,
            updated_by: row.updated_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ArtifactVersion {
    #[serde(flatten)]
    metadata: ArtifactMetadata,
    operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    restored_from_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ArtifactHistoryEntry {
    version: i64,
    title: String,
    operation: String,
    updated_by: Option<i64>,
    updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restored_from_version: Option<i64>,
}

fn operation(entry: &rg_db::entities::issue_artifact_version::Model) -> &str {
    entry
        .operation
        .as_deref()
        .unwrap_or(if entry.version == 1 { "create" } else { "edit" })
}

impl From<rg_db::entities::issue_artifact_version::Model> for ArtifactHistoryEntry {
    fn from(entry: rg_db::entities::issue_artifact_version::Model) -> Self {
        Self {
            version: entry.version,
            operation: operation(&entry).to_owned(),
            title: entry.title,
            updated_by: entry.updated_by,
            updated_at: entry.updated_at,
            restored_from_version: entry.restored_from_version,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateArtifact {
    /// text, markdown or link
    kind: String,
    title: String,
    body: Option<String>,
    url: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditArtifact {
    expected_version: i64,
    title: Option<String>,
    body: Option<String>,
    url: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactExpectedVersion {
    expected_version: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreArtifactVersion {
    expected_version: i64,
    source_version: i64,
}

#[derive(Deserialize)]
pub struct ArtifactFilters {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    deleted: bool,
}

#[derive(Deserialize)]
pub struct VersionQuery {
    version: Option<i64>,
}

#[utoipa::path(
    get, path = "/repos/{owner}/{name}/issues/{number}/artifacts", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("page" = Option<u64>, Query), ("per_page" = Option<u64>, Query),
           ("type" = Option<String>, Query, description = "Filter by text, markdown or link"),
           ("deleted" = Option<bool>, Query, description = "List only deleted artifacts instead")),
    responses((status = 200, body = PaginatedResponse<ArtifactMetadata>), (status = 400),
              (status = 403), (status = 404)),
)]
pub async fn list(
    State(state): State<AppState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Query(pagination): Query<PaginationParams>,
    Query(filters): Query<ArtifactFilters>,
) -> Result<impl IntoResponse, AppError> {
    let repo =
        super::issues::resolve_and_check_read_access(&state, &headers, &owner, &name).await?;
    let pagination = pagination.clamp();
    let offset = (pagination.page - 1).saturating_mul(pagination.per_page);
    if filters
        .kind
        .as_deref()
        .is_some_and(|kind| !matches!(kind, "text" | "markdown" | "link"))
    {
        return Err(AppError::bad_request("type must be text, markdown or link"));
    }
    let (items, total) = artifact::list(
        &state.db,
        repo.id,
        number,
        filters.kind.as_deref(),
        filters.deleted,
        offset,
        pagination.limit(),
    )
    .await?;
    let items = items.into_iter().map(ArtifactMetadata::from).collect();
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(PaginatedResponse::new(items, &pagination, total)),
    ))
}

#[utoipa::path(
    get, path = "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("artifact_id" = i64, Path), ("version" = Option<i64>, Query)),
    responses((status = 200, body = ArtifactVersion), (status = 403), (status = 404)),
)]
pub async fn view(
    State(state): State<AppState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
    Query(query): Query<VersionQuery>,
) -> Result<Response, AppError> {
    let repo =
        super::issues::resolve_and_check_read_access(&state, &headers, &owner, &name).await?;
    if query.version.is_some_and(|version| version <= 0) {
        return Err(AppError::bad_request("version must be positive"));
    }
    let snapshot = artifact::get(&state.db, repo.id, number, id, query.version).await?;
    Ok(snapshot_response(StatusCode::OK, snapshot))
}

#[utoipa::path(
    get, path = "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}/history", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("artifact_id" = i64, Path), ("page" = Option<u64>, Query), ("per_page" = Option<u64>, Query)),
    responses((status = 200, body = PaginatedResponse<ArtifactHistoryEntry>),
              (status = 403), (status = 404)),
)]
pub async fn history(
    State(state): State<AppState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
    Query(pagination): Query<PaginationParams>,
) -> Result<impl IntoResponse, AppError> {
    let repo =
        super::issues::resolve_and_check_read_access(&state, &headers, &owner, &name).await?;
    let pagination = pagination.clamp();
    let offset = (pagination.page - 1).saturating_mul(pagination.per_page);
    let (items, total) =
        artifact::history(&state.db, repo.id, number, id, offset, pagination.limit()).await?;
    let items = items.into_iter().map(ArtifactHistoryEntry::from).collect();
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(PaginatedResponse::new(items, &pagination, total)),
    ))
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/issues/{number}/artifacts", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("Idempotency-Key" = Option<String>, Header)),
    request_body = CreateArtifact,
    responses((status = 201, body = ArtifactVersion), (status = 400),
              (status = 401), (status = 403), (status = 404), (status = 422)),
)]
pub async fn create(
    State(state): State<AppState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    request: Result<Json<CreateArtifact>, JsonRejection>,
) -> Result<Response, AppError> {
    let (repo, actor) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &name).await?;
    let Json(request) = request.map_err(|_| AppError::bad_request("invalid artifact request"))?;
    let change = Change::Create {
        kind: request.kind,
        title: request.title,
        body: request.body,
        url: request.url,
    };
    write(
        &state,
        &headers,
        repo.id,
        number,
        actor,
        StatusCode::CREATED,
        change,
    )
    .await
}

#[utoipa::path(
    patch, path = "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("artifact_id" = i64, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = EditArtifact,
    responses((status = 200, body = ArtifactVersion), (status = 400),
              (status = 401), (status = 403), (status = 404), (status = 409), (status = 422)),
)]
pub async fn edit(
    State(state): State<AppState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
    request: Result<Json<EditArtifact>, JsonRejection>,
) -> Result<Response, AppError> {
    let (repo, actor) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &name).await?;
    let Json(request) = request.map_err(|_| AppError::bad_request("invalid artifact request"))?;
    let change = Change::Edit {
        id,
        expected_version: request.expected_version,
        title: request.title,
        body: request.body,
        url: request.url,
    };
    write(
        &state,
        &headers,
        repo.id,
        number,
        actor,
        StatusCode::OK,
        change,
    )
    .await
}

#[utoipa::path(
    delete, path = "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("artifact_id" = i64, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ArtifactExpectedVersion,
    responses((status = 200, body = ArtifactVersion), (status = 400),
              (status = 401), (status = 403), (status = 404), (status = 409), (status = 422)),
)]
pub async fn delete(
    State(state): State<AppState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
    request: Result<Json<ArtifactExpectedVersion>, JsonRejection>,
) -> Result<Response, AppError> {
    let (repo, actor) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &name).await?;
    let Json(request) = request.map_err(|_| AppError::bad_request("invalid artifact request"))?;
    let change = Change::Delete {
        id,
        expected_version: request.expected_version,
    };
    write(
        &state,
        &headers,
        repo.id,
        number,
        actor,
        StatusCode::OK,
        change,
    )
    .await
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}/restore", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("artifact_id" = i64, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ArtifactExpectedVersion,
    responses((status = 200, body = ArtifactVersion), (status = 400),
              (status = 401), (status = 403), (status = 404), (status = 409), (status = 422)),
)]
pub async fn restore(
    State(state): State<AppState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
    request: Result<Json<ArtifactExpectedVersion>, JsonRejection>,
) -> Result<Response, AppError> {
    let (repo, actor) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &name).await?;
    let Json(request) = request.map_err(|_| AppError::bad_request("invalid artifact request"))?;
    let change = Change::Restore {
        id,
        expected_version: request.expected_version,
    };
    write(
        &state,
        &headers,
        repo.id,
        number,
        actor,
        StatusCode::OK,
        change,
    )
    .await
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}/restore-version", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path),
           ("artifact_id" = i64, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = RestoreArtifactVersion,
    responses((status = 200, body = ArtifactVersion), (status = 400),
              (status = 401), (status = 403), (status = 404), (status = 409), (status = 422)),
)]
pub async fn restore_version(
    State(state): State<AppState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
    request: Result<Json<RestoreArtifactVersion>, JsonRejection>,
) -> Result<Response, AppError> {
    let (repo, actor) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &name).await?;
    let Json(request) = request.map_err(|_| AppError::bad_request("invalid artifact request"))?;
    let change = Change::RestoreVersion {
        id,
        expected_version: request.expected_version,
        source_version: request.source_version,
    };
    write(
        &state,
        &headers,
        repo.id,
        number,
        actor,
        StatusCode::OK,
        change,
    )
    .await
}

async fn write(
    state: &AppState,
    headers: &HeaderMap,
    repo: i64,
    number: i64,
    user_id: i64,
    status: StatusCode,
    change: Change,
) -> Result<Response, AppError> {
    let token_id = headers
        .get(ACCESS_TOKEN_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    // The route's admission middleware already validated the key format.
    let key = headers
        .get(IDEMPOTENCY_KEY_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim);
    match artifact::write(
        &state.db,
        repo,
        number,
        Actor { user_id, token_id },
        key,
        change,
    )
    .await
    {
        Ok(snapshot) => Ok(snapshot_response(status, snapshot)),
        Err(rg_core::error::CoreError::Coded {
            code: "IDEMPOTENCY_KEY_REUSED",
            message,
            ..
        }) => Err(
            AppError::coded(StatusCode::UNPROCESSABLE_ENTITY, "UNPROCESSABLE", message)
                .with_reason(
                    "IDEMPOTENCY_KEY_REUSED",
                    false,
                    "resend the original request unchanged or use a new key",
                ),
        ),
        Err(error) => Err(error.into()),
    }
}

fn snapshot_response(status: StatusCode, snapshot: Snapshot) -> Response {
    let operation = operation(&snapshot.version).to_owned();
    let mut metadata = ArtifactMetadata::from(snapshot.artifact);
    metadata.version = snapshot.version.version;
    metadata.title = snapshot.version.title;
    metadata.updated_at = snapshot.version.updated_at;
    metadata.updated_by = snapshot.version.updated_by;
    metadata.deleted = operation == artifact::DELETE_OPERATION;
    let deleted = metadata.deleted;
    let body = ArtifactVersion {
        metadata,
        operation,
        restored_from_version: snapshot.version.restored_from_version,
        body: (!deleted).then_some(snapshot.version.body).flatten(),
        url: (!deleted).then_some(snapshot.version.url).flatten(),
    };
    let mut response = (
        status,
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(body),
    )
        .into_response();
    if snapshot.replay {
        response
            .headers_mut()
            .insert("idempotent-replay", "true".parse().expect("static header"));
    }
    response
}
