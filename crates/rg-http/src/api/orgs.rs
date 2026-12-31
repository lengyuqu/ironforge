//! REST API handlers for organizations and teams.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::AppState;

/// Helper to record audit log (fire-and-forget).
#[allow(clippy::too_many_arguments)]
async fn record_audit(
    db: &sea_orm::DatabaseConnection,
    user_id: i64,
    username: &str,
    action: &str,
    resource_type: Option<&str>,
    resource_id: Option<i64>,
    resource_name: Option<&str>,
    headers: &HeaderMap,
    details: Option<serde_json::Value>,
) {
    let (ip_address, user_agent) = crate::api::audit::extract_ip_and_ua(headers);

    let entry = rg_db::entities::audit_log::ActiveModel {
        id: sea_orm::NotSet,
        user_id: sea_orm::Set(Some(user_id)),
        username: sea_orm::Set(Some(username.to_string())),
        on_behalf_of_user_id: sea_orm::Set(None),
        action: sea_orm::Set(action.to_string()),
        resource_type: sea_orm::Set(resource_type.map(|s| s.to_string())),
        resource_id: sea_orm::Set(resource_id),
        resource_name: sea_orm::Set(resource_name.map(|s| s.to_string())),
        ip_address: sea_orm::Set(ip_address),
        user_agent: sea_orm::Set(user_agent),
        details: sea_orm::Set(
            crate::api::audit::with_access_token(headers, details).map(|v| v.to_string()),
        ),
        created_at: sea_orm::Set(chrono::Utc::now()),
    };

    if let Err(e) = rg_db::ops::audit_log_ops::insert(db, entry).await {
        tracing::error!(error = %e, "failed to record audit log");
    }
}

/// The actor's username for the audit entry.
///
/// The audit log records *who* did it; passing the organization's name (as
/// these handlers used to) makes the row name a resource the actor never was.
async fn actor_username(db: &sea_orm::DatabaseConnection, actor_id: i64) -> String {
    rg_db::ops::user_ops::find_by_id(db, actor_id)
        .await
        .ok()
        .flatten()
        .map(|user| user.username)
        .unwrap_or_default()
}

// ── Response types ───────────────────────────────────────────

#[derive(Serialize)]
struct OrgResponse {
    id: i64,
    name: String,
    display_name: Option<String>,
    description: Option<String>,
    owner_id: i64,
    visibility: String,
    created_at: String,
    updated_at: String,
}

#[derive(Serialize)]
struct OrgDetails {
    supports_ci_scopes: bool,
    #[serde(flatten)]
    org: OrgResponse,
    can_edit: bool,
    can_delete: bool,
}

#[derive(Serialize)]
struct OrgMemberResponse {
    id: i64,
    org_id: i64,
    user_id: i64,
    /// Resolved for display: clients only know numeric ids otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    role: String,
    created_at: String,
}

#[derive(Serialize)]
struct TeamResponse {
    id: i64,
    org_id: i64,
    name: String,
    description: Option<String>,
    permission: String,
    created_at: String,
    updated_at: String,
}

#[derive(Serialize)]
struct TeamMemberResponse {
    id: i64,
    team_id: i64,
    user_id: i64,
    role: String,
    created_at: String,
}

