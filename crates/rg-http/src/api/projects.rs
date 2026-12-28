//! Cross-repository project REST API.
//!
//! Projects belong to a personal or organization namespace (`/api/v1/projects`):
//!
//!   POST   /projects                       — create project
//!   GET    /projects                       — list own projects (paginated)
//!   GET    /projects/{id}                  — view project with visible totals
//!   PATCH  /projects/{id}                  — edit project details (versioned)
//!   POST   /projects/{id}/close            — close project (versioned)
//!   POST   /projects/{id}/reopen           — reopen project (versioned)
//!
//!   GET    /projects/{id}/items            — paginated visible items + stats
//!   POST   /projects/{id}/items            — add an issue/PR by owner/repo,
//!                                            type and number (version 1)
//!   GET    /projects/{id}/items/{item_id}  — view one visible item
//!   PATCH  /projects/{id}/items/{item_id}  — edit status/note (versioned)
//!   DELETE /projects/{id}/items/{item_id}?expected_version=N — remove
//!
//! Item reads/writes always re-evaluate the source repository's current
//! visibility; repository rename/transfer only changes the reported path,
//! while deletion, path reuse and revoked access hide the item and exclude it
//! from every count and status statistic.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::{DateTime, Utc};
use rg_core::project::access::{self, Actor, Role};
use rg_core::project::planning;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::api::auth::extract_claims;
use crate::error::AppError;
use crate::pagination::{PaginationMeta, PaginationParams};
use crate::AppState;

#[path = "project_item_query.rs"]
mod item_query;

// ── Request DTOs ─────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub struct OrganizationScopeQuery {
    pub organization_id: Option<i64>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProjectRequest {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub(super) fn deserialize_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProjectRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Omit to leave unchanged; send `null` (or an empty string) to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_string"
    )]
    pub description: Option<Option<String>>,
    /// Markdown text. Omit to leave unchanged, or send null to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_string"
    )]
    pub readme: Option<Option<String>>,
    /// `private` or `organization`. Personal projects are always private.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    pub expected_version: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ProjectVersionRequest {
    pub expected_version: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddProjectItemRequest {
    /// Source repository as `owner/name` (current owner or organization).
    pub repo: String,
    /// `issue` or `pr`
    #[serde(rename = "type")]
    pub object_type: String,
    /// Issue or pull-request number in that repository.
    pub number: i64,
    /// Stable object ID expected at this number; mismatch refuses the write.
    #[serde(default)]
    pub expected_object_id: Option<i64>,
    /// `todo` (default), `in_progress` or `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProjectItemRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Omit to leave unchanged; send `null` (or an empty string) to clear.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_string"
    )]
    pub note: Option<Option<String>>,
    pub expected_version: i64,
    #[serde(default)]
    pub archived: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ListProjectsQuery {
    pub organization_id: Option<i64>,
    pub search: Option<String>,
    /// `open`, `closed` or `all` (default)
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub templates: bool,
    #[serde(flatten)]
    pub pagination: PaginationParams,
}

#[derive(Debug, Deserialize)]
pub struct ListProjectItemsQuery {
    pub organization_id: Option<i64>,
    pub query: Option<String>,
    pub search: Option<String>,
    /// `todo`, `in_progress` or `done`
    #[serde(default)]
    pub status: Option<String>,
    /// `issue` or `pr`
    #[serde(rename = "type", default)]
    pub object_type: Option<String>,
    /// Current `owner/name` of a source repository
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub object_state: Option<String>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(flatten)]
    pub pagination: PaginationParams,
}

