//! Project associations, templates and recoverable deletion.

use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use rg_core::project::{access::Role, lifecycle};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::projects::{
    caller, project_response, project_with_stats, OrganizationScopeQuery, ProjectListResponse,
    ProjectResponse, ProjectVersionRequest,
};
use crate::{
    error::AppError,
    pagination::{PaginationMeta, PaginationParams},
    AppState,
};

#[derive(Debug, Deserialize)]
pub struct DeletedQuery {
    organization_id: Option<i64>,
    id: Option<i64>,
    #[serde(flatten)]
    pagination: PaginationParams,
}

#[derive(Debug, Deserialize)]
pub struct DeleteQuery {
    organization_id: Option<i64>,
    expected_version: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TemplateRequest {
    is_template: bool,
    expected_version: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    Repository,
    Team,
}

impl From<lifecycle::LinkKind> for LinkKind {
    fn from(value: lifecycle::LinkKind) -> Self {
        match value {
            lifecycle::LinkKind::Repository => Self::Repository,
            lifecycle::LinkKind::Team => Self::Team,
        }
    }
}

impl From<LinkKind> for lifecycle::LinkKind {
    fn from(value: LinkKind) -> Self {
        match value {
            LinkKind::Repository => Self::Repository,
            LinkKind::Team => Self::Team,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct LinkQuery {
    organization_id: Option<i64>,
    kind: LinkKind,
    target: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LinkResponse {
    kind: LinkKind,
    target_id: i64,
    target: String,
}

impl From<lifecycle::Link> for LinkResponse {
    fn from(link: lifecycle::Link) -> Self {
        Self {
            kind: link.kind.into(),
            target_id: link.target_id,
            target: link.target,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LinkChangeResponse {
    link: LinkResponse,
    changed: bool,
}

#[utoipa::path(
    get, path = "/projects/deleted", tag = "Projects",
    params(("organization_id" = Option<i64>, Query), ("id" = Option<i64>, Query),
           ("page" = Option<u64>, Query), ("per_page" = Option<u64>, Query)),
    responses((status = 200, body = ProjectListResponse), (status = 403))
)]
pub async fn list_deleted(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DeletedQuery>,
) -> Result<Json<ProjectListResponse>, AppError> {
    let caller = caller(&state, &headers).await?;
    let pagination = query.pagination.clamp();
    let (projects, total) = lifecycle::list_deleted(
        &state.db,
        caller.actor(query.organization_id),
        query.id,
        (pagination.page - 1).saturating_mul(pagination.per_page),
        pagination.per_page,
    )
    .await?;
    Ok(Json(ProjectListResponse {
        data: projects
            .into_iter()
            .map(|row| project_response(row, 0, Default::default(), Some(Role::Manager)))
            .collect(),
        pagination: PaginationMeta::from_params(&pagination, total),
    }))
}

#[utoipa::path(
    delete, path = "/projects/{id}", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query), ("expected_version" = i64, Query)),
    responses((status = 200, body = ProjectResponse), (status = 403), (status = 404), (status = 409))
)]
pub async fn delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<DeleteQuery>,
) -> Result<Json<ProjectResponse>, AppError> {
    let caller = caller(&state, &headers).await?;
    let row = lifecycle::set_deleted(
        &state.db,
        caller.actor(query.organization_id),
        id,
        true,
        query.expected_version,
    )
    .await?;
    Ok(Json(project_response(
        row,
        0,
        Default::default(),
        Some(Role::Manager),
    )))
}

#[utoipa::path(
    post, path = "/projects/{id}/restore", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = ProjectVersionRequest,
    responses((status = 200, body = ProjectResponse), (status = 403), (status = 404), (status = 409))
)]
pub async fn restore_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<ProjectVersionRequest>,
) -> Result<Json<ProjectResponse>, AppError> {
    let caller = caller(&state, &headers).await?;
    let actor = caller.actor(query.organization_id);
    let row = lifecycle::set_deleted(&state.db, actor, id, false, body.expected_version).await?;
    Ok(Json(project_with_stats(&state, actor, row).await?))
}

#[utoipa::path(
    put, path = "/projects/{id}/template", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    request_body = TemplateRequest,
    responses((status = 200, body = ProjectResponse), (status = 403), (status = 404), (status = 409))
)]
pub async fn set_template(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<TemplateRequest>,
) -> Result<Json<ProjectResponse>, AppError> {
    let caller = caller(&state, &headers).await?;
    let actor = caller.actor(query.organization_id);
    let row = lifecycle::set_template(
        &state.db,
        actor,
        id,
        body.is_template,
        body.expected_version,
    )
    .await?;
    Ok(Json(project_with_stats(&state, actor, row).await?))
}

#[utoipa::path(
    get, path = "/projects/{id}/links", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query)),
    responses((status = 200, body = [LinkResponse]), (status = 404))
)]
pub async fn list_links(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
) -> Result<Json<Vec<LinkResponse>>, AppError> {
    let caller = caller(&state, &headers).await?;
    let links = lifecycle::list_links(&state.db, caller.actor(query.organization_id), id).await?;
    Ok(Json(links.into_iter().map(LinkResponse::from).collect()))
}

#[utoipa::path(
    put, path = "/projects/{id}/links", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query),
           ("kind" = LinkKind, Query), ("target" = String, Query)),
    responses((status = 200, body = LinkChangeResponse), (status = 403), (status = 404))
)]
pub async fn add_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<LinkQuery>,
) -> Result<Json<LinkChangeResponse>, AppError> {
    change_link(&state, &headers, id, query, true).await
}

#[utoipa::path(
    delete, path = "/projects/{id}/links", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = Option<i64>, Query),
           ("kind" = LinkKind, Query), ("target" = String, Query)),
    responses((status = 200, body = LinkChangeResponse), (status = 403), (status = 404))
)]
pub async fn remove_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<LinkQuery>,
) -> Result<Json<LinkChangeResponse>, AppError> {
    change_link(&state, &headers, id, query, false).await
}

async fn change_link(
    state: &AppState,
    headers: &HeaderMap,
    id: i64,
    query: LinkQuery,
    linked: bool,
) -> Result<Json<LinkChangeResponse>, AppError> {
    let caller = caller(state, headers).await?;
    let change = lifecycle::set_link(
        &state.db,
        caller.actor(query.organization_id),
        id,
        query.kind.into(),
        &query.target,
        linked,
    )
    .await?;
    Ok(Json(LinkChangeResponse {
        link: change.link.into(),
        changed: change.changed,
    }))
}
