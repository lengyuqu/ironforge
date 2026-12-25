//! Admin REST API handlers.
//!
//! All endpoints require is_admin=true on the authenticated user.
//!
//! GET    /api/v1/admin/users          -- list all users (paginated)
//! POST   /api/v1/admin/users          -- create a local user
//! GET    /api/v1/admin/users/:id      -- get a single user
//! PATCH  /api/v1/admin/users/:id      -- update user (display_name, bio, is_admin, is_active)
//! DELETE /api/v1/admin/users/:id      -- delete a user
//! GET    /api/v1/admin/orgs           -- list all organizations
//! GET    /api/v1/admin/orgs/:name     -- get an organization
//! DELETE /api/v1/admin/orgs/:name     -- delete an organization
//! GET    /api/v1/admin/repos          -- list live repositories across the instance

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::Deserialize;

use super::auth::extract_user_id;
use crate::error::AppError;
use crate::pagination::{PaginatedResponse, PaginationParams};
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

// ── Request / Response types ────────────────────────────────────────

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateUserRequest {
    username: String,
    email: String,
    #[schema(write_only, format = Password)]
    password: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateUserRequest {
    /// Tri-state: absent leaves the stored value alone, JSON `null` clears it,
    /// a string replaces it. serde's own `Option<String>` maps absent and
    /// `null` to the same `None`, so an administrator could never clear a
    /// display name or bio — the request looked like "leave it alone".
    #[serde(default, deserialize_with = "crate::api::issues::de_clearable_str")]
    pub display_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::api::issues::de_clearable_str")]
    pub bio: Option<Option<String>>,
    pub is_admin: Option<bool>,
    pub is_active: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum RepositoryVisibility {
    Public,
    Private,
}

#[derive(Deserialize)]
pub struct ListRepositoriesQuery {
    q: Option<String>,
    visibility: Option<RepositoryVisibility>,
    #[serde(flatten)]
    pagination: PaginationParams,
}

// ── Admin middleware: require is_admin ────────────────────────────────

/// Extract the current user ID from cookie or Bearer token and verify is_admin=true.
/// Returns None if not authenticated or not an admin.
pub(crate) async fn require_admin(state: &AppState, headers: &HeaderMap) -> Option<i64> {
    let user_id = extract_user_id(headers, &state.jwt_secret)?;
    let user = rg_db::ops::user_ops::find_by_id(&state.db, user_id)
        .await
        .ok()??;
    if user.is_admin {
        Some(user_id)
    } else {
        None
    }
}

// ── User management endpoints ─────────────────────────────────────────

/// GET /api/v1/admin/users
#[utoipa::path(
    get,
    path = "/admin/users",
    tag = "Admin",
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<PaginationParams>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    let params = params.clamp();
    match rg_core::user::service::list_users_admin(&state.db, params.offset(), params.limit()).await
    {
        Ok(paginated) => {
            let resp = PaginatedResponse::new(paginated.users, &params, paginated.total as u64);
            (StatusCode::OK, Json(resp)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// POST /api/v1/admin/users
#[utoipa::path(
    post,
    path = "/admin/users",
    tag = "Admin",
    request_body = CreateUserRequest,
    responses(
        (status = 201, description = "Local user created", body = serde_json::Value),
        (status = 400, description = "Invalid user details", body = serde_json::Value),
        (status = 403, description = "Admin required", body = serde_json::Value),
        (status = 409, description = "Username or email already registered", body = serde_json::Value),
    ),
)]
pub async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateUserRequest>,
) -> impl IntoResponse {
    let Some(current_id) = require_admin(&state, &headers).await else {
        return AppError::forbidden("admin required").into_response();
    };
    match rg_core::user::service::create_user_admin(
        &state.db,
        &body.username,
        &body.email,
        &body.password,
    )
    .await
    {
        Ok(user) => {
            record_audit(
                &state.db,
                current_id,
                "",
                "admin.create_user",
                Some("user"),
                Some(user.id),
                Some(&user.username),
                &headers,
                None,
            )
            .await;
            (StatusCode::CREATED, Json(user)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/admin/users/:id
#[utoipa::path(
    get,
    path = "/admin/users/{id}",
    tag = "Admin",
    params(
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    match rg_core::user::service::get_user_by_id(&state.db, user_id).await {
        Ok(Some(user)) => (StatusCode::OK, Json(serde_json::json!(user))).into_response(),
        Ok(None) => AppError::not_found("user not found").into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// PATCH /api/v1/admin/users/:id
#[utoipa::path(
    patch,
    path = "/admin/users/{id}",
    tag = "Admin",
    params(
        ("id" = i64, Path, description = "id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "User not found", body = serde_json::Value),
    ),
)]
pub async fn update_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
    Json(body): Json<UpdateUserRequest>,
) -> impl IntoResponse {
    let current_id = match require_admin(&state, &headers).await {
        Some(id) => id,
        None => return AppError::forbidden("admin required").into_response(),
    };
    // An administrator dropping its own privileges or deactivating itself
    // cannot undo it; require another administrator to make the change.
    if current_id == user_id && (body.is_admin == Some(false) || body.is_active == Some(false)) {
        return AppError::bad_request(
            "you cannot remove your own administrator rights or deactivate yourself; ask another administrator",
        )
        .into_response();
    }
    // The audit trail records what was asked for, not the resolved value.
    let display_name_for_audit = body.display_name.clone().flatten();
    let display_name = body.display_name;
    let bio = body.bio;
    let is_admin = body.is_admin;
    let is_active = body.is_active;
    match rg_core::user::service::update_user_admin(
        &state.db,
        user_id,
        display_name,
        bio,
        is_admin,
        is_active,
    )
    .await
    {
        Ok(user) => {
            // Deactivation must take effect immediately (#5): bump
            // token_version so all of the target's session JWTs die now,
            // not when they happen to expire.
            if is_active == Some(false) {
                if let Err(e) = rg_db::ops::user_ops::bump_token_version(&state.db, user_id).await {
                    tracing::error!(user_id, error = %e, "failed to bump token version on deactivation");
                    return AppError::internal("failed to deactivate user").into_response();
                }
            }
            let actor_username = rg_db::ops::user_ops::find_by_id(&state.db, current_id)
                .await
                .ok()
                .flatten()
                .map(|actor| actor.username)
                .unwrap_or_default();
            let details = serde_json::json!({
                "target_user_id": user_id,
                "display_name": display_name_for_audit,
                "is_admin": is_admin,
                "is_active": is_active
            });
            record_audit(
                &state.db,
                current_id,
                &actor_username,
                "admin.update_user",
                Some("user"),
                Some(user_id),
                Some(user.username.as_str()),
                &headers,
                Some(details),
            )
            .await;
            (StatusCode::OK, Json(serde_json::json!(user))).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// POST /api/v1/admin/users/:id/unlock
#[utoipa::path(
    post,
    path = "/admin/users/{id}/unlock",
    tag = "Admin",
    params(("id" = i64, Path, description = "User ID")),
    responses(
        (status = 200, description = "Login failures and lock cleared", body = serde_json::Value),
        (status = 403, description = "Admin required", body = serde_json::Value),
        (status = 404, description = "User not found", body = serde_json::Value),
    ),
)]
pub async fn unlock_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
) -> impl IntoResponse {
    let current_id = match require_admin(&state, &headers).await {
        Some(id) => id,
        None => return AppError::forbidden("admin required").into_response(),
    };
    let target = match rg_db::ops::user_ops::find_by_id(&state.db, user_id).await {
        Ok(Some(user)) => user,
        Ok(None) => return AppError::not_found("user not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    let actor_username = rg_db::ops::user_ops::find_by_id(&state.db, current_id)
        .await
        .ok()
        .flatten()
        .map(|user| user.username)
        .unwrap_or_default();
    match rg_db::ops::user_ops::reset_login_failures(&state.db, user_id).await {
        Ok(updated) => {
            record_audit(
                &state.db,
                current_id,
                &actor_username,
                "admin.unlock_user",
                Some("user"),
                Some(user_id),
                Some(&target.username),
                &headers,
                Some(serde_json::json!({
                    "previous_login_attempts": target.login_attempts,
                    "previous_locked_until": target.locked_until,
                })),
            )
            .await;
            let response: rg_core::user::service::UserInfo = updated.into();
            (StatusCode::OK, Json(serde_json::json!(response))).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

/// DELETE /api/v1/admin/users/:id
#[utoipa::path(
    delete,
    path = "/admin/users/{id}",
    tag = "Admin",
    params(
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "User not found", body = serde_json::Value),
    ),
)]
pub async fn delete_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<i64>,
) -> impl IntoResponse {
    let current_id = match require_admin(&state, &headers).await {
        Some(id) => id,
        None => return AppError::forbidden("admin required").into_response(),
    };
    if current_id == user_id {
        return AppError::bad_request("cannot delete your own account").into_response();
    }
    match rg_core::user::service::delete_user(&state.db, &state.repo_root, user_id).await {
        Ok(()) => {
            let actor_username = rg_db::ops::user_ops::find_by_id(&state.db, current_id)
                .await
                .ok()
                .flatten()
                .map(|actor| actor.username)
                .unwrap_or_default();
            let details = serde_json::json!({"deleted_user_id": user_id});
            record_audit(
                &state.db,
                current_id,
                &actor_username,
                "admin.delete_user",
                Some("user"),
                Some(user_id),
                None,
                &headers,
                Some(details),
            )
            .await;
            (StatusCode::OK, Json(serde_json::json!({"deleted": true}))).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── Organization management endpoints ────────────────────────────────

/// GET /api/v1/admin/orgs
#[utoipa::path(
    get,
    path = "/admin/orgs",
    tag = "Admin",
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_orgs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<PaginationParams>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    let params = params.clamp();
    match rg_db::ops::org_ops::list_all_orgs(&state.db, params.offset(), params.limit()).await {
        Ok((orgs, total)) => {
            let resp: Vec<_> = orgs.iter().map(org_response).collect();
            let page = PaginatedResponse::new(resp, &params, total as u64);
            (StatusCode::OK, Json(page)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/admin/repos
#[utoipa::path(
    get,
    path = "/admin/repos",
    tag = "Admin",
    params(
        ("q" = Option<String>, Query, description = "Case-insensitive search by owner, repository name or owner/name"),
        ("visibility" = Option<String>, Query, description = "public or private"),
        ("page" = Option<u64>, Query, description = "Page number"),
        ("per_page" = Option<u64>, Query, description = "Number of repositories per page"),
    ),
    responses(
        (status = 200, description = "Paginated repository inventory", body = serde_json::Value),
        (status = 403, description = "Admin required", body = serde_json::Value),
    ),
)]
pub async fn list_repositories(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ListRepositoriesQuery>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    let query = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    if query.is_some_and(|q| q.chars().count() > 200) {
        return AppError::bad_request("repository search must be at most 200 characters")
            .into_response();
    }
    let is_private = params
        .visibility
        .map(|visibility| matches!(visibility, RepositoryVisibility::Private));
    let pagination = params.pagination.clamp();
    let offset = (pagination.page - 1).saturating_mul(pagination.limit());
    match rg_db::ops::repo_ops::list_inventory(
        &state.db,
        query,
        is_private,
        offset,
        pagination.limit(),
    )
    .await
    {
        Ok((repos, total)) => {
            Json(PaginatedResponse::new(repos, &pagination, total)).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[derive(Deserialize)]
pub struct ListPackageInventoryQuery {
    q: Option<String>,
    format: Option<String>,
    #[serde(flatten)]
    pagination: PaginationParams,
}

/// Search published package versions and OCI tags across all repositories.
#[utoipa::path(
    get,
    path = "/admin/packages",
    tag = "Admin",
    params(
        ("q" = Option<String>, Query, description = "Case-insensitive package or repository search"),
        ("format" = Option<String>, Query, description = "Registry format, including docker"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Paginated package version and container tag inventory", body = serde_json::Value),
        (status = 403, description = "Admin required"),
    ),
)]
pub async fn list_package_inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ListPackageInventoryQuery>,
) -> Result<
    Json<PaginatedResponse<rg_db::ops::package_inventory_ops::PackageInventoryEntry>>,
    AppError,
> {
    if require_admin(&state, &headers).await.is_none() {
        return Err(AppError::forbidden("admin required"));
    }
    let query = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    if query.is_some_and(|q| q.chars().count() > 200) {
        return Err(AppError::bad_request(
            "package search must be at most 200 characters",
        ));
    }
    let format = params
        .format
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase);
    if format.as_ref().is_some_and(|format| format.len() > 64) {
        return Err(AppError::bad_request(
            "package format must be at most 64 bytes",
        ));
    }
    let pagination = params.pagination.clamp();
    let limit = pagination.limit();
    let offset = (pagination.page - 1).saturating_mul(limit);
    let (rows, total) = rg_db::ops::package_inventory_ops::list_inventory(
        &state.db,
        query,
        format.as_deref(),
        offset,
        limit,
    )
    .await?;
    Ok(Json(PaginatedResponse::new(rows, &pagination, total)))
}

/// GET /api/v1/admin/orgs/:name
#[utoipa::path(
    get,
    path = "/admin/orgs/{name}",
    tag = "Admin",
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
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    match rg_core::org::get_org_by_name(&state.db, &name).await {
        Ok(Some(org)) => {
            (StatusCode::OK, Json(serde_json::json!(org_response(&org)))).into_response()
        }
        Ok(None) => AppError::not_found("organization not found").into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// DELETE /api/v1/admin/orgs/:name
#[utoipa::path(
    delete,
    path = "/admin/orgs/{name}",
    tag = "Admin",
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
    let current_id = match require_admin(&state, &headers).await {
        Some(id) => id,
        None => return AppError::forbidden("admin required").into_response(),
    };
    match rg_core::org::get_org_by_name(&state.db, &name).await {
        // An instance admin may delete any organization; the service only lets
        // the owner do so, so act on the owner's behalf. (This used to pass the
        // org id as the requesting user id, which only worked when the two ids
        // happened to coincide and otherwise surfaced as a 500.)
        Ok(Some(org)) => match rg_core::org::delete_org(&state.db, org.id, org.owner_id).await {
            Ok(()) => {
                let details = serde_json::json!({"org_name": org.name});
                record_audit(
                    &state.db,
                    current_id,
                    "",
                    "admin.delete_org",
                    Some("org"),
                    Some(org.id),
                    Some(&org.name),
                    &headers,
                    Some(details),
                )
                .await;
                (StatusCode::OK, Json(serde_json::json!({"deleted": true}))).into_response()
            }
            Err(e) => AppError::from(e).into_response(),
        },
        Ok(None) => AppError::not_found("organization not found").into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── SSO Provider Management ─────────────────────────────────────

/// GET /api/v1/admin/sso/providers
#[utoipa::path(
    get,
    path = "/admin/sso/providers",
    tag = "Admin",
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized"),
    ),
)]
pub async fn list_sso_providers(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    match rg_db::ops::sso_provider_ops::list_all(&state.db).await {
        Ok(providers) => {
            let list: Vec<_> = providers.iter().map(sso_provider_response).collect();
            (StatusCode::OK, Json(serde_json::json!(list))).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/admin/sso/providers/{id}
#[utoipa::path(
    get,
    path = "/admin/sso/providers/{id}",
    tag = "Admin",
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "Success"),
        (status = 401, description = "Unauthorized"),
    ),
)]
pub async fn get_sso_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    match rg_db::ops::sso_provider_ops::find_by_id(&state.db, id).await {
        Ok(Some(p)) => (StatusCode::OK, Json(sso_provider_response(&p))).into_response(),
        Ok(None) => AppError::not_found("SSO provider not found").into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpsertSsoProviderRequest {
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub provider_type: String,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub discovery_url: Option<String>,
    pub scopes: Option<String>,
    pub ldap_host: Option<String>,
    pub ldap_port: Option<i32>,
    pub ldap_bind_dn: Option<String>,
    pub ldap_bind_password: Option<String>,
    pub ldap_base_dn: Option<String>,
    pub ldap_user_filter: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    pub icon_url: Option<String>,
}

/// Body of `PUT /admin/sso/providers/{id}/ldap-group-sync`.
///
/// All three values move together: sending all three `None` disables group
/// sync, sending a partial set is rejected. That is the same all-or-nothing
/// rule the S3 backend uses, for the same reason — a half-configuration syncs
/// nothing and looks like a broken feature weeks later.
#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct LdapGroupSyncRequest {
    /// Group search base DN.
    #[serde(default)]
    pub base_dn: Option<String>,
    /// Group filter, e.g. `(objectClass=groupOfNames)`.
    #[serde(default)]
    pub filter: Option<String>,
    /// Organization whose teams the group names refer to.
    #[serde(default)]
    pub team_org_id: Option<i64>,
}

fn validate_ldap_group_sync(body: &LdapGroupSyncRequest) -> Result<(), String> {
    let present = [
        body.base_dn.as_deref().filter(|v| !v.trim().is_empty()),
        body.filter.as_deref().filter(|v| !v.trim().is_empty()),
    ]
    .into_iter()
    .flatten()
    .count();
    let none_at_all = present == 0 && body.team_org_id.is_none();
    if none_at_all {
        return Ok(());
    }
    if body
        .base_dn
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
    {
        return Err("group sync needs a base DN".into());
    }
    if body
        .filter
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
    {
        return Err("group sync needs a group filter".into());
    }
    if body.team_org_id.is_none() {
        return Err("group sync needs a target organization".into());
    }
    Ok(())
}

fn validate_ldap_provider_request(
    body: &UpsertSsoProviderRequest,
    has_stored_password: bool,
) -> Result<(), String> {
    if body.provider_type != "ldap" {
        return Ok(());
    }
    if body
        .ldap_port
        .is_some_and(|port| !(1..=65_535).contains(&port))
    {
        return Err("LDAP port must be between 1 and 65535".into());
    }
    if body
        .ldap_user_filter
        .as_deref()
        .is_some_and(|filter| !filter.contains("{username}"))
    {
        return Err("LDAP user filter must contain '{username}'".into());
    }
    if !body.enabled {
        return Ok(());
    }
    for (value, name) in [
        (body.ldap_host.as_deref(), "host"),
        (body.ldap_bind_dn.as_deref(), "bind DN"),
        (body.ldap_base_dn.as_deref(), "base DN"),
    ] {
        if value.is_none_or(|value| value.trim().is_empty()) {
            return Err(format!(
                "LDAP {name} is required when the provider is enabled"
            ));
        }
    }
    let supplied_password = body
        .ldap_bind_password
        .as_deref()
        .is_some_and(|password| !password.is_empty());
    if !has_stored_password && !supplied_password {
        return Err("LDAP bind password is required when the provider is enabled".into());
    }
    Ok(())
}

/// POST /api/v1/admin/sso/providers
#[utoipa::path(
    post,
    path = "/admin/sso/providers",
    tag = "Admin",
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created"),
        (status = 400, description = "Invalid provider configuration"),
        (status = 401, description = "Unauthorized"),
        (status = 409, description = "A provider with this slug already exists"),
    ),
)]
pub async fn create_sso_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<UpsertSsoProviderRequest>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }

    let pt = if body.provider_type.is_empty() {
        "oauth2"
    } else {
        &body.provider_type
    };
    if let Err(error) = validate_ldap_provider_request(&body, false) {
        return AppError::bad_request(error).into_response();
    }

    // Encrypt secrets before storing
    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let client_secret_enc = match body
        .client_secret
        .as_ref()
        .filter(|s| !s.is_empty())
        .map(|s| rg_core::auth::encryption::encrypt(s, &enc_key))
        .transpose()
    {
        Ok(secret) => secret,
        Err(error) => return AppError::from(error).into_response(),
    };
    let ldap_password_enc = match body
        .ldap_bind_password
        .as_ref()
        .filter(|s| !s.is_empty())
        .map(|s| rg_core::auth::encryption::encrypt(s, &enc_key))
        .transpose()
    {
        Ok(secret) => secret,
        Err(error) => return AppError::from(error).into_response(),
    };

    match rg_db::ops::sso_provider_ops::upsert(
        &state.db,
        None,
        &body.name,
        &body.slug,
        pt,
        body.client_id.as_deref(),
        client_secret_enc.as_deref(),
        body.discovery_url.as_deref(),
        body.scopes.as_deref(),
        body.ldap_host.as_deref(),
        body.ldap_port,
        body.ldap_bind_dn.as_deref(),
        ldap_password_enc.as_deref(),
        body.ldap_base_dn.as_deref(),
        body.ldap_user_filter.as_deref(),
        body.enabled,
        body.icon_url.as_deref(),
    )
    .await
    {
        Ok(provider) => {
            (StatusCode::CREATED, Json(sso_provider_response(&provider))).into_response()
        }
        Err(e) => sso_write_error(e).into_response(),
    }
}

/// PATCH /api/v1/admin/sso/providers/{id}
#[utoipa::path(
    patch,
    path = "/admin/sso/providers/{id}",
    tag = "Admin",
    params(("id" = i64, Path)),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated"),
        (status = 401, description = "Unauthorized"),
    ),
)]
pub async fn update_sso_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<UpsertSsoProviderRequest>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }

    let pt = if body.provider_type.is_empty() {
        "oauth2"
    } else {
        &body.provider_type
    };

    let existing_provider = match rg_db::ops::sso_provider_ops::find_by_id(&state.db, id).await {
        Ok(Some(provider)) => provider,
        Ok(None) => return AppError::not_found("SSO provider not found").into_response(),
        Err(e) => return AppError::from(e).into_response(),
    };
    if let Err(error) =
        validate_ldap_provider_request(&body, existing_provider.ldap_bind_password_enc.is_some())
    {
        return AppError::bad_request(error).into_response();
    }

    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let client_secret_enc = match body
        .client_secret
        .as_ref()
        .filter(|s| !s.is_empty())
        .map(|s| rg_core::auth::encryption::encrypt(s, &enc_key))
        .transpose()
    {
        Ok(secret) => secret.or(existing_provider.client_secret_enc),
        Err(error) => return AppError::from(error).into_response(),
    };
    let ldap_password_enc = match body
        .ldap_bind_password
        .as_ref()
        .filter(|s| !s.is_empty())
        .map(|s| rg_core::auth::encryption::encrypt(s, &enc_key))
        .transpose()
    {
        Ok(secret) => secret.or(existing_provider.ldap_bind_password_enc),
        Err(error) => return AppError::from(error).into_response(),
    };

    match rg_db::ops::sso_provider_ops::upsert(
        &state.db,
        Some(id),
        &body.name,
        &body.slug,
        pt,
        body.client_id.as_deref(),
        client_secret_enc.as_deref(),
        body.discovery_url.as_deref(),
        body.scopes.as_deref(),
        body.ldap_host.as_deref(),
        body.ldap_port,
        body.ldap_bind_dn.as_deref(),
        ldap_password_enc.as_deref(),
        body.ldap_base_dn.as_deref(),
        body.ldap_user_filter.as_deref(),
        body.enabled,
        body.icon_url.as_deref(),
    )
    .await
    {
        Ok(provider) => (StatusCode::OK, Json(sso_provider_response(&provider))).into_response(),
        Err(e) => sso_write_error(e).into_response(),
    }
}

