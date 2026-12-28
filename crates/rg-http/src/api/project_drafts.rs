//! Project draft lifecycle, conversion receipts and structure copies.

use std::collections::BTreeMap;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rg_core::project::{access::Role, drafts, planning};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::{
    project_planning::nullable_id,
    projects::{
        caller, deserialize_nullable_string, project_response, split_repo, OrganizationScopeQuery,
        ProjectResponse,
    },
};
use crate::{error::AppError, AppState};

#[derive(Debug, Deserialize)]
pub struct ListDrafts {
    organization_id: Option<i64>,
    #[serde(default)]
    include_converted: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateDraft {
    pub title: String,
    pub body: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateDraft {
    pub title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_string")]
    pub body: Option<Option<String>>,
    pub archived: Option<bool>,
    pub status: Option<String>,
    /// Values keyed by field key. Number values are decimal strings. Null clears a field.
    #[serde(default)]
    pub field_values: BTreeMap<String, Option<String>>,
    #[serde(default, deserialize_with = "nullable_id")]
    pub iteration_id: Option<Option<i64>>,
    pub expected_version: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ConvertDraft {
    pub repo: String,
    pub expected_version: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CopyProjectStructure {
    pub source_project_id: i64,
    #[serde(default)]
    pub drafts: bool,
    pub source_organization_id: Option<i64>,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DraftResponse {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub body: Option<String>,
    pub status: String,
    pub archived: bool,
    pub field_values: Value,
    pub iteration_id: Option<i64>,
    pub version: i64,
    pub converted: bool,
    pub converted_issue_id: Option<i64>,
    pub converted_item_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<rg_db::entities::project_draft::Model> for DraftResponse {
    fn from(row: rg_db::entities::project_draft::Model) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            title: row.title,
            body: row.body,
            status: row.status,
            archived: row.archived,
            version: row.version,
            field_values: row.field_values,
            iteration_id: row.iteration_id,
            converted: row.converted_issue_id.is_some(),
            converted_issue_id: row.converted_issue_id,
            converted_item_id: row.converted_item_id,
            created_at: row.created_at.to_rfc3339(),
            updated_at: row.updated_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DraftConversion {
    pub draft_id: i64,
    pub draft_version: i64,
    pub item_id: i64,
    pub issue_id: i64,
    pub repo_owner: String,
    pub repo_name: String,
    pub number: i64,
}

impl From<drafts::Conversion> for DraftConversion {
    fn from(row: drafts::Conversion) -> Self {
        Self {
            draft_id: row.draft_id,
            draft_version: row.draft_version,
            item_id: row.item_id,
            issue_id: row.issue_id,
            repo_owner: row.repo_owner,
            repo_name: row.repo_name,
            number: row.number,
        }
    }
}

#[utoipa::path(
    get, path = "/projects/{id}/drafts", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query), ("include_converted" = Option<bool>, Query)),
    responses((status = 200, body = [DraftResponse]), (status = 403))
)]
pub async fn list_drafts(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<ListDrafts>,
) -> Result<Json<Vec<DraftResponse>>, AppError> {
    let caller = caller(&state, &headers).await?;
    let rows = drafts::list(
        &state.db,
        caller.actor(query.organization_id),
        id,
        query.include_converted,
    )
    .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post, path = "/projects/{id}/drafts", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = CreateDraft,
    responses((status = 201, body = DraftResponse), (status = 403), (status = 409))
)]
pub async fn create_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<CreateDraft>,
) -> Result<(StatusCode, Json<DraftResponse>), AppError> {
    let caller = caller(&state, &headers).await?;
    let row = drafts::create(
        &state.db,
        caller.actor(query.organization_id),
        id,
        &body.title,
        body.body.as_deref(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row.into())))
}

#[utoipa::path(
    get, path = "/projects/{id}/drafts/{draft_id}", tag = "Projects",
    params(("id" = i64, Path), ("draft_id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    responses((status = 200, body = DraftResponse), (status = 403), (status = 404))
)]
pub async fn get_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, draft_id)): Path<(i64, i64)>,
    Query(query): Query<OrganizationScopeQuery>,
) -> Result<Json<DraftResponse>, AppError> {
    let caller = caller(&state, &headers).await?;
    let row = drafts::get(&state.db, caller.actor(query.organization_id), id, draft_id).await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch, path = "/projects/{id}/drafts/{draft_id}", tag = "Projects",
    params(("id" = i64, Path), ("draft_id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = UpdateDraft,
    responses((status = 200, body = DraftResponse), (status = 403), (status = 404), (status = 409))
)]
pub async fn update_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, draft_id)): Path<(i64, i64)>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<UpdateDraft>,
) -> Result<Json<DraftResponse>, AppError> {
    let caller = caller(&state, &headers).await?;
    let changes = drafts::EditDraft {
        title: body.title,
        body: body.body,
        status: body.status,
        archived: body.archived,
        field_values: body.field_values,
        iteration_id: body.iteration_id,
    };
    let row = drafts::update(
        &state.db,
        caller.actor(query.organization_id),
        id,
        draft_id,
        body.expected_version,
        changes,
    )
    .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    post, path = "/projects/{id}/drafts/{draft_id}/convert", tag = "Projects",
    params(("id" = i64, Path), ("draft_id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = ConvertDraft,
    responses((status = 200, body = DraftConversion), (status = 403), (status = 404), (status = 409))
)]
pub async fn convert_draft(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, draft_id)): Path<(i64, i64)>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<ConvertDraft>,
) -> Result<Json<DraftConversion>, AppError> {
    let caller = caller(&state, &headers).await?;
    let (owner, repo) = split_repo(&body.repo)?;
    let converted = drafts::convert(
        &state.db,
        caller.actor(query.organization_id),
        id,
        draft_id,
        (&owner, &repo),
        body.expected_version,
    )
    .await?;
    Ok(Json(converted.into()))
}

#[utoipa::path(
    post, path = "/projects/copy", tag = "Projects",
    params(("organization_id" = Option<i64>, Query)),
    request_body = CopyProjectStructure,
    responses((status = 201, body = ProjectResponse), (status = 403), (status = 404))
)]
pub async fn copy_structure(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<CopyProjectStructure>,
) -> Result<(StatusCode, Json<ProjectResponse>), AppError> {
    let caller = caller(&state, &headers).await?;
    let row = planning::copy_structure(
        &state.db,
        caller.actor(query.organization_id),
        body.source_project_id,
        body.source_organization_id,
        planning::CopyOptions {
            name: &body.name,
            description: body.description.as_deref(),
            drafts: body.drafts,
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(project_response(
            row,
            0,
            Default::default(),
            Some(Role::Manager),
        )),
    ))
}