#[derive(Debug, Default, Deserialize)]
pub struct RemoveProjectItemQuery {
    pub organization_id: Option<i64>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

// ── Response DTOs ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StatusCountsDto {
    pub todo: u64,
    pub in_progress: u64,
    pub done: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectResponse {
    pub id: i64,
    pub owner_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_edit_items: Option<bool>,
    pub name: String,
    pub description: Option<String>,
    pub readme: Option<String>,
    /// `private` or `organization`.
    pub visibility: String,
    /// `open` or `closed`
    pub state: String,
    #[serde(default)]
    pub is_template: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
    /// Visible items only (after source visibility filtering).
    pub item_count: u64,
    /// Visible item counts per built-in status.
    pub status_counts: StatusCountsDto,
    pub supports_item_filters: bool,
    pub supports_stable_item_write: bool,
    pub supports_item_archive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectItemResponse {
    pub id: i64,
    pub project_id: i64,
    /// Stable database id of the source repository.
    pub source_repo_id: i64,
    /// Current owner (user or organization) of the source repository.
    pub repo_owner: String,
    /// Current name of the source repository.
    pub repo_name: String,
    /// `issue` or `pr`
    pub object_type: String,
    /// Stable database id of the source issue or pull request.
    pub object_id: i64,
    /// Current issue/PR number in the source repository.
    pub number: i64,
    pub title: String,
    /// Current source issue/PR state (`open`, `closed`, `merged`, …).
    pub object_state: String,
    /// Built-in project status: `todo`, `in_progress` or `done`.
    pub status: String,
    pub note: Option<String>,
    /// Custom values by key, with number values encoded as exact decimal strings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_values: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration_id: Option<i64>,
    pub archived: bool,
    pub version: i64,
    pub created_by: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProjectListResponse {
    pub data: Vec<ProjectResponse>,
    pub pagination: PaginationMeta,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProjectItemsResponse {
    pub data: Vec<ProjectItemResponse>,
    pub pagination: PaginationMeta,
    /// Matching visible items for a query or advanced filter. Otherwise all visible project items.
    pub item_count: u64,
    /// Per-status counts over the same visible items as item_count.
    pub status_counts: StatusCountsDto,
}

// ── Helpers ──────────────────────────────────────────────────────────────

pub(super) struct Caller {
    actor_id: i64,
    token_id: Option<i64>,
    /// Repository allow-list of the personal access token, if limited.
    allow_repos: Option<Vec<String>>,
}

/// Authenticate the request and recover the PAT's repository allow-list (a
/// login session or an unrestricted token has none). The allow-list is
/// re-checked per item against the repository's current path.
impl Caller {
    pub(super) fn actor(&self, organization_id: Option<i64>) -> Actor<'_> {
        Actor {
            id: self.actor_id,
            organization_id,
            token_id: self.token_id,
            allow_repos: self.allow_repos.as_deref(),
        }
    }
}

pub(super) async fn caller(state: &AppState, headers: &HeaderMap) -> Result<Caller, AppError> {
    let claims = extract_claims(headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let actor_id: i64 = claims
        .sub
        .parse()
        .map_err(|_| AppError::unauthorized("authentication required"))?;
    let Some(token_id) = claims.tid else {
        return Ok(Caller {
            actor_id,
            token_id: None,
            allow_repos: None,
        });
    };
    let token = rg_db::ops::token_ops::find_by_id(&state.db, token_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::forbidden("access token is no longer valid"))?;
    let expired = token
        .expires_at
        .is_some_and(|expires_at| expires_at < Utc::now());
    if expired || token.user_id != actor_id {
        return Err(AppError::forbidden("access token is no longer valid"));
    }
    Ok(Caller {
        actor_id,
        token_id: Some(token_id),
        allow_repos: token
            .repo_allowlist
            .as_deref()
            .map(rg_core::auth::pat_scope::parse_repo_allowlist),
    })
}

fn rfc3339(value: DateTime<Utc>) -> String {
    value.to_rfc3339()
}

fn counts_dto(counts: rg_core::project::StatusCounts) -> StatusCountsDto {
    StatusCountsDto {
        todo: counts.todo,
        in_progress: counts.in_progress,
        done: counts.done,
    }
}

pub(super) fn project_response(
    project: rg_db::entities::project::Model,
    item_count: u64,
    counts: rg_core::project::StatusCounts,
    role: Option<Role>,
) -> ProjectResponse {
    ProjectResponse {
        id: project.id,
        owner_id: project.owner_id,
        organization_id: project.organization_id,
        project_role: project
            .organization_id
            .and(role.map(|role| role.as_str().into())),
        can_edit_items: project
            .organization_id
            .and(role.map(|role| project.deleted_at.is_none() && role >= Role::Editor)),
        name: project.name,
        description: project.description,
        readme: project.readme,
        visibility: if project.organization_id.is_some()
            && project.visibility == rg_core::project::VISIBILITY_ORGANIZATION
        {
            project.visibility
        } else {
            rg_core::project::VISIBILITY_PRIVATE.into()
        },
        state: project.state,
        is_template: project.is_template,
        deleted_at: project.deleted_at.map(rfc3339),
        version: project.version,
        created_at: rfc3339(project.created_at),
        updated_at: rfc3339(project.updated_at),
        item_count,
        status_counts: counts_dto(counts),
        supports_item_filters: true,
        supports_stable_item_write: true,
        supports_item_archive: true,
    }
}

pub(super) async fn project_with_stats(
    state: &AppState,
    actor: Actor<'_>,
    project: rg_db::entities::project::Model,
) -> Result<ProjectResponse, AppError> {
    let (count, counts) =
        rg_core::project::service::project_stats(&state.db, actor, project.id).await?;
    let role = access::role_for(&state.db, actor, &project)
        .await?
        .ok_or_else(|| AppError::forbidden("project access denied"))?;
    Ok(project_response(project, count, counts, Some(role)))
}

pub(super) fn item_with_planning(
    entry: rg_core::project::VisibleItem,
    planning: Option<planning::ItemPlanning>,
) -> ProjectItemResponse {
    let iteration_id = planning.as_ref().and_then(|planning| planning.iteration_id);
    ProjectItemResponse {
        id: entry.item.id,
        project_id: entry.item.project_id,
        source_repo_id: entry.item.source_repo_id,
        repo_owner: entry.repo.owner,
        repo_name: entry.repo.name,
        object_type: entry.item.object_type,
        object_id: entry.item.object_id,
        number: entry.object_number,
        title: entry.object_title,
        object_state: entry.object_state,
        status: entry.item.status,
        note: entry.item.note,
        archived: entry.item.archived,
        field_values: planning.map(|planning| planning.field_values),
        iteration_id,
        version: entry.item.version,
        created_by: entry.item.created_by,
        created_at: rfc3339(entry.item.created_at),
        updated_at: rfc3339(entry.item.updated_at),
    }
}

async fn item_response(
    state: &AppState,
    entry: rg_core::project::VisibleItem,
) -> Result<ProjectItemResponse, AppError> {
    let mut planning = planning::for_visible_items(&state.db, std::slice::from_ref(&entry)).await?;
    let metadata = planning.remove(&entry.item.id);
    Ok(item_with_planning(entry, metadata))
}

pub(super) fn search_term(raw: Option<&str>) -> Result<Option<&str>, AppError> {
    let term = raw.map(str::trim);
    if term.is_some_and(|term| term.is_empty() || term.chars().count() > 200) {
        return Err(AppError::bad_request(
            "search must contain 1 to 200 characters",
        ));
    }
    Ok(term)
}

pub(super) fn split_repo(repo: &str) -> Result<(String, String), AppError> {
    let Some((owner, name)) = repo.split_once('/') else {
        return Err(AppError::bad_request(
            "repo must be formatted as owner/name".to_string(),
        ));
    };
    if owner.is_empty() || name.is_empty() || name.contains('/') || owner.contains('/') {
        return Err(AppError::bad_request(
            "repo must be formatted as owner/name".to_string(),
        ));
    }
    Ok((owner.to_string(), name.to_string()))
}

// ── Project handlers ─────────────────────────────────────────────────────

#[utoipa::path(
    post,
    path = "/projects",
    tag = "Projects",
    params(("organization_id" = Option<i64>, Query, description = "Organization namespace")),
    request_body = CreateProjectRequest,
    responses(
        (status = 201, description = "Created", body = ProjectResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
    ),
)]
pub async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<CreateProjectRequest>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let project = rg_core::project::service::create_project(
        &state.db,
        caller.actor(query.organization_id),
        &body.name,
        body.description.as_deref(),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(project_response(
            project,
            0,
            Default::default(),
            Some(Role::Manager),
        )),
    ))
}

#[utoipa::path(
    get,
    path = "/projects",
    tag = "Projects",
    params(
        ("organization_id" = Option<i64>, Query, description = "Organization namespace"),
        ("state" = Option<String>, Query, description = "open (default all), closed or all"),
        ("templates" = Option<bool>, Query, description = "Only show visible templates"),
        ("search" = Option<String>, Query, description = "Match visible project names and descriptions"),
        ("page" = Option<u64>, Query, description = "Page number (1-based, default 1)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (default 20, max 100)"),
    ),
    responses(
        (status = 200, description = "Own projects with visible item totals", body = ProjectListResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
    ),
)]
pub async fn list_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListProjectsQuery>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let pagination = query.pagination.clamp();
    let state_filter =
        rg_core::project::service::parse_project_state_filter(query.state.as_deref())?;
    let (projects, total) = rg_core::project::service::list_projects(
        &state.db,
        caller.actor(query.organization_id),
        state_filter,
        query.templates,
        search_term(query.search.as_deref())?,
        (pagination.page - 1).saturating_mul(pagination.per_page),
        pagination.per_page,
    )
    .await?;
    let mut data = Vec::with_capacity(projects.len());
    for project in projects {
        data.push(project_with_stats(&state, caller.actor(query.organization_id), project).await?);
    }
    Ok(Json(ProjectListResponse {
        data,
        pagination: PaginationMeta::from_params(&pagination, total),
    }))
}