#[derive(Deserialize)]
pub struct CreateOrgRequest {
    name: String,
    display_name: Option<String>,
    description: Option<String>,
    visibility: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateOrgRequest {
    display_name: Option<String>,
    description: Option<String>,
    visibility: Option<String>,
}

#[derive(Deserialize)]
pub struct AddOrgMemberRequest {
    user_id: i64,
    role: Option<String>,
}

#[derive(Deserialize)]
pub struct CreateTeamRequest {
    name: String,
    description: Option<String>,
    permission: Option<String>,
}

#[derive(Deserialize)]
pub struct AddTeamMemberRequest {
    user_id: i64,
    role: Option<String>,
}

// ── Organization handlers ────────────────────────────────────

/// POST /api/v1/orgs
#[utoipa::path(
    post,
    path = "/orgs",
    tag = "Organizations",
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn create_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateOrgRequest>,
) -> impl IntoResponse {
    let user_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };
    let visibility = body.visibility.as_deref().unwrap_or("public");

    match rg_core::org::create_org(
        &state.db,
        &body.name,
        body.display_name.as_deref(),
        body.description.as_deref(),
        user_id,
        visibility,
    )
    .await
    {
        Ok(org) => {
            let username = actor_username(&state.db, user_id).await;
            let details = serde_json::json!({
                "name": body.name,
                "display_name": body.display_name,
                "visibility": visibility
            });
            record_audit(
                &state.db,
                user_id,
                &username,
                "org.create",
                Some("org"),
                Some(org.id),
                Some(&org.name),
                &headers,
                Some(details),
            )
            .await;

            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "id": org.id,
                    "name": org.name,
                    "display_name": org.display_name,
                    "visibility": org.visibility,
                })),
            )
                .into_response()
        }
        Err(e) => org_error(e).into_response(),
    }
}

/// GET /api/v1/orgs/:name
#[utoipa::path(
    get,
    path = "/orgs/{name}",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    // Private orgs are indistinguishable from missing ones for non-members.
    let actor_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    match rg_core::org::require_org_read(&state.db, &name, actor_id).await {
        Ok(org) => {
            let can_edit = match actor_id {
                Some(id) => match rg_core::org::can_admin_org(&state.db, org.id, id).await {
                    Ok(allowed) => allowed,
                    Err(error) => return org_error(error).into_response(),
                },
                None => false,
            };
            Json(OrgDetails {
                supports_ci_scopes: true,
                org: org_to_response(&org),
                can_edit,
                can_delete: actor_id == Some(org.owner_id),
            })
            .into_response()
        }
        Err(e) => match org_read_error(&e) {
            Some(error) => error.into_response(),
            None => AppError::not_found("organization not found").into_response(),
        },
    }
}

/// GET /api/v1/orgs
/// List organizations for the authenticated user.
#[utoipa::path(
    get,
    path = "/orgs",
    tag = "Organizations",
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_orgs(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let user_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };

    match rg_core::org::list_user_orgs(&state.db, user_id).await {
        Ok(orgs) => {
            let resp: Vec<OrgResponse> = orgs.iter().map(org_to_response).collect();
            Json(resp).into_response()
        }
        Err(e) => AppError::internal(e).into_response(),
    }
}

/// PATCH /api/v1/orgs/:name
#[utoipa::path(
    patch,
    path = "/orgs/{name}",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn update_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<UpdateOrgRequest>,
) -> impl IntoResponse {
    let user_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };
    let org = match rg_core::org::get_org_by_name(&state.db, &name).await {
        Ok(Some(o)) => o,
        Ok(None) => {
            return AppError::not_found("organization not found").into_response();
        }
        Err(e) => {
            return AppError::internal(e).into_response();
        }
    };

    match rg_core::org::update_org(
        &state.db,
        org.id,
        user_id,
        body.display_name.as_deref(),
        body.description.as_deref(),
        body.visibility.as_deref(),
    )
    .await
    {
        Ok(updated) => {
            let username = actor_username(&state.db, user_id).await;
            let details = serde_json::json!({
                "name": org.name,
                "display_name": body.display_name,
                "visibility": body.visibility
            });
            record_audit(
                &state.db,
                user_id,
                &username,
                "org.update",
                Some("org"),
                Some(org.id),
                Some(&org.name),
                &headers,
                Some(details),
            )
            .await;
            Json(org_to_response(&updated)).into_response()
        }
        Err(e) => org_error(e).into_response(),
    }
}