/// PUT /api/v1/admin/sso/providers/{id}/ldap-group-sync
///
/// Configure (or clear) the LDAP group → team mapping. Separate from the
/// provider edit so changing a bind password cannot silently drop it.
#[utoipa::path(
    put,
    path = "/admin/sso/providers/{id}/ldap-group-sync",
    tag = "Admin",
    params(("id" = i64, Path)),
    request_body = LdapGroupSyncRequest,
    responses(
        (status = 200, description = "Group sync configuration saved", body = serde_json::Value),
        (status = 400, description = "Partial configuration, non-LDAP provider, or unknown org", body = serde_json::Value),
        (status = 403, description = "Admin required", body = serde_json::Value),
        (status = 404, description = "Provider not found", body = serde_json::Value),
    ),
)]
pub async fn set_sso_provider_ldap_group_sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<LdapGroupSyncRequest>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    if let Err(message) = validate_ldap_group_sync(&body) {
        return AppError::bad_request(message).into_response();
    }

    let provider = match rg_db::ops::sso_provider_ops::find_by_id(&state.db, id).await {
        Ok(Some(provider)) => provider,
        Ok(None) => return AppError::not_found("SSO provider not found").into_response(),
        Err(e) => return AppError::internal(e).into_response(),
    };
    if provider.provider_type != "ldap" {
        return AppError::bad_request("group sync applies to LDAP providers only").into_response();
    }

    // The org must exist: a typo here would make the sync report every group as
    // unmatched, which looks like a directory problem.
    if let Some(org_id) = body.team_org_id {
        match rg_db::ops::org_ops::get_org(&state.db, org_id).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return AppError::bad_request("target organization not found").into_response()
            }
            Err(e) => return AppError::internal(e).into_response(),
        }
    }

    let base_dn = body
        .base_dn
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let filter = body
        .filter
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    match rg_db::ops::sso_provider_ops::set_ldap_group_sync(
        &state.db,
        id,
        base_dn,
        filter,
        body.team_org_id,
    )
    .await
    {
        Ok(updated) => Json(serde_json::json!({
            "id": updated.id,
            "ldap_group_base_dn": updated.ldap_group_base_dn,
            "ldap_group_filter": updated.ldap_group_filter,
            "ldap_group_team_org_id": updated.ldap_group_team_org_id,
        }))
        .into_response(),
        Err(e) => AppError::internal(e).into_response(),
    }
}
/// POST /api/v1/admin/sso/providers/{id}/test
#[utoipa::path(
    post,
    path = "/admin/sso/providers/{id}/test",
    tag = "Admin",
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "Provider connection succeeded", body = serde_json::Value),
        (status = 400, description = "Provider is not LDAP or connection failed", body = serde_json::Value),
        (status = 403, description = "Admin required", body = serde_json::Value),
    ),
)]

