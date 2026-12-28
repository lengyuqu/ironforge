//! Field definitions, calendar iterations and source item planning.

use std::collections::BTreeMap;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rg_core::project::planning;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::ToSchema;

use super::projects::{
    caller, item_with_planning, OrganizationScopeQuery, ProjectItemResponse, RemoveProjectItemQuery,
};
use crate::{error::AppError, AppState};

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    SingleSelect,
    Date,
    Number,
}

impl From<FieldKind> for planning::FieldKind {
    fn from(value: FieldKind) -> Self {
        match value {
            FieldKind::Text => Self::Text,
            FieldKind::SingleSelect => Self::SingleSelect,
            FieldKind::Date => Self::Date,
            FieldKind::Number => Self::Number,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateField {
    pub key: String,
    pub name: String,
    pub kind: FieldKind,
    #[serde(default)]
    pub options: Vec<String>,
    pub expected_version: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EditField {
    pub name: Option<String>,
    pub options: Option<Vec<String>>,
    pub expected_version: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FieldDefinition {
    pub project_id: i64,
    pub key: String,
    pub name: String,
    /// Field type: text, single_select, date or number.
    pub kind: String,
    pub options: Value,
}

impl From<rg_db::entities::project_field::Model> for FieldDefinition {
    fn from(row: rg_db::entities::project_field::Model) -> Self {
        Self {
            project_id: row.project_id,
            key: row.key,
            name: row.name,
            kind: row.kind,
            options: row.options,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EditIteration {
    pub name: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub expected_version: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IterationDefinition {
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    pub start_date: String,
    pub end_date: String,
}

impl From<rg_db::entities::project_iteration::Model> for IterationDefinition {
    fn from(row: rg_db::entities::project_iteration::Model) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            name: row.name,
            start_date: row.start_date.to_string(),
            end_date: row.end_date.to_string(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateItemPlanning {
    /// Values keyed by field key. Number values are decimal strings (up to 18 integer
    /// digits and 9 fractional digits). Null clears a field.
    #[serde(default)]
    pub field_values: BTreeMap<String, Option<String>>,
    #[serde(default, deserialize_with = "nullable_id")]
    pub iteration_id: Option<Option<i64>>,
    pub expected_version: i64,
}

pub(super) fn nullable_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<i64>>, D::Error> {
    Option::<i64>::deserialize(deserializer).map(Some)
}

#[utoipa::path(
    get, path = "/projects/{id}/fields", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    responses((status = 200, body = [FieldDefinition]), (status = 403))
)]
pub async fn list_fields(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
) -> Result<Json<Vec<FieldDefinition>>, AppError> {
    let actor = caller(&state, &headers).await?;
    let rows = planning::list_fields(&state.db, actor.actor(query.organization_id), id).await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post, path = "/projects/{id}/fields", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = CreateField, responses((status = 201, body = FieldDefinition), (status = 403), (status = 409))
)]
pub async fn create_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<CreateField>,
) -> Result<(StatusCode, Json<FieldDefinition>), AppError> {
    let actor = caller(&state, &headers).await?;
    let change = planning::CreateField {
        key: body.key,
        name: body.name,
        kind: body.kind.into(),
        options: body.options,
    };
    let row = planning::create_field(
        &state.db,
        actor.actor(query.organization_id),
        id,
        body.expected_version,
        change,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row.into())))
}

#[utoipa::path(
    patch, path = "/projects/{id}/fields/{key}", tag = "Projects",
    params(("id" = i64, Path), ("key" = String, Path), ("organization_id" = Option<i64>, Query)),
    request_body = EditField, responses((status = 200, body = FieldDefinition), (status = 403), (status = 409))
)]
pub async fn edit_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, key)): Path<(i64, String)>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<EditField>,
) -> Result<Json<FieldDefinition>, AppError> {
    let actor = caller(&state, &headers).await?;
    let row = planning::edit_field(
        &state.db,
        actor.actor(query.organization_id),
        id,
        body.expected_version,
        &key,
        planning::EditField {
            name: body.name,
            options: body.options,
        },
    )
    .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    delete, path = "/projects/{id}/fields/{key}", tag = "Projects",
    params(("id" = i64, Path), ("key" = String, Path), ("organization_id" = Option<i64>, Query),
        ("expected_version" = i64, Query)),
    responses((status = 200, body = Value), (status = 403), (status = 409))
)]
pub async fn remove_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, key)): Path<(i64, String)>,
    Query(query): Query<RemoveProjectItemQuery>,
) -> Result<Json<Value>, AppError> {
    let actor = caller(&state, &headers).await?;
    let version = query
        .expected_version
        .ok_or_else(|| AppError::bad_request("expected_version is required"))?;
    planning::remove_field(
        &state.db,
        actor.actor(query.organization_id),
        id,
        &key,
        version,
    )
    .await?;
    Ok(Json(json!({"removed": true, "key": key})))
}