/// DELETE /api/v1/orgs/:name
#[utoipa::path(
    delete,
    path = "/orgs/{name}",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 409, description = "Organization still contains repositories", body = serde_json::Value),
    ),
)]
pub async fn delete_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let user_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };
    let org = match rg_core::org::get_org_by_name(&state.db, &name).await {
        Ok(Some(o)) => o,
        Ok(None) => {
            return AppError::not_found("organization not found").into_response();
        }
        Err(e) => {
            return AppError::internal(e).into_response();
        }
    };

    match rg_core::org::delete_org(&state.db, org.id, user_id).await {
        Ok(()) => {
            let username = actor_username(&state.db, user_id).await;
            let details = serde_json::json!({"name": org.name});
            record_audit(
                &state.db,
                user_id,
                &username,
                "org.delete",
                Some("org"),
                Some(org.id),
                Some(&org.name),
                &headers,
                Some(details),
            )
            .await;
            Json(serde_json::json!({"deleted": true})).into_response()
        }
        Err(e) => org_error(e).into_response(),
    }
}

// ── Organization Member handlers ────────────────────────────

/// GET /api/v1/orgs/:name/members
#[utoipa::path(
    get,
    path = "/orgs/{name}/members",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_org_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    // Team/member lists of a private org are not readable by non-members.
    let actor_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    let org = match rg_core::org::require_org_read(&state.db, &name, actor_id).await {
        Ok(o) => o,
        Err(e) => {
            return match org_read_error(&e) {
                Some(error) => error.into_response(),
                None => AppError::internal(e.to_string()).into_response(),
            };
        }
    };

    match rg_core::org::list_org_members(&state.db, org.id).await {
        Ok(members) => {
            let mut resp: Vec<OrgMemberResponse> = Vec::with_capacity(members.len());
            for m in members {
                let user = rg_db::ops::user_ops::find_by_id(&state.db, m.user_id)
                    .await
                    .ok()
                    .flatten();
                resp.push(OrgMemberResponse {
                    id: m.id,
                    org_id: m.org_id,
                    user_id: m.user_id,
                    username: user.as_ref().map(|u| u.username.clone()),
                    display_name: user.as_ref().and_then(|u| u.display_name.clone()),
                    role: m.role,
                    created_at: m.created_at.to_string(),
                });
            }
            Json(resp).into_response()
        }
        Err(e) => AppError::internal(e).into_response(),
    }
}

/// POST /api/v1/orgs/:name/members
#[utoipa::path(
    post,
    path = "/orgs/{name}/members",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn add_org_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<AddOrgMemberRequest>,
) -> impl IntoResponse {
    let actor_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };
    let org = match rg_core::org::get_org_by_name(&state.db, &name).await {
        Ok(Some(o)) => o,
        Ok(None) => {
            return AppError::not_found("organization not found").into_response();
        }
        Err(e) => {
            return AppError::internal(e).into_response();
        }
    };

    let role = body.role.as_deref().unwrap_or("member");

    match rg_core::org::add_org_member(&state.db, org.id, actor_id, body.user_id, role).await {
        Ok(m) => {
            let username = actor_username(&state.db, actor_id).await;
            let details = serde_json::json!({
                "org_name": org.name,
                "added_user_id": body.user_id,
                "role": role
            });
            record_audit(
                &state.db,
                actor_id,
                &username,
                "org.add_member",
                Some("org"),
                Some(org.id),
                Some(&org.name),
                &headers,
                Some(details),
            )
            .await;
            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "id": m.id,
                    "org_id": m.org_id,
                    "user_id": m.user_id,
                    "role": m.role,
                })),
            )
                .into_response()
        }
        Err(e) => org_error(e).into_response(),
    }
}