#[utoipa::path(
    get,
    path = "/projects/{id}",
    tag = "Projects",
    params(("id" = i64, Path, description = "Project id"),
        ("organization_id" = Option<i64>, Query, description = "Organization namespace")),
    responses(
        (status = 200, description = "Project with visible totals", body = ProjectResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
    ),
)]
pub async fn get_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let project = rg_core::project::service::get_project(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
    )
    .await?;
    Ok(Json(
        project_with_stats(&state, caller.actor(query.organization_id), project).await?,
    ))
}

#[utoipa::path(
    patch,
    path = "/projects/{id}",
    tag = "Projects",
    params(("id" = i64, Path, description = "Project id"),
        ("organization_id" = Option<i64>, Query, description = "Organization namespace")),
    request_body = UpdateProjectRequest,
    responses(
        (status = 200, description = "Updated", body = ProjectResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
        (status = 409, description = "VERSION_CONFLICT", body = crate::error::ErrorResponse),
    ),
)]
pub async fn update_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<UpdateProjectRequest>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let project = rg_core::project::service::update_project(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        rg_core::project::service::EditProject {
            name: body.name.as_deref(),
            description: body.description.as_ref().map(|value| value.as_deref()),
            readme: body.readme.as_ref().map(|value| value.as_deref()),
            visibility: body.visibility.as_deref(),
        },
        body.expected_version,
    )
    .await?;
    Ok(Json(
        project_with_stats(&state, caller.actor(query.organization_id), project).await?,
    ))
}

