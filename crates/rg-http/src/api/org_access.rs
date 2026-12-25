//! `GET /api/v1/orgs/{name}/access` — read-only organization access
//! diagnostic for the presented credential.
//!
//! It reports three separate facts instead of guessing an organization-wide
//! permission:
//! 1. what this request was authorized as (scope and repository limit of the
//!    credential, enforced by the PAT middleware before the handler runs);
//! 2. the caller's organization membership and role;
//! 3. the caller's per-repository read/write/admin access inside the
//!    organization, limited to repositories this caller can read.
//!
//! A private organization the caller cannot read is answered with the same
//! 404 as an unknown name, and repositories the caller cannot read are absent
//! from the response.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::Serialize;
use utoipa::ToSchema;

use crate::error::AppError;
use crate::AppState;

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgAccessResponse {
    pub organization: OrgAccessOrganization,
    pub request: OrgAccessRequest,
    pub membership: OrgAccessMembership,
    pub access: OrgAccessSummary,
    pub repositories: Vec<OrgRepositoryAccess>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgAccessOrganization {
    pub name: String,
    /// `public` or `private` (only readable organizations are described)
    pub visibility: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgAccessRequest {
    /// Always `true` in a 200 response: the request passed authentication and
    /// the route's `repo:read` scope (or repository allow-list) check.
    pub authorized: bool,
    pub required_scope: String,
    /// `personal_access_token` or `session`
    pub credential: String,
    /// Granted scopes of a personal access token; `null` for a login session.
    pub scopes: Option<Vec<String>>,
    /// `true`/`false` for a personal access token, `null` for a login session.
    pub repo_restricted: Option<bool>,
    /// Repository allow-list of a restricted token; `null` for an unlimited
    /// token or a login session.
    pub repos: Option<Vec<String>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgAccessMembership {
    pub is_member: bool,
    /// `owner`, `admin`, `member`, or `null` when not a member.
    pub role: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgAccessSummary {
    /// Read access was required to reach this response.
    pub can_read_org: bool,
    /// Whether this account administers the organization itself. Write access
    /// to repositories is reported per repository below; membership never
    /// implies an organization-wide write permission.
    pub can_admin_org: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrgRepositoryAccess {
    pub name: String,
    pub full_name: String,
    /// `public` or `private`
    pub visibility: String,
    pub archived: bool,
    pub can_read: bool,
    pub can_write: bool,
    pub can_admin: bool,
}

fn split_scopes(scopes: &str) -> Vec<String> {
    scopes
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(str::to_string)
        .collect()
}

#[utoipa::path(
    get,
    path = "/orgs/{name}/access",
    tag = "Organizations",
    params(("name" = String, Path, description = "organization name")),
    responses(
        (status = 200, description = "Organization access diagnostic", body = OrgAccessResponse),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "Organization not found or not visible", body = serde_json::Value),
    )
)]
pub async fn get_org_access(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let Some(actor_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };

    let org = match rg_core::org::get_org_by_name(&state.db, &name).await {
        Ok(Some(org)) => org,
        Ok(None) => return AppError::not_found("organization not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    match rg_core::org::can_read_org(&state.db, org.id, Some(actor_id)).await {
        Ok(true) => {}
        // A private organization the caller cannot read looks exactly like an
        // unknown name, so the route never reveals that it exists.
        Ok(false) => return AppError::not_found("organization not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    }

    // Credential authorization facts, from the same token the middleware
    // accepted for this request.
    let claims = super::auth::extract_claims(&headers, &state.jwt_secret);
    let token = match claims.as_ref().and_then(|claims| claims.tid) {
        Some(token_id) => match rg_db::ops::token_ops::find_by_id(&state.db, token_id).await {
            Ok(token)
                if token.as_ref().is_some_and(|token| {
                    token.user_id == actor_id
                        && !token
                            .expires_at
                            .is_some_and(|exp| exp <= chrono::Utc::now())
                }) =>
            {
                token
            }
            Ok(_) => {
                return AppError::unauthorized("access token is no longer valid").into_response();
            }
            Err(error) => return AppError::from(error).into_response(),
        },
        None => None,
    };
    let request = match &token {
        Some(token) => OrgAccessRequest {
            authorized: true,
            required_scope: "repo:read".into(),
            credential: "personal_access_token".into(),
            scopes: Some(split_scopes(&token.scopes)),
            repo_restricted: Some(token.repo_allowlist.is_some()),
            repos: token
                .repo_allowlist
                .as_deref()
                .map(rg_core::auth::pat_scope::parse_repo_allowlist),
        },
        None => OrgAccessRequest {
            authorized: true,
            required_scope: "repo:read".into(),
            credential: "session".into(),
            scopes: None,
            repo_restricted: None,
            repos: None,
        },
    };

    let effective_member =
        match rg_core::org::is_effective_org_member(&state.db, org.id, actor_id).await {
            Ok(member) => member,
            Err(error) => return AppError::from(error).into_response(),
        };
    let is_owner = org.owner_id == actor_id;
    let is_member = effective_member || is_owner;
    let role = if is_member {
        if is_owner {
            Some("owner".to_string())
        } else {
            match rg_core::org::find_org_member(&state.db, org.id, actor_id).await {
                Ok(member) => member.map(|m| m.role),
                Err(error) => return AppError::from(error).into_response(),
            }
        }
    } else {
        None
    };
    let can_admin = match rg_core::org::can_admin_org(&state.db, org.id, actor_id).await {
        Ok(allowed) => allowed,
        Err(error) => return AppError::from(error).into_response(),
    };

    let repos = match rg_db::ops::repo_ops::list_by_org(&state.db, org.id).await {
        Ok(repos) => repos,
        Err(error) => {
            return AppError::from(rg_core::error::CoreError::from(error)).into_response();
        }
    };
    let mut repositories = Vec::new();
    for repo in repos {
        let can_read =
            match rg_core::repo::service::can_read_repo(&state.db, &repo, Some(actor_id)).await {
                Ok(allowed) => allowed,
                Err(error) => return AppError::from(error).into_response(),
            };
        if !can_read {
            // Hidden repositories are omitted, not counted.
            continue;
        }
        let can_write =
            match rg_core::repo::service::can_write_repo(&state.db, &repo, Some(actor_id)).await {
                Ok(allowed) => allowed,
                Err(error) => return AppError::from(error).into_response(),
            };
        let can_admin =
            match rg_core::repo::service::can_admin_repo(&state.db, &repo, Some(actor_id)).await {
                Ok(allowed) => allowed,
                Err(error) => return AppError::from(error).into_response(),
            };
        repositories.push(OrgRepositoryAccess {
            full_name: format!("{}/{}", org.name, repo.name),
            name: repo.name,
            visibility: if repo.is_private { "private" } else { "public" }.into(),
            archived: repo.archived,
            can_read: true,
            can_write,
            can_admin,
        });
    }

    (
        StatusCode::OK,
        Json(OrgAccessResponse {
            organization: OrgAccessOrganization {
                name: org.name,
                visibility: org.visibility,
            },
            request,
            membership: OrgAccessMembership { is_member, role },
            access: OrgAccessSummary {
                can_read_org: true,
                can_admin_org: can_admin,
            },
            repositories,
        }),
    )
        .into_response()
}