/// DELETE /api/v1/orgs/:name/members/:user_id
#[utoipa::path(
    delete,
    path = "/orgs/{name}/members/{user_id}",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("user_id" = i64, Path, description = "user_id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn remove_org_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, user_id)): Path<(String, i64)>,
) -> impl IntoResponse {
    let actor_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required").into_response();
        }
    };
    let org = match rg_core::org::get_org_by_name(&state.db, &name).await {
        Ok(Some(o)) => o,
        Ok(None) => {
            return AppError::not_found("organization not found").into_response();
        }
        Err(e) => {
            return AppError::internal(e).into_response();
        }
    };

    match rg_core::org::remove_org_member(&state.db, org.id, actor_id, user_id).await {
        Ok(()) => {
            let username = actor_username(&state.db, actor_id).await;
            let details = serde_json::json!({
                "org_name": org.name,
                "removed_user_id": user_id
            });
            record_audit(
                &state.db,
                actor_id,
                &username,
                "org.remove_member",
                Some("org"),
                Some(org.id),
                Some(&org.name),
                &headers,
                Some(details),
            )
            .await;
            Json(serde_json::json!({"removed": true})).into_response()
        }
        Err(e) => org_error(e).into_response(),
    }
}

// ── Team handlers ────────────────────────────────────────────

/// POST /api/v1/orgs/:name/teams
#[utoipa::path(
    post,
    path = "/orgs/{name}/teams",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn create_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<CreateTeamRequest>,
) -> impl IntoResponse {
    let Some(actor_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    let org = match rg_core::org::get_org_by_name(&state.db, &name).await {
        Ok(Some(o)) => o,
        Ok(None) => {
            return AppError::not_found("organization not found").into_response();
        }
        Err(e) => {
            return AppError::internal(e).into_response();
        }
    };

    let permission = body.permission.as_deref().unwrap_or("read");

    match rg_core::org::create_team(
        &state.db,
        org.id,
        actor_id,
        &body.name,
        body.description.as_deref(),
        permission,
    )
    .await
    {
        Ok(team) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": team.id,
                "org_id": team.org_id,
                "name": team.name,
                "permission": team.permission,
            })),
        )
            .into_response(),
        Err(e) => org_error(e).into_response(),
    }
}

/// GET /api/v1/orgs/:name/teams
#[utoipa::path(
    get,
    path = "/orgs/{name}/teams",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_org_teams(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let actor_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    let org = match rg_core::org::require_org_read(&state.db, &name, actor_id).await {
        Ok(o) => o,
        Err(e) => {
            return match org_read_error(&e) {
                Some(error) => error.into_response(),
                None => AppError::internal(e.to_string()).into_response(),
            };
        }
    };

    match rg_core::org::list_org_teams(&state.db, org.id).await {
        Ok(teams) => {
            let resp: Vec<TeamResponse> = teams
                .into_iter()
                .map(|t| TeamResponse {
                    id: t.id,
                    org_id: t.org_id,
                    name: t.name,
                    description: t.description,
                    permission: t.permission,
                    created_at: t.created_at.to_string(),
                    updated_at: t.updated_at.to_string(),
                })
                .collect();
            Json(resp).into_response()
        }
        Err(e) => AppError::internal(e).into_response(),
    }
}

/// GET /api/v1/orgs/:name/teams/:team_id
#[utoipa::path(
    get,
    path = "/orgs/{name}/teams/{team_id}",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("team_id" = i64, Path, description = "team_id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, team_id)): Path<(String, i64)>,
) -> impl IntoResponse {
    // The path carries the org name; the team must actually belong to it, and
    // a private org's teams are not visible to non-members.
    let actor_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    let org = match rg_core::org::require_org_read(&state.db, &name, actor_id).await {
        Ok(org) => org,
        Err(e) => {
            return match org_read_error(&e) {
                Some(error) => error.into_response(),
                None => AppError::internal(e.to_string()).into_response(),
            };
        }
    };
    match rg_core::org::get_team(&state.db, team_id).await {
        Ok(Some(t)) if t.org_id == org.id => Json(TeamResponse {
            id: t.id,
            org_id: t.org_id,
            name: t.name,
            description: t.description,
            permission: t.permission,
            created_at: t.created_at.to_string(),
            updated_at: t.updated_at.to_string(),
        })
        .into_response(),
        Ok(Some(_)) => AppError::not_found("team not found").into_response(),
        Ok(None) => AppError::not_found("team not found").into_response(),
        Err(e) => AppError::internal(e).into_response(),
    }
}