#[utoipa::path(
    post,
    path = "/projects/{id}/close",
    tag = "Projects",
    params(("id" = i64, Path, description = "Project id"),
        ("organization_id" = Option<i64>, Query, description = "Organization namespace")),
    request_body = ProjectVersionRequest,
    responses(
        (status = 200, description = "Closed", body = ProjectResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
        (status = 409, description = "VERSION_CONFLICT", body = crate::error::ErrorResponse),
    ),
)]
pub async fn close_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<ProjectVersionRequest>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let project = rg_core::project::service::set_project_state(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        true,
        body.expected_version,
    )
    .await?;
    Ok(Json(
        project_with_stats(&state, caller.actor(query.organization_id), project).await?,
    ))
}

#[utoipa::path(
    post,
    path = "/projects/{id}/reopen",
    tag = "Projects",
    params(("id" = i64, Path, description = "Project id"),
        ("organization_id" = Option<i64>, Query, description = "Organization namespace")),
    request_body = ProjectVersionRequest,
    responses(
        (status = 200, description = "Reopened", body = ProjectResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
        (status = 409, description = "VERSION_CONFLICT", body = crate::error::ErrorResponse),
    ),
)]
pub async fn reopen_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<ProjectVersionRequest>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let project = rg_core::project::service::set_project_state(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        false,
        body.expected_version,
    )
    .await?;
    Ok(Json(
        project_with_stats(&state, caller.actor(query.organization_id), project).await?,
    ))
}