pub async fn test_sso_provider_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    let provider = match rg_db::ops::sso_provider_ops::find_by_id(&state.db, id).await {
        Ok(Some(provider)) => provider,
        Ok(None) => return AppError::not_found("SSO provider not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    if provider.provider_type != "ldap" {
        return AppError::bad_request("connection testing is only supported for LDAP providers")
            .into_response();
    }
    match rg_core::user::service::test_ldap_provider_connection(&provider, &state.jwt_secret).await
    {
        Ok(()) => Json(serde_json::json!({
            "ok": true,
            "message": "LDAP connection and service bind succeeded"
        }))
        .into_response(),
        Err(error) => {
            tracing::warn!(provider_id = provider.id, %error, "LDAP provider connection test failed");
            AppError::bad_request("LDAP connection test failed; check server logs for details")
                .into_response()
        }
    }
}

/// DELETE /api/v1/admin/sso/providers/{id}
#[utoipa::path(
    delete,
    path = "/admin/sso/providers/{id}",
    tag = "Admin",
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "Deleted"),
        (status = 401, description = "Unauthorized"),
    ),
)]
pub async fn delete_sso_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    let provider = match rg_db::ops::sso_provider_ops::find_by_id(&state.db, id).await {
        Ok(Some(provider)) => provider,
        Ok(None) => return AppError::not_found("SSO provider not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    let linked_identities = if provider.provider_type == "ldap" {
        rg_db::ops::user_ops::count_by_ldap_provider(&state.db, id).await
    } else {
        rg_db::ops::oauth_account_ops::count_by_provider(&state.db, &provider.slug)
            .await
            .map_err(anyhow::Error::from)
    };
    match linked_identities {
        Ok(0) => {}
        Ok(_) => {
            return AppError::bad_request(
                "provider has linked identities; disable it instead of deleting it",
            )
            .into_response();
        }
        Err(error) => return AppError::from(error).into_response(),
    }
    match rg_db::ops::sso_provider_ops::delete_by_id(&state.db, id).await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({"deleted": true}))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── SSO Helpers ──────────────────────────────────────────────────