/// DELETE /api/v1/orgs/:name/teams/:team_id
#[utoipa::path(
    delete,
    path = "/orgs/{name}/teams/{team_id}",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("team_id" = i64, Path, description = "team_id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn delete_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, team_id)): Path<(String, i64)>,
) -> impl IntoResponse {
    let Some(actor_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    if let Err(e) = require_team_in_org(&state, &name, team_id).await {
        return e.into_response();
    }
    match rg_core::org::delete_team(&state.db, team_id, actor_id).await {
        Ok(()) => Json(serde_json::json!({"deleted": true})).into_response(),
        Err(e) => org_error(e).into_response(),
    }
}

/// GET /api/v1/orgs/:name/teams/:team_id/members
#[utoipa::path(
    get,
    path = "/orgs/{name}/teams/{team_id}/members",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("team_id" = i64, Path, description = "team_id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_team_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, team_id)): Path<(String, i64)>,
) -> impl IntoResponse {
    let actor_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    let org = match rg_core::org::require_org_read(&state.db, &name, actor_id).await {
        Ok(org) => org,
        Err(e) => {
            return match org_read_error(&e) {
                Some(error) => error.into_response(),
                None => AppError::internal(e.to_string()).into_response(),
            };
        }
    };
    match rg_core::org::get_team(&state.db, team_id).await {
        Ok(Some(team)) if team.org_id == org.id => {}
        Ok(_) => return AppError::not_found("team not found").into_response(),
        Err(e) => return AppError::internal(e).into_response(),
    }
    match rg_core::org::list_team_members(&state.db, team_id).await {
        Ok(members) => {
            let resp: Vec<TeamMemberResponse> = members
                .into_iter()
                .map(|m| TeamMemberResponse {
                    id: m.id,
                    team_id: m.team_id,
                    user_id: m.user_id,
                    role: m.role,
                    created_at: m.created_at.to_string(),
                })
                .collect();
            Json(resp).into_response()
        }
        Err(e) => AppError::internal(e).into_response(),
    }
}

/// POST /api/v1/orgs/:name/teams/:team_id/members
#[utoipa::path(
    post,
    path = "/orgs/{name}/teams/{team_id}/members",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("team_id" = i64, Path, description = "team_id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn add_team_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, team_id)): Path<(String, i64)>,
    Json(body): Json<AddTeamMemberRequest>,
) -> impl IntoResponse {
    let Some(actor_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    if let Err(e) = require_team_in_org(&state, &name, team_id).await {
        return e.into_response();
    }
    let role = body.role.as_deref().unwrap_or("member");

    match rg_core::org::add_team_member(&state.db, team_id, actor_id, body.user_id, role).await {
        Ok(m) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": m.id,
                "team_id": m.team_id,
                "user_id": m.user_id,
                "role": m.role,
            })),
        )
            .into_response(),
        Err(e) => org_error(e).into_response(),
    }
}