// ── Item handlers ────────────────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/projects/{id}/items",
    tag = "Projects",
    params(
        ("search" = Option<String>, Query, description = "Match titles, notes and field values of visible items"),
        ("query" = Option<String>, Query, description = "Combine predicates with OR, implicit or explicit AND, and prefix negation (-). Negation binds first, then AND, then OR. Use field:KEY:VALUE for number comparisons, inclusive ranges or empty. Maximum 1000 characters and 32 terms and operators for advanced queries. Counts reflect visible matches before pagination."),
        ("organization_id" = Option<i64>, Query, description = "Organization namespace"),
        ("id" = i64, Path, description = "Project id"),
        ("status" = Option<String>, Query, description = "todo, in_progress or done"),
        ("type" = Option<String>, Query, description = "issue or pr"),
        ("repo" = Option<String>, Query, description = "Current owner/name of a source repository"),
        ("assignee" = Option<String>, Query, description = "Assignee username or @me"),
        ("label" = Option<String>, Query, description = "Exact label name"),
        ("object_state" = Option<String>, Query, description = "open, closed or merged"),
        ("archived" = Option<bool>, Query, description = "Project item archive flag"),
        ("page" = Option<u64>, Query, description = "Page number (1-based, default 1)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (default 20, max 100)"),
    ),
    responses(
        (status = 200, description = "Visible items with post-visibility totals", body = ProjectItemsResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
    ),
)]
pub async fn list_project_items(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<i64>,
    Query(query): Query<ListProjectItemsQuery>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let pagination = query.pagination.clamp();
    let mut filter = rg_core::project::ItemFilter {
        search: search_term(query.search.as_deref())?.map(str::to_owned),
        status: match query.status.as_deref() {
            None | Some("") | Some("all") => None,
            Some(raw) => Some(rg_core::project::service::normalize_status(raw).ok_or_else(
                || {
                    AppError::bad_request(format!(
                        "invalid status '{raw}'; expected todo, in_progress or done"
                    ))
                },
            )?),
        },
        object_type: match query.object_type.as_deref() {
            None | Some("") | Some("all") => None,
            Some(raw) => Some(
                rg_core::project::service::normalize_object_type(raw).ok_or_else(|| {
                    AppError::bad_request(format!("invalid type '{raw}'; expected issue or pr"))
                })?,
            ),
        },
        repo: match query.repo.as_deref().filter(|value| !value.is_empty()) {
            None => None,
            Some(raw) => Some(split_repo(raw)?),
        },
        assignee: query.assignee.filter(|v| !v.is_empty()),
        label: query.label.filter(|v| !v.is_empty()),
        object_state: match query.object_state.as_deref() {
            None | Some("all") => None,
            Some("open" | "closed" | "merged") => query.object_state.clone(),
            Some(_) => {
                return Err(AppError::bad_request(
                    "object_state must be open, closed, merged or all".to_string(),
                ))
            }
        },
        archived: query.archived,
        ..Default::default()
    };
    if let Some(query) = query.query {
        item_query::apply(&mut filter, &query)?;
    }
    let page = rg_core::project::service::list_items(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        &filter,
        (pagination.page - 1).saturating_mul(pagination.per_page),
        pagination.per_page,
    )
    .await?;
    let mut planning = planning::for_visible_items(&state.db, &page.items).await?;
    let data = page
        .items
        .into_iter()
        .map(|item| {
            let metadata = planning.remove(&item.item.id);
            item_with_planning(item, metadata)
        })
        .collect();
    Ok(Json(ProjectItemsResponse {
        data,
        pagination: PaginationMeta::from_params(&pagination, page.total),
        item_count: page.status_counts.total(),
        status_counts: counts_dto(page.status_counts),
    }))
}

