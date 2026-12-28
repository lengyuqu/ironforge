//! Organization project capabilities, role grants and source-object links.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rg_core::project::{access, service, ProjectError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::ToSchema;

use super::projects::{caller, OrganizationScopeQuery, RemoveProjectItemQuery};
use crate::{error::AppError, AppState};

#[derive(Debug, Deserialize)]
pub struct CapabilitiesQuery {
    organization: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectCapabilities {
    pub organization_projects: bool,
    pub project_planning: bool,
    pub project_search: bool,
    pub project_drafts: bool,
    pub project_structure_copy: bool,
    pub project_lifecycle: bool,
    pub project_presentation: bool,
    pub project_item_query: bool,
    /// Number planning fields with exact decimal string values.
    pub project_number_fields: bool,
    /// OR, prefix negation, explicit AND and numeric conditions in item queries.
    pub project_item_boolean_query: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<i64>,
}

#[utoipa::path(
    get, path = "/projects/capabilities/organization", tag = "Projects",
    params(("organization" = Option<String>, Query, description = "Resolve an organization name as a member")),
    responses(
        (status = 200, body = ProjectCapabilities),
        (status = 403, description = "Organization membership required"),
        (status = 404, description = "Organization not found")
    )
)]
pub async fn capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<CapabilitiesQuery>,
) -> Result<Json<ProjectCapabilities>, AppError> {
    let caller = caller(&state, &headers).await?;
    let organization_id = match query.organization.as_deref() {
        Some(name) => Some(
            access::resolve_organization(&state.db, caller.actor(None), name)
                .await
                .map_err(|error| match error {
                    ProjectError::NotFound(_) => AppError::coded(
                        StatusCode::NOT_FOUND,
                        "ORGANIZATION_NOT_FOUND",
                        "organization not found",
                    ),
                    other => other.into(),
                })?
                .id,
        ),
        None => None,
    };
    Ok(Json(ProjectCapabilities {
        organization_projects: true,
        project_planning: true,
        project_search: true,
        project_drafts: true,
        project_structure_copy: true,
        project_lifecycle: true,
        project_presentation: true,
        project_item_query: true,
        project_number_fields: true,
        project_item_boolean_query: true,
        organization_id,
    }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectMemberRole {
    pub username: String,
    pub role: String,
    pub inherited: bool,
}

impl From<access::MemberRole> for ProjectMemberRole {
    fn from(row: access::MemberRole) -> Self {
        Self {
            username: row.username,
            role: row.role.as_str().into(),
            inherited: row.inherited,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetProjectRole {
    pub role: String,
    pub expected_version: i64,
}

#[utoipa::path(
    get, path = "/projects/{id}/roles", tag = "Projects",
    params(("id" = i64, Path), ("organization_id" = i64, Query)),
    responses((status = 200, body = [ProjectMemberRole]), (status = 403))
)]
pub async fn list_roles(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
) -> Result<Json<Vec<ProjectMemberRole>>, AppError> {
    let caller = caller(&state, &headers).await?;
    let roles = access::roles(&state.db, caller.actor(query.organization_id), id).await?;
    Ok(Json(
        roles.into_iter().map(ProjectMemberRole::from).collect(),
    ))
}

#[utoipa::path(
    put, path = "/projects/{id}/roles/{member}", tag = "Projects",
    params(("id" = i64, Path), ("member" = String, Path), ("organization_id" = i64, Query)),
    request_body = SetProjectRole,
    responses((status = 200, body = ProjectMemberRole), (status = 403), (status = 409))
)]
pub async fn put_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, member)): Path<(i64, String)>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(request): Json<SetProjectRole>,
) -> Result<Json<ProjectMemberRole>, AppError> {
    let caller = caller(&state, &headers).await?;
    let role = access::set_role(
        &state.db,
        caller.actor(query.organization_id),
        id,
        &member,
        Some(&request.role),
        request.expected_version,
    )
    .await?;
    let role = role.ok_or_else(|| AppError::internal("missing updated project role"))?;
    Ok(Json(role.into()))
}

#[utoipa::path(
    delete, path = "/projects/{id}/roles/{member}", tag = "Projects",
    params(
        ("id" = i64, Path), ("member" = String, Path), ("organization_id" = i64, Query),
        ("expected_version" = i64, Query)
    ),
    responses((status = 200, body = Value), (status = 403), (status = 409))
)]
pub async fn delete_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, member)): Path<(i64, String)>,
    Query(query): Query<RemoveProjectItemQuery>,
) -> Result<Json<Value>, AppError> {
    let caller = caller(&state, &headers).await?;
    let version = query
        .expected_version
        .ok_or_else(|| AppError::bad_request("expected_version is required"))?;
    access::set_role(
        &state.db,
        caller.actor(query.organization_id),
        id,
        &member,
        None,
        version,
    )
    .await?;
    Ok(Json(json!({"removed": true, "project_id": id})))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectObjectLink {
    pub project_id: i64,
    pub project_name: String,
    pub project_state: String,
    pub item_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<i64>,
}

#[utoipa::path(
    get, path = "/projects/links/{kind}/{object_id}", tag = "Projects",
    params(("kind" = String, Path, description = "issue or pr"), ("object_id" = i64, Path)),
    responses((status = 200, body = [ProjectObjectLink]))
)]
pub async fn object_links(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((kind, object_id)): Path<(String, i64)>,
) -> Result<Json<Vec<ProjectObjectLink>>, AppError> {
    let caller = caller(&state, &headers).await?;
    let links = service::object_links(&state.db, caller.actor(None), &kind, object_id).await?;
    Ok(Json(
        links
            .into_iter()
            .map(|link| ProjectObjectLink {
                project_id: link.project_id,
                project_name: link.project_name,
                project_state: link.project_state,
                item_id: link.item_id,
                organization_id: link.organization_id,
            })
            .collect(),
    ))
}