/// DELETE /api/v1/orgs/:name/teams/:team_id/members/:user_id
#[utoipa::path(
    delete,
    path = "/orgs/{name}/teams/{team_id}/members/{user_id}",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("team_id" = i64, Path, description = "team_id"),
        ("user_id" = i64, Path, description = "user_id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn remove_team_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, team_id, user_id)): Path<(String, i64, i64)>,
) -> impl IntoResponse {
    let Some(actor_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    if let Err(e) = require_team_in_org(&state, &name, team_id).await {
        return e.into_response();
    }
    match rg_core::org::remove_team_member(&state.db, team_id, actor_id, user_id).await {
        Ok(()) => Json(serde_json::json!({"removed": true})).into_response(),
        Err(e) => org_error(e).into_response(),
    }
}

/// Request body for replacing a team repository mapping.
#[derive(Deserialize)]
pub struct SetTeamRepositoriesRequest {
    /// Repository IDs. An empty list restores org-wide access.
    #[serde(default)]
    pub repo_ids: Vec<i64>,
}

/// GET /api/v1/orgs/:name/teams/:team_id/repositories
///
/// Returns the repositories the team is explicitly mapped to. An empty list
/// means the team is unrestricted (org-wide).
#[utoipa::path(
    get,
    path = "/orgs/{name}/teams/{team_id}/repositories",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("team_id" = i64, Path, description = "team_id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
    ),
)]
pub async fn list_team_repositories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, team_id)): Path<(String, i64)>,
) -> impl IntoResponse {
    let actor_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    let org = match rg_core::org::require_org_read(&state.db, &name, actor_id).await {
        Ok(org) => org,
        Err(e) => {
            return match org_read_error(&e) {
                Some(error) => error.into_response(),
                None => AppError::internal(e.to_string()).into_response(),
            };
        }
    };
    match rg_core::org::get_team(&state.db, team_id).await {
        Ok(Some(team)) if team.org_id == org.id => {}
        Ok(_) => return AppError::not_found("team not found").into_response(),
        Err(e) => return AppError::internal(e).into_response(),
    }
    match rg_core::org::list_team_repositories(&state.db, team_id).await {
        Ok(repo_ids) => Json(serde_json::json!({ "repo_ids": repo_ids })).into_response(),
        Err(e) => org_error(e).into_response(),
    }
}

/// PUT /api/v1/orgs/:name/teams/:team_id/repositories
///
/// Replaces the mapping. An empty `repo_ids` restores the historical org-wide
/// behaviour for the team.
#[utoipa::path(
    put,
    path = "/orgs/{name}/teams/{team_id}/repositories",
    tag = "Organizations",
    params(
        ("name" = String, Path, description = "name"),
        ("team_id" = i64, Path, description = "team_id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn set_team_repositories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, team_id)): Path<(String, i64)>,
    Json(body): Json<SetTeamRepositoriesRequest>,
) -> impl IntoResponse {
    let Some(actor_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    if let Err(e) = require_team_in_org(&state, &name, team_id).await {
        return e.into_response();
    }
    match rg_core::org::set_team_repositories(&state.db, team_id, actor_id, &body.repo_ids).await {
        Ok(()) => Json(serde_json::json!({ "repo_ids": body.repo_ids })).into_response(),
        Err(e) => org_error(e).into_response(),
    }
}

// ── Helpers ──────────────────────────────────────────────────

/// Map an org service error to the matching HTTP status.
///
/// The org service returns typed [`rg_core::error::CoreError`] variants, so the
/// status code comes from the error *kind* rather than from its message text.
fn org_error(error: rg_core::error::CoreError) -> AppError {
    AppError::from(error)
}

/// Ensure `team_id` exists and belongs to the organization named in the path.
///
/// The team routes are nested under `/orgs/{name}/teams/{team_id}`; ignoring
/// `name` would let a caller reach another org's team through the wrong path.
async fn require_team_in_org(
    state: &AppState,
    org_name: &str,
    team_id: i64,
) -> Result<(), AppError> {
    let org = rg_core::org::get_org_by_name(&state.db, org_name)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::not_found("organization not found"))?;
    let team = rg_core::org::get_team(&state.db, team_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::not_found("team not found"))?;
    if team.org_id != org.id {
        return Err(AppError::not_found("team not found"));
    }
    Ok(())
}

/// Map an org-read error for a public endpoint: a private org the caller may
/// not see is reported as missing, so org names are not enumerable.
fn org_read_error(error: &rg_core::error::CoreError) -> Option<AppError> {
    match error {
        rg_core::error::CoreError::Forbidden(_) | rg_core::error::CoreError::NotFound(_) => {
            Some(AppError::not_found("organization not found"))
        }
        _ => None,
    }
}

fn org_to_response(org: &rg_db::entities::organization::Model) -> OrgResponse {
    OrgResponse {
        id: org.id,
        name: org.name.clone(),
        display_name: org.display_name.clone(),
        description: org.description.clone(),
        owner_id: org.owner_id,
        visibility: org.visibility.clone(),
        created_at: org.created_at.to_string(),
        updated_at: org.updated_at.to_string(),
    }
}