/// Classify a failed provider insert/update: the unique slug index is the one
/// failure the caller can fix; anything else is a storage problem and must not
/// echo driver text to the client.
fn sso_write_error(error: sea_orm::DbErr) -> AppError {
    if matches!(
        error.sql_err(),
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
    ) {
        return AppError::conflict("an SSO provider with this slug already exists");
    }
    AppError::from(error)
}

fn sso_provider_response(p: &rg_db::entities::sso_provider::Model) -> serde_json::Value {
    serde_json::json!({
        "id": p.id,
        "name": p.name,
        "slug": p.slug,
        "provider_type": p.provider_type,
        "client_id": p.client_id,
        "discovery_url": p.discovery_url,
        "scopes": p.scopes,
        "ldap_host": p.ldap_host,
        "ldap_port": p.ldap_port,
        "ldap_bind_dn": p.ldap_bind_dn,
        "ldap_base_dn": p.ldap_base_dn,
        "ldap_user_filter": p.ldap_user_filter,
        "enabled": p.enabled,
        "icon_url": p.icon_url,
        "created_at": p.created_at.to_string(),
        "updated_at": p.updated_at.to_string(),
    })
}

/// GET /api/v1/admin/settings — returns current instance settings.
#[utoipa::path(
    get,
    path = "/admin/settings",
    tag = "Admin",
    responses(
        (status = 200, description = "Current instance settings", body = serde_json::Value),
        (status = 401, description = "Admin access required"),
    ),
)]
pub async fn get_settings(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    let settings = crate::instance::get_settings();
    (StatusCode::OK, Json(serde_json::json!(settings))).into_response()
}