#[utoipa::path(
    get, path = "/projects/{id}/iterations", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    responses((status = 200, body = [IterationDefinition]), (status = 403))
)]
pub async fn list_iterations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
) -> Result<Json<Vec<IterationDefinition>>, AppError> {
    let actor = caller(&state, &headers).await?;
    let rows = planning::list_iterations(&state.db, actor.actor(query.organization_id), id).await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post, path = "/projects/{id}/iterations", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = EditIteration,
    responses((status = 201, body = IterationDefinition), (status = 403), (status = 409))
)]
pub async fn create_iteration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<EditIteration>,
) -> Result<(StatusCode, Json<IterationDefinition>), AppError> {
    let actor = caller(&state, &headers).await?;
    let change = planning::EditIteration {
        name: body.name,
        start_date: body.start_date,
        end_date: body.end_date,
    };
    let row = planning::save_iteration(
        &state.db,
        actor.actor(query.organization_id),
        id,
        body.expected_version,
        None,
        change,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(row.into())))
}

#[utoipa::path(
    patch, path = "/projects/{id}/iterations/{iteration_id}", tag = "Projects",
    params(("id" = i64, Path), ("iteration_id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = EditIteration,
    responses((status = 200, body = IterationDefinition), (status = 403), (status = 409))
)]
pub async fn edit_iteration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, iteration_id)): Path<(i64, i64)>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<EditIteration>,
) -> Result<Json<IterationDefinition>, AppError> {
    let actor = caller(&state, &headers).await?;
    let change = planning::EditIteration {
        name: body.name,
        start_date: body.start_date,
        end_date: body.end_date,
    };
    let row = planning::save_iteration(
        &state.db,
        actor.actor(query.organization_id),
        id,
        body.expected_version,
        Some(iteration_id),
        change,
    )
    .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    delete, path = "/projects/{id}/iterations/{iteration_id}", tag = "Projects",
    params(("id" = i64, Path), ("iteration_id" = i64, Path), ("organization_id" = Option<i64>, Query),
        ("expected_version" = i64, Query)),
    responses((status = 200, body = Value), (status = 403), (status = 409))
)]
pub async fn remove_iteration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, iteration_id)): Path<(i64, i64)>,
    Query(query): Query<RemoveProjectItemQuery>,
) -> Result<Json<Value>, AppError> {
    let actor = caller(&state, &headers).await?;
    let version = query
        .expected_version
        .ok_or_else(|| AppError::bad_request("expected_version is required"))?;
    planning::remove_iteration(
        &state.db,
        actor.actor(query.organization_id),
        id,
        iteration_id,
        version,
    )
    .await?;
    Ok(Json(json!({"removed": true, "id": iteration_id})))
}

#[utoipa::path(
    patch, path = "/projects/{id}/items/{item_id}/planning", tag = "Projects",
    params(("id" = i64, Path), ("item_id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = UpdateItemPlanning,
    responses((status = 200, body = ProjectItemResponse), (status = 403), (status = 404), (status = 409))
)]
pub async fn update_planning(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, item_id)): Path<(i64, i64)>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<UpdateItemPlanning>,
) -> Result<Json<ProjectItemResponse>, AppError> {
    let actor = caller(&state, &headers).await?;
    let (item, metadata) = planning::update_item(
        &state.db,
        actor.actor(query.organization_id),
        id,
        item_id,
        body.expected_version,
        body.field_values,
        body.iteration_id,
    )
    .await?;
    Ok(Json(item_with_planning(item, Some(metadata))))
}