#[utoipa::path(
    post,
    path = "/projects/{id}/items",
    tag = "Projects",
    params(("id" = i64, Path, description = "Project id"),
        ("organization_id" = Option<i64>, Query, description = "Organization namespace")),
    request_body = AddProjectItemRequest,
    responses(
        (status = 201, description = "Added", body = ProjectItemResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden or source repository not visible", body = crate::error::ErrorResponse),
        (status = 404, description = "Project, repository or object not found", body = crate::error::ErrorResponse),
        (status = 409, description = "PROJECT_CLOSED or ITEM_ALREADY_EXISTS", body = crate::error::ErrorResponse),
    ),
)]
pub async fn add_project_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project_id): Path<i64>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<AddProjectItemRequest>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let (owner, name) = split_repo(&body.repo)?;
    let entry = rg_core::project::service::add_item(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        &owner,
        &name,
        &body.object_type,
        body.number,
        body.expected_object_id,
        body.status.as_deref(),
        body.note.as_deref(),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(item_response(&state, entry).await?),
    ))
}

#[utoipa::path(
    get,
    path = "/projects/{id}/items/{item_id}",
    tag = "Projects",
    params(
        ("organization_id" = Option<i64>, Query, description = "Organization namespace"),
        ("id" = i64, Path, description = "Project id"),
        ("item_id" = i64, Path, description = "Project item id"),
    ),
    responses(
        (status = 200, description = "Visible item", body = ProjectItemResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
    ),
)]
pub async fn get_project_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, item_id)): Path<(i64, i64)>,
    Query(query): Query<OrganizationScopeQuery>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let entry = rg_core::project::service::get_item(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        item_id,
    )
    .await?;
    Ok(Json(item_response(&state, entry).await?))
}

#[utoipa::path(
    patch,
    path = "/projects/{id}/items/{item_id}",
    tag = "Projects",
    params(
        ("organization_id" = Option<i64>, Query, description = "Organization namespace"),
        ("id" = i64, Path, description = "Project id"),
        ("item_id" = i64, Path, description = "Project item id"),
    ),
    request_body = UpdateProjectItemRequest,
    responses(
        (status = 200, description = "Updated", body = ProjectItemResponse),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found or source no longer visible", body = crate::error::ErrorResponse),
        (status = 409, description = "VERSION_CONFLICT or PROJECT_CLOSED", body = crate::error::ErrorResponse),
    ),
)]
pub async fn update_project_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, item_id)): Path<(i64, i64)>,
    Query(query): Query<OrganizationScopeQuery>,
    Json(body): Json<UpdateProjectItemRequest>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let entry = rg_core::project::service::update_item(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        item_id,
        body.status.as_deref(),
        body.note.as_ref().map(|value| value.as_deref()),
        body.archived,
        body.expected_version,
    )
    .await?;
    Ok(Json(item_response(&state, entry).await?))
}

#[utoipa::path(
    delete,
    path = "/projects/{id}/items/{item_id}",
    tag = "Projects",
    params(
        ("organization_id" = Option<i64>, Query, description = "Organization namespace"),
        ("id" = i64, Path, description = "Project id"),
        ("item_id" = i64, Path, description = "Project item id"),
        ("expected_version" = i64, Query, description = "Version last read for this item"),
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 400, description = "Bad request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found or source no longer visible", body = crate::error::ErrorResponse),
        (status = 409, description = "VERSION_CONFLICT or PROJECT_CLOSED", body = crate::error::ErrorResponse),
    ),
)]
pub async fn remove_project_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project_id, item_id)): Path<(i64, i64)>,
    Query(query): Query<RemoveProjectItemQuery>,
) -> Result<impl IntoResponse, AppError> {
    let caller = caller(&state, &headers).await?;
    let expected_version = query
        .expected_version
        .ok_or_else(|| AppError::bad_request("expected_version is required".to_string()))?;
    rg_core::project::service::remove_item(
        &state.db,
        caller.actor(query.organization_id),
        project_id,
        item_id,
        expected_version,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