/// PATCH /api/v1/admin/settings — update instance settings (maintenance mode, banner).
#[utoipa::path(
    patch,
    path = "/admin/settings",
    tag = "Admin",
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Settings updated", body = serde_json::Value),
        (status = 401, description = "Admin access required"),
    ),
)]
pub async fn update_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if require_admin(&state, &headers).await.is_none() {
        return AppError::forbidden("admin required").into_response();
    }
    crate::instance::update_settings(|s| {
        if let Some(mm) = body.get("maintenance_mode").and_then(|v| v.as_bool()) {
            s.maintenance_mode = mm;
        }
        if let Some(msg) = body.get("banner_message") {
            s.banner_message = msg.as_str().filter(|m| !m.is_empty()).map(String::from);
        }
        if let Some(bt) = body.get("banner_type").and_then(|v| v.as_str()) {
            s.banner_type = bt.to_string();
        }
    });
    let settings = crate::instance::get_settings();
    (StatusCode::OK, Json(serde_json::json!(settings))).into_response()
}

// ── Helpers ──────────────────────────────────────────────────────────

fn org_response(org: &rg_db::entities::organization::Model) -> serde_json::Value {
    serde_json::json!({
        "id": org.id,
        "name": org.name,
        "display_name": org.display_name,
        "description": org.description,
        "owner_id": org.owner_id,
        "visibility": org.visibility,
        "created_at": org.created_at.to_string(),
        "updated_at": org.updated_at.to_string(),
    })
}
