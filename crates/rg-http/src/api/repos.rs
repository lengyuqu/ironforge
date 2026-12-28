//! Repository REST API.
//!
//! POST /api/v1/repos              — create repo (auth required)
//! GET  /api/v1/repos/:owner       — list repos by owner (user or org)
//! GET  /api/v1/repos/:owner/:name — get single repo

use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    Extension, Json,
};
use serde::Deserialize;
use utoipa::ToSchema;

use crate::error::AppError;
use crate::pagination::{PaginatedResponse, PaginationParams};
use crate::{
    api::auth::extract_claims,
    api::repo_access::{require_admin, require_authenticated_read, require_read, require_write},
    openapi::PaginatedRepoResponse,
    AppState,
};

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

/// POST /api/v1/repos
#[derive(Deserialize, ToSchema)]
pub struct CreateRepoRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Absolute HTTP(S) project homepage.
    pub site: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_private: Option<bool>,
    /// Organization name — if provided, create repo under this org
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// Auto-initialize the repo with template files (README, LICENSE, .gitignore)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_init: Option<bool>,
    /// Default branch name (default: "main")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// Repository to copy into the new one. Takes precedence over `auto_init`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_repo_id: Option<i64>,
    /// One or more comma-separated .gitignore template keys, e.g. "rust,python".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gitignores: Option<String>,
    /// LICENSE template key (e.g., "mit", "apache-2.0", "gpl-3.0")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// README template key (e.g., "default")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
    /// Default issue label set ("none", "default", "scrum")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_labels: Option<String>,
}

/// Repository response (matches DB model fields exposed to API).
#[derive(serde::Serialize, ToSchema)]
pub struct RepoResponse {
    pub id: i64,
    pub owner_id: i64,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Repository topics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topics: Option<Vec<String>>,
    /// Project homepage / site URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// License identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    pub is_private: bool,
    /// Archived repositories are read-only until an administrator unarchives them.
    #[serde(default)]
    pub archived: bool,
    pub default_branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_id: Option<i64>,
    pub stars_count: i64,
    pub forks_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_repo_id: Option<i64>,
    /// Whether this repository can be used as a template for new ones.
    pub is_template: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// Opaque version of the editable settings, present on repository reads.
    pub settings_version: Option<String>,
    /// The current viewer's repository write grant. Branch rules are evaluated on each write.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer_can_write: Option<bool>,
    /// Set on repository detail responses that support targeted organization forks.
    pub supports_org_fork: Option<bool>,
    /// Accepts a custom fork name and a default-branch-only fork.
    pub supports_fork_options: Option<bool>,
    /// Confirms a default-branch-only request on a fork creation response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch_only: Option<bool>,
    /// Readable fork source, present when requested with include_upstream.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<ForkUpstream>,
    /// Repository settings accept a versioned homepage update.
    pub supports_repo_homepage: Option<bool>,
    pub issues_enabled: Option<bool>,
    pub wiki_enabled: Option<bool>,
    /// Version for an update that changes Issues or Wiki.
    pub feature_settings_version: Option<i64>,
    /// Issue creation and updates accept relationship changes atomically.
    pub supports_issue_relation_writes: Option<bool>,
    /// A create may carry an operation ID and a durable receipt.
    pub supports_write_recovery: Option<bool>,
    /// Upload requests can bind a target ID and file digest to a receipt.
    pub supports_recoverable_attachments: Option<bool>,
    /// Top-level pull-request reviews and general comments can own assets.
    pub supports_pr_review_attachments: Option<bool>,
    /// Pull requests accept team review requests.
    pub supports_pr_team_reviewers: Option<bool>,
    /// The authenticated actor for scoping a local recovery record.
    pub recovery_actor_id: Option<i64>,
    /// The release API accepts explicit latest selection and clearing.
    pub supports_release_latest: Option<bool>,
    /// Release targets and tag cleanup support guarded reference changes.
    pub supports_release_ref_changes: Option<bool>,
    /// Old issue URLs remain reserved and project links follow a transfer.
    pub supports_issue_transfer_identity: Option<bool>,
    pub supports_issue_artifacts: Option<bool>,
    /// Issue artifacts support type filters, history, deletion and recovery.
    pub supports_issue_artifact_lifecycle: Option<bool>,
    pub supports_issue_type: Option<bool>,
    /// Issue development branches may have a separate branch repository.
    pub supports_issue_branch_repo: Option<bool>,
    /// Scoped CI configuration and effective source discovery are available.
    pub supports_ci_scopes: Option<bool>,
    /// Branch deletion enforces expected SHA, protection and open PR checks.
    pub supports_guarded_branch_delete: Option<bool>,
    /// Repository-local merge policy is available and editable.
    pub supports_repo_merge_policy: Option<bool>,
    /// Effective repository merge policy and its write version.
    #[schema(value_type = Object)]
    pub merge_policy: Option<rg_core::repo::merge_policy::MergePolicy>,
    /// Branch deletion can be pinned to a stable repository ID.
    pub supports_branch_delete_repo_id: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[utoipa::path(
    post,
    path = "/repos",
    tag = "Repositories",
    request_body = CreateRepoRequest,
    responses(
        (status = 201, description = "Repository created", body = RepoResponse),
        (status = 400, description = "Invalid input", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden (org membership required)", body = serde_json::Value),
    )
)]
pub async fn create_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateRepoRequest>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };

    let owner_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,
        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response()
        }
    };
    let username = claims.username.clone();

    // Resolve org_id if org is specified
    let org_id = match &body.org {
        Some(org_name) => {
            match rg_db::ops::org_ops::get_org_by_name(&state.db, org_name).await {
                Ok(Some(org)) => {
                    // Verify the user is a member of this org
                    match rg_db::ops::org_ops::is_org_member(&state.db, org.id, owner_id).await {
                        Ok(true) => Some(org.id),
                        _ => {
                            return AppError::forbidden(
                                "you are not a member of this organization".to_string(),
                            )
                            .into_response()
                        }
                    }
                }
                Ok(None) => {
                    return AppError::not_found("organization not found".to_string())
                        .into_response()
                }
                Err(e) => return AppError::internal(e.to_string()).into_response(),
            }
        }
        None => None,
    };

    // Get owner identity for template substitution and initial commit author.
    let owner_user = match rg_db::ops::user_ops::find_by_id(&state.db, owner_id).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response()
        }
        Err(e) => return AppError::internal(e.to_string()).into_response(),
    };
    let owner_display = owner_user
        .display_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| username.clone());

    let site = match body
        .site
        .map(rg_core::repo::service::normalize_homepage)
        .transpose()
    {
        Ok(site) => site.flatten(),
        Err(error) => return AppError::from(error).into_response(),
    };
    let opts = rg_core::repo::service::CreateRepoOptions {
        template_repo_id: body.template_repo_id,
        owner_id,
        name: body.name.clone(),
        description: body.description.clone(),
        topics: None,
        site,
        is_private: body.is_private.unwrap_or(false),
        org_id,
        default_branch: body.default_branch.clone(),
        auto_init: body.auto_init.unwrap_or(false),
        gitignores: body.gitignores.clone(),
        license: body.license.clone(),
        readme: body.readme.clone(),
        issue_labels: body.issue_labels.clone(),
        owner_display_name: owner_display,
        git_author_name: Some(username.clone()),
        git_author_email: Some(owner_user.email.clone()),
    };

    match rg_core::repo::service::create_repo_with_opts(&state.db, opts, state.repo_root.as_path())
        .await
    {
        Ok(repo) => {
            // Record audit log
            let details = serde_json::json!({
                "name": body.name,
                "is_private": body.is_private.unwrap_or(false),
                "org": body.org.as_deref(),
                "auto_init": body.auto_init.unwrap_or(false),
                "default_branch": body.default_branch.as_deref(),
                "gitignores": body.gitignores.as_deref(),
                "license": body.license.as_deref(),
                "readme": body.readme.as_deref(),
                "issue_labels": body.issue_labels.as_deref(),
            });
            let resource_name =
                format!("{}/{}", body.org.as_deref().unwrap_or(&username), body.name);
            record_audit(
                &state.db,
                owner_id,
                &username,
                "repo.create",
                Some("repo"),
                Some(repo.id),
                Some(&resource_name),
                &headers,
                Some(details),
            )
            .await;

            (StatusCode::CREATED, Json(repo_with_settings_version(&repo))).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/repos/:owner
/// Lists repos for either a user or an organization.
#[derive(Deserialize)]
pub struct ListReposQuery {
    #[serde(flatten)]
    pub pagination: PaginationParams,
    /// `public`, `private` or `all` (visibility filter).
    #[serde(default)]
    pub visibility: Option<String>,
    /// `true` for archived repositories only, `false` for active only.
    #[serde(default)]
    pub archived: Option<String>,
    /// `true` for forks only, `false` for non-forks only.
    #[serde(default)]
    pub fork: Option<String>,
    /// Only repositories carrying this topic (case-insensitive).
    #[serde(default)]
    pub topic: Option<String>,
    /// Only repositories with indexed files in this language (case-insensitive).
    pub language: Option<String>,
}

fn parse_bool_query(value: &str, name: &str) -> Result<bool, AppError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(AppError::bad_request(format!(
            "invalid {name} value; expected true or false"
        ))),
    }
}

fn parse_repo_list_filters(
    params: &ListReposQuery,
) -> Result<(rg_db::ops::repo_ops::RepoListFilter, Vec<&'static str>), AppError> {
    let mut filter = rg_db::ops::repo_ops::RepoListFilter::default();
    let mut applied = Vec::new();
    if let Some(visibility) = params.visibility.as_deref() {
        match visibility.trim().to_ascii_lowercase().as_str() {
            "public" => filter.is_private = Some(false),
            "private" => filter.is_private = Some(true),
            "all" => {}
            _ => {
                return Err(AppError::bad_request(
                    "invalid visibility value; expected public, private or all",
                ))
            }
        }
        applied.push("visibility");
    }
    if let Some(archived) = params.archived.as_deref() {
        filter.archived = Some(parse_bool_query(archived, "archived")?);
        applied.push("archived");
    }
    if let Some(fork) = params.fork.as_deref() {
        filter.fork = Some(parse_bool_query(fork, "fork")?);
        applied.push("fork");
    }
    if let Some(topic) = params.topic.as_deref() {
        let topic = topic.trim();
        if topic.is_empty()
            || topic.len() > 50
            || topic.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(AppError::bad_request("invalid topic filter"));
        }
        filter.topic = Some(topic.to_ascii_lowercase());
        applied.push("topic");
    }
    if let Some(language) = params.language.as_deref() {
        let language = language.trim();
        if language.is_empty() || language.len() > 64 || language.chars().any(char::is_control) {
            return Err(AppError::bad_request("invalid language filter"));
        }
        filter.language = Some(language.to_ascii_lowercase());
        applied.push("language");
    }
    Ok((filter, applied))
}

fn filtered_repo_page(
    data: Vec<rg_db::entities::repository::Model>,
    pagination: &PaginationParams,
    total: u64,
    applied: &[&'static str],
) -> serde_json::Value {
    let mut body = serde_json::to_value(PaginatedResponse::new(data, pagination, total))
        .unwrap_or_else(|_| serde_json::json!({"data": [], "pagination": {}}));
    if !applied.is_empty() {
        // Tell clients which filters were actually applied. An older server
        // ignores unknown query keys and omits this marker, so the CLI can
        // refuse to present unfiltered rows as filtered results.
        body["applied_filters"] = serde_json::json!(applied);
    }
    body
}

#[utoipa::path(
    get,
    path = "/repos/{owner}",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "Username or organization name"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
        ("visibility" = Option<String>, Query, description = "Visibility filter: public, private or all"),
        ("archived" = Option<bool>, Query, description = "true for archived repositories only, false for active only"),
        ("fork" = Option<bool>, Query, description = "true for forks only, false for non-forks only"),
        ("topic" = Option<String>, Query, description = "Only repositories with this topic (case-insensitive)"),
        ("language" = Option<String>, Query, description = "Only repositories with indexed files in this language (case-insensitive)"),
    ),
    responses(
        (status = 200, description = "List of repositories", body = PaginatedRepoResponse),
        (status = 404, description = "Owner not found", body = serde_json::Value),
        (status = 500, description = "Internal server error", body = serde_json::Value),
    )
)]
pub async fn list_repos(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(owner): Path<String>,
    Query(params): Query<ListReposQuery>,
) -> impl IntoResponse {
    let pagination = params.pagination.clamp();
    let offset = pagination.offset();
    let limit = pagination.limit();
    let (mut filter, applied) = match parse_repo_list_filters(&params) {
        Ok(parsed) => parsed,
        Err(error) => return error.into_response(),
    };
    let actor_id = crate::api::auth::extract_user_id(&headers, &state.jwt_secret);

    // Try user first
    if let Some(user) = rg_db::ops::user_ops::find_by_username(&state.db, &owner)
        .await
        .ok()
        .flatten()
    {
        // Owner sees all repos; others see only public repos
        let include_private = actor_id == Some(user.id);
        if !include_private {
            if filter.is_private == Some(true) {
                let body = filtered_repo_page(Vec::new(), &pagination, 0, &applied);
                return (StatusCode::OK, Json(body)).into_response();
            }
            filter.is_private = Some(false);
        }
        let result = rg_db::ops::repo_ops::list_by_owner_filtered_paginated(
            &state.db, user.id, filter, offset, limit,
        )
        .await;
        match result {
            Ok((data, total)) => {
                let body = filtered_repo_page(data, &pagination, total as u64, &applied);
                return (StatusCode::OK, Json(body)).into_response();
            }
            Err(e) => return AppError::internal(e.to_string()).into_response(),
        }
    }

    // Try organization
    if let Some(org) = rg_db::ops::org_ops::get_org_by_name(&state.db, &owner)
        .await
        .ok()
        .flatten()
    {
        // Org members see all repos; others see only public repos
        let include_private = match actor_id {
            // Effective membership: an agent sees an org's private repos only
            // if its owner could too.
            Some(id) => rg_core::org::is_effective_org_member(&state.db, org.id, id)
                .await
                .unwrap_or(false),
            None => false,
        };
        if !include_private {
            if filter.is_private == Some(true) {
                let body = filtered_repo_page(Vec::new(), &pagination, 0, &applied);
                return (StatusCode::OK, Json(body)).into_response();
            }
            filter.is_private = Some(false);
        }
        let result = rg_db::ops::repo_ops::list_by_org_filtered_paginated(
            &state.db, org.id, filter, offset, limit,
        )
        .await;
        match result {
            Ok((data, total)) => {
                let body = filtered_repo_page(data, &pagination, total as u64, &applied);
                return (StatusCode::OK, Json(body)).into_response();
            }
            Err(e) => return AppError::internal(e.to_string()).into_response(),
        }
    }

    AppError::not_found("owner not found (neither user nor organization)".to_string())
        .into_response()
}

#[derive(Deserialize)]
pub struct RepoDetailQuery {
    #[serde(default)]
    include_upstream: bool,
}

#[derive(serde::Serialize, ToSchema)]
pub struct ForkUpstream {
    pub owner: String,
    pub name: String,
}

async fn fork_upstream(
    state: &AppState,
    headers: &HeaderMap,
    grant: Option<&super::org_grants::GrantAccess>,
    repo: &rg_db::entities::repository::Model,
) -> Result<Option<ForkUpstream>, AppError> {
    use crate::api::repo_access::require_scoped_read;
    let Some(id) = repo.origin_repo_id else {
        return Ok(None);
    };
    let Some(source) = rg_db::ops::repo_ops::find_by_id(&state.db, id).await? else {
        return Ok(None);
    };
    if super::org_grants::ensure_repository(grant, &source).is_err() {
        return Ok(None);
    }
    let owner = rg_core::repo::service::repo_namespace(&state.db, &source).await?;
    match require_scoped_read(state, headers, &owner, &source.name).await {
        Ok(current) if current.id == source.id => Ok(Some(ForkUpstream {
            owner,
            name: current.name,
        })),
        Ok(_) => Ok(None),
        Err(error)
            if matches!(
                error.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "Username or organization name"),
        ("name" = String, Path, description = "Repository name"),
        ("include_upstream" = Option<bool>, Query, description = "Return the fork source when the caller can read it"),
    ),
    responses(
        (status = 200, description = "Repository details", body = RepoResponse),
        (status = 404, description = "Repository not found", body = serde_json::Value),
        (status = 500, description = "Internal server error", body = serde_json::Value),
    )
)]
/// GET /api/v1/repos/:owner/:name
/// Gets a single repo, supporting both user and org owners.
pub async fn get_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    grant: Option<Extension<super::org_grants::GrantAccess>>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<RepoDetailQuery>,
) -> impl IntoResponse {
    match require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => {
            if let Err(error) = super::org_grants::ensure_repository(grant.as_deref(), &repo) {
                return error.into_response();
            }
            let actor = super::auth::extract_user_id(&headers, &state.jwt_secret);
            let can_write = rg_core::repo::service::can_write_repo(&state.db, &repo, actor)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(repo_id = repo.id, %error, "failed to read repository write grant");
                    false
                });
            let policy = match rg_core::repo::merge_policy::get(&state.db, repo.id).await {
                Ok(policy) => policy,
                Err(error) => return AppError::from(error).into_response(),
            };
            let features = match rg_core::repo::features::get(&state.db, repo.id).await {
                Ok(features) => features,
                Err(error) => return AppError::from(error).into_response(),
            };
            let mut response = repo_with_governance(&repo, policy, features);
            response["viewer_can_write"] =
                serde_json::json!(can_write && grant.as_deref().is_none_or(|g| g.can_write));
            response["supports_org_fork"] = serde_json::json!(true);
            response["supports_fork_options"] = serde_json::json!(true);
            if query.include_upstream {
                match fork_upstream(&state, &headers, grant.as_deref(), &repo).await {
                    Ok(upstream) => response["upstream"] = serde_json::json!(upstream),
                    Err(error) => return error.into_response(),
                }
            }
            response["supports_write_recovery"] = serde_json::json!(true);
            response["supports_recoverable_attachments"] = serde_json::json!(true);
            response["supports_pr_review_attachments"] = serde_json::json!(true);
            response["supports_pr_team_reviewers"] = serde_json::json!(true);
            response["recovery_actor_id"] = serde_json::json!(actor);
            response["supports_issue_relation_writes"] = serde_json::json!(true);
            response["supports_release_latest"] = serde_json::json!(true);
            response["supports_release_ref_changes"] = serde_json::json!(true);
            response["supports_issue_transfer_identity"] = serde_json::json!(true);
            response["supports_issue_artifacts"] = serde_json::json!(true);
            response["supports_issue_artifact_lifecycle"] = serde_json::json!(true);
            response["supports_issue_type"] = serde_json::json!(true);
            response["supports_issue_branch_repo"] = serde_json::json!(true);
            response["supports_ci_scopes"] = serde_json::json!(true);
            response["supports_guarded_branch_delete"] = serde_json::json!(true);
            response["supports_branch_delete_repo_id"] = serde_json::json!(true);
            (
                [(header::CACHE_CONTROL, "private, no-store")],
                Json(response),
            )
                .into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// Settings use a representation-based token. A client must resend the token
/// from GET; changing settings away and back produces the same token.
fn settings_version(repo: &rg_db::entities::repository::Model) -> String {
    rg_core::repo::service::settings_version(repo)
}

fn repo_with_settings_version(repo: &rg_db::entities::repository::Model) -> serde_json::Value {
    let mut value = serde_json::json!(repo);
    value["settings_version"] = serde_json::json!(settings_version(repo));
    value["supports_repo_homepage"] = serde_json::json!(true);
    value
}

fn repo_with_governance(
    repo: &rg_db::entities::repository::Model,
    policy: rg_core::repo::merge_policy::MergePolicy,
    features: rg_core::repo::features::Features,
) -> serde_json::Value {
    let mut value = repo_with_settings_version(repo);
    value["merge_policy"] = serde_json::json!(policy);
    value["supports_repo_merge_policy"] = serde_json::json!(true);
    value["issues_enabled"] = serde_json::json!(features.issues_enabled);
    value["wiki_enabled"] = serde_json::json!(features.wiki_enabled);
    value["feature_settings_version"] = serde_json::json!(features.version);
    value
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateRepoSettingsRequest {
    /// Token from the repository GET response.
    pub expected_version: String,
    /// Omit to leave unchanged, null to clear.
    #[serde(default, deserialize_with = "super::issues::de_clearable_str")]
    pub description: Option<Option<String>>,
    /// Omit to leave unchanged, null or an empty string to clear.
    #[serde(default, deserialize_with = "super::issues::de_clearable_str")]
    pub site: Option<Option<String>>,
    pub is_private: Option<bool>,
    /// Existing Git branch to use as the default.
    pub default_branch: Option<String>,
    /// Replace the repository topics (normalized to lowercase, deduplicated).
    #[serde(default)]
    pub topics: Option<Vec<String>>,
    /// Partial merge policy update; omitted flags keep their current values.
    #[schema(value_type = Object)]
    pub merge_policy: Option<rg_core::repo::merge_policy::MergePolicyPatch>,
    /// Required together with merge_policy, from the repository detail response.
    pub expected_merge_policy_version: Option<i64>,
    pub issues_enabled: Option<bool>,
    pub wiki_enabled: Option<bool>,
    /// Required when changing Issues or Wiki. Obtain it from repository detail.
    pub expected_feature_settings_version: Option<i64>,
}

/// Change the bare repository's symbolic HEAD with a compare-and-swap.
fn set_default_head(path: &std::path::Path, old: &str, new: &str) -> Result<(), String> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
    let branch_ref = format!("refs/heads/{new}");
    let branch: gix::refs::FullName = branch_ref
        .clone()
        .try_into()
        .map_err(|_| "invalid branch name".to_string())?;
    let repo = gix::open(path).map_err(|_| "repository storage is unavailable".to_string())?;
    if repo.rev_parse_single(branch_ref.as_str()).is_err() {
        return Err("default branch does not exist".into());
    }
    let current = std::fs::read_to_string(path.join("HEAD"))
        .map_err(|_| "cannot read repository HEAD".to_string())?;
    let current_branch = current
        .trim()
        .strip_prefix("ref: ")
        .filter(|reference| reference.starts_with("refs/heads/"))
        .ok_or_else(|| "repository HEAD does not point to a branch".to_string())?;
    let configured = format!("refs/heads/{old}");
    // A legacy empty repository could initialize HEAD to an unborn branch
    // different from the database default. A live, externally moved HEAD
    // still represents a concurrent state change and must not be overwritten.
    if current_branch != configured
        && (repo
            .try_find_reference(current_branch)
            .map_err(|_| "cannot inspect repository HEAD".to_string())?
            .is_some()
            || repo.rev_parse_single(configured.as_str()).is_err())
    {
        return Err("repository HEAD differs from the configured default branch".into());
    }
    let head: gix::refs::FullName = "HEAD".try_into().map_err(|_| "invalid HEAD".to_string())?;
    let previous: gix::refs::FullName = current_branch
        .try_into()
        .map_err(|_| "invalid existing default branch".to_string())?;
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "update default branch".into(),
            },
            expected: PreviousValue::MustExistAndMatch(gix::refs::Target::Symbolic(previous)),
            new: gix::refs::Target::Symbolic(branch),
        },
        name: head,
        deref: false,
    })
    .map_err(|_| "cannot update repository HEAD".to_string())?;
    Ok(())
}

/// GET /api/v1/repos/templates
///
/// Templates the caller may start from: public ones plus their own. The create
/// dialog needs this to offer a choice; without it the only way to use a
/// template would be to know its numeric id.
#[utoipa::path(
    get,
    path = "/repos/templates/available",
    tag = "Repositories",
    responses(
        (status = 200, description = "Templates the caller can use", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = crate::error::ErrorResponse),
    ),
)]
pub async fn list_available_templates(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(claims) = extract_claims(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    let Ok(user_id) = claims.sub.parse::<i64>() else {
        return AppError::unauthorized("invalid token subject").into_response();
    };
    match rg_db::ops::repo_ops::list_available_templates(&state.db, user_id).await {
        Ok(repos) => Json(serde_json::json!({
            "data": repos
                .into_iter()
                .map(|repo| serde_json::json!({
                    "id": repo.id,
                    "name": repo.name,
                    "description": repo.description,
                    "is_private": repo.is_private,
                }))
                .collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(e) => AppError::internal(e).into_response(),
    }
}

/// Body of `PUT /repos/{owner}/{name}/template`.
#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct SetTemplateRequest {
    /// Whether this repository may be used as a template for new ones.
    pub is_template: bool,
}

/// PUT /api/v1/repos/{owner}/{name}/template
///
/// Being copyable is an explicit choice by the owner: without this flag the
/// create-from-template path refuses the repository, so a visible repository
/// cannot be silently used as a source.
#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/template",
    tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = SetTemplateRequest,
    responses(
        (status = 200, description = "Template flag updated", body = serde_json::Value),
        (status = 403, description = "Repository admin required", body = serde_json::Value),
        (status = 404, description = "Repository not found", body = serde_json::Value),
    ),
)]
pub async fn set_repo_template(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<SetTemplateRequest>,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(found) => found,
        Err(err) => return err.into_response(),
    };
    match rg_db::ops::repo_ops::set_template(&state.db, repo.id, body.is_template).await {
        Ok(updated) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "id": updated.id,
                "is_template": updated.is_template,
            })),
        )
            .into_response(),
        Err(e) => AppError::internal(e).into_response(),
    }
}
#[utoipa::path(
    patch, path = "/repos/{owner}/{name}", tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = UpdateRepoSettingsRequest,
    responses(
        (status = 200, description = "Updated settings", body = RepoResponse),
        (status = 400, description = "Invalid input or branch", body = crate::error::ErrorResponse),
        (status = 401, description = "Authentication required", body = crate::error::ErrorResponse),
        (status = 403, description = "Repository administrator required", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Settings changed; reload", body = crate::error::ErrorResponse),
        (status = 415, description = "Expected application/json content type"),
        (status = 422, description = "Missing or malformed request fields")
    )
)]

pub async fn update_repo_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<UpdateRepoSettingsRequest>,
) -> impl IntoResponse {
    match update_repo_settings_inner(&state, &headers, &owner, &name, body).await {
        Ok((repo, policy, features)) => (
            StatusCode::OK,
            Json(repo_with_governance(&repo, policy, features)),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// Validate and normalize a replacement topic list for storage.
fn normalize_topics(input: &[String]) -> Result<String, AppError> {
    if input.len() > 20 {
        return Err(AppError::bad_request(
            "a repository may have at most 20 topics",
        ));
    }
    let mut topics: Vec<String> = Vec::new();
    for raw in input {
        let topic = raw.trim().to_ascii_lowercase();
        if topic.is_empty() || topic.len() > 50 {
            return Err(AppError::bad_request("topics must be 1-50 characters long"));
        }
        if !topic
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(AppError::bad_request(
                "topics may contain only ASCII letters, digits, '-', '_' or '.'",
            ));
        }
        if !topics.contains(&topic) {
            topics.push(topic);
        }
    }
    serde_json::to_string(&topics)
        .map_err(|error| AppError::internal(format!("failed to encode topics: {error}")))
}

async fn update_repo_settings_inner(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    body: UpdateRepoSettingsRequest,
) -> Result<
    (
        rg_db::entities::repository::Model,
        rg_core::repo::merge_policy::MergePolicy,
        rg_core::repo::features::Features,
    ),
    AppError,
> {
    use rg_db::entities::repository;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, TransactionTrait};
    let (repo, actor_id) = require_admin(state, headers, owner, name).await?;
    if body.merge_policy.is_some() != body.expected_merge_policy_version.is_some() {
        return Err(AppError::bad_request(
            "merge_policy and expected_merge_policy_version must be provided together",
        ));
    }
    if (body.issues_enabled.is_some() || body.wiki_enabled.is_some())
        != body.expected_feature_settings_version.is_some()
    {
        return Err(AppError::bad_request(
            "feature changes and expected_feature_settings_version must be provided together",
        ));
    }
    if let Some(Some(description)) = &body.description {
        super::validation::validate_length(
            description,
            super::validation::MAX_BODY_LEN,
            "description",
        )?;
        super::validation::reject_control_chars(description, "description")?;
    }
    if let Some(branch) = &body.default_branch {
        super::validation::validate_length(
            branch,
            super::validation::MAX_BRANCH_NAME_LEN,
            "default_branch",
        )?;
        if branch.is_empty()
            || gix::refs::FullName::try_from(format!("refs/heads/{branch}")).is_err()
        {
            return Err(AppError::bad_request("invalid default branch"));
        }
    }
    let topics = body.topics.as_deref().map(normalize_topics).transpose()?;
    let site = body
        .site
        .map(|value| {
            value
                .map(rg_core::repo::service::normalize_homepage)
                .transpose()
        })
        .transpose()?;
    let storage_owner = super::ci::resolve_repo_storage_owner(state, &repo, owner).await?;
    rg_core::platform::validate_repo_path(&storage_owner)
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    rg_core::platform::validate_repo_path(name)
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    let path = state.repo_root.join(format!("{storage_owner}/{name}.git"));
    let _ref_order = rg_git::ref_updates::RefUpdateGuard::acquire(&path).await;
    // Receive-pack already holds RefUpdateGuard before invoking branch delete.
    // Take the safety lock in the same order to avoid a lock cycle.
    let _guard = rg_core::repo::ref_safety::lock_repositories(&[repo.id]).await;
    // A retry is safe here: the lock statement has not changed a value or
    // performed any external action, and a failed transaction is rolled back.
    let txn = {
        let mut attempts = 0;
        loop {
            let txn = state.db.begin().await.map_err(AppError::from)?;
            let locked = repository::Entity::update_many()
                .col_expr(
                    repository::Column::Id,
                    sea_orm::sea_query::Expr::col(repository::Column::Id),
                )
                .filter(repository::Column::Id.eq(repo.id))
                .filter(repository::Column::DeletedAt.is_null())
                .exec(&txn)
                .await;
            match locked {
                Ok(_) => break txn,
                Err(error) if rg_db::is_sqlite_busy(&error) && attempts < 50 => {
                    txn.rollback().await.map_err(AppError::from)?;
                    attempts += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(error) => return Err(AppError::from(error)),
            }
        }
    };
    let current = repository::Entity::find_by_id(repo.id)
        .filter(repository::Column::DeletedAt.is_null())
        .one(&txn)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::not_found("repository not found"))?;
    // The route and administrator were resolved before the lock. A concurrent
    // transfer or rename must not let the old route modify the new owner's repo.
    if current.owner_id != repo.owner_id
        || current.org_id != repo.org_id
        || current.name != repo.name
    {
        return Err(AppError::conflict(
            "repository identity changed; resolve it again",
        ));
    }
    if current.archived {
        return Err(AppError::forbidden(
            "repository is archived; unarchive it before changing settings",
        ));
    }
    if body.expected_version != settings_version(&current) {
        return Err(AppError::conflict(
            "repository settings changed; reload before saving",
        ));
    }
    let policy = if let (Some(patch), Some(version)) =
        (body.merge_policy, body.expected_merge_policy_version)
    {
        // Recheck the administrator's grant at the write, after locking the
        // repository, so a stale route authorization cannot update the policy.
        if !rg_core::repo::service::can_admin_repo(&txn, &current, Some(actor_id)).await? {
            return Err(AppError::forbidden("repository admin access required"));
        }
        rg_core::repo::merge_policy::update_locked(&txn, current.id, version, patch).await?
    } else {
        rg_core::repo::merge_policy::get(&txn, current.id).await?
    };
    let features = if let Some(version) = body.expected_feature_settings_version {
        if !rg_core::repo::service::can_admin_repo(&txn, &current, Some(actor_id)).await? {
            return Err(AppError::forbidden("repository admin access required"));
        }
        rg_core::repo::features::update_locked(
            &txn,
            current.id,
            version,
            body.issues_enabled,
            body.wiki_enabled,
        )
        .await?
    } else {
        rg_core::repo::features::get(&txn, current.id).await?
    };
    let old_branch = current.default_branch.clone();
    let new_branch = body
        .default_branch
        .clone()
        .unwrap_or_else(|| old_branch.clone());
    let mut active: repository::ActiveModel = current.into();
    if let Some(description) = body.description {
        active.description = sea_orm::Set(description);
    }
    if let Some(private) = body.is_private {
        active.is_private = sea_orm::Set(private);
    }
    if let Some(topics) = topics {
        active.topics = sea_orm::Set(Some(topics));
    }
    if let Some(site) = site {
        active.site = sea_orm::Set(site.flatten());
    }
    active.default_branch = sea_orm::Set(new_branch.clone());
    active.updated_at = sea_orm::Set(chrono::Utc::now());
    let updated = active.update(&txn).await.map_err(AppError::from)?;
    if new_branch != old_branch {
        let path2 = path.clone();
        let old2 = old_branch.clone();
        let new2 = new_branch.clone();
        tokio::task::spawn_blocking(move || set_default_head(&path2, &old2, &new2))
            .await
            .map_err(|_| AppError::internal("default branch task failed"))?
            .map_err(AppError::bad_request)?;
    }
    if let Err(error) = txn.commit().await {
        if new_branch != old_branch {
            let path2 = path.clone();
            let old2 = old_branch.clone();
            let new2 = new_branch.clone();
            if !matches!(
                tokio::task::spawn_blocking(move || set_default_head(&path2, &new2, &old2)).await,
                Ok(Ok(()))
            ) {
                tracing::error!(
                    repo_id = repo.id,
                    "failed to roll back HEAD after settings commit failed"
                );
            }
        }
        return Err(AppError::from(error));
    }
    rg_core::repo::service::invalidate_perm_cache_repo(repo.id);
    Ok((updated, policy, features))
}

// ── Star/Watch/Delete handlers ───────────────────────────────────────────────

/// Request body for watch state.
#[derive(serde::Deserialize, ToSchema)]
pub struct WatchRequest {
    pub state: String,
}

#[derive(Deserialize)]
pub struct StarQuery {
    /// Omission keeps the toggle semantics used by the existing web client.
    pub starred: Option<bool>,
}

/// PUT /api/v1/repos/:owner/:name/star
#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/star",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("starred" = Option<bool>, Query, description = "Set a specific state. Omit to toggle."),
    ),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn star_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<StarQuery>,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_authenticated_read(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };

    let result = match query.starred {
        Some(desired) => {
            rg_core::repo::service::set_star(&state.db, user_id, repo.id, desired).await
        }
        None => rg_core::repo::service::toggle_star(&state.db, user_id, repo.id).await,
    };
    match result {
        Ok(starred) => (
            StatusCode::OK,
            Json(serde_json::json!({ "starred": starred })),
        )
            .into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

/// DELETE /api/v1/repos/:owner/:name/star
///
/// Remove the caller's star (idempotent: an unstarred repository stays
/// unstarred). A `PUT` without a target state still toggles for older clients.
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/star",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Star removed", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn unstar_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_authenticated_read(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };

    match rg_core::repo::service::set_star(&state.db, user_id, repo.id, false).await {
        Ok(starred) => (
            StatusCode::OK,
            Json(serde_json::json!({ "starred": starred })),
        )
            .into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/starred
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/starred",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_starred_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_authenticated_read(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };

    match rg_core::repo::service::is_starred(&state.db, user_id, repo.id).await {
        Ok(starred) => (
            StatusCode::OK,
            Json(serde_json::json!({ "starred": starred })),
        )
            .into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

#[derive(serde::Serialize, ToSchema)]
pub struct StargazerResponse {
    id: i64,
    user_id: i64,
    repo_id: i64,
    created_at: chrono::DateTime<chrono::Utc>,
    username: Option<String>,
}

async fn participant_usernames(
    db: &sea_orm::DatabaseConnection,
    user_ids: impl Iterator<Item = i64>,
) -> Result<HashMap<i64, String>, AppError> {
    let ids: Vec<_> = user_ids.collect();
    Ok(rg_db::ops::user_ops::find_by_ids(db, &ids)
        .await?
        .into_iter()
        .map(|user| (user.id, user.username))
        .collect())
}

/// GET /api/v1/repos/:owner/:name/stargazers
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/stargazers",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Stargazers of a readable repository", body = PaginatedResponse<StargazerResponse>),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Repository is not readable by the viewer"),
    ),
)]
pub async fn get_stargazers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(params): Query<PaginationParams>,
) -> impl IntoResponse {
    let pagination = params.clamp();
    let offset = pagination.offset();
    let limit = pagination.limit();

    let repo = match require_read(&state, &headers, &owner, &name).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let (stargazers, total) =
        match rg_core::repo::service::list_stargazers(&state.db, repo.id, offset, limit).await {
            Ok(result) => result,
            Err(error) => return AppError::from(error).into_response(),
        };
    let mut usernames =
        match participant_usernames(&state.db, stargazers.iter().map(|star| star.user_id)).await {
            Ok(usernames) => usernames,
            Err(error) => return error.into_response(),
        };
    let rows = stargazers
        .into_iter()
        .map(|star| StargazerResponse {
            id: star.id,
            user_id: star.user_id,
            repo_id: star.repo_id,
            created_at: star.created_at,
            username: usernames.remove(&star.user_id),
        })
        .collect();
    Json(PaginatedResponse::new(rows, &pagination, total as u64)).into_response()
}

#[derive(serde::Serialize, ToSchema)]
pub struct WatcherResponse {
    id: i64,
    user_id: i64,
    repo_id: i64,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    username: Option<String>,
}

/// List the active watchers of a readable repository.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/watchers",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Active watchers of a readable repository", body = PaginatedResponse<WatcherResponse>),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Repository is not readable by the viewer"),
    ),
)]
pub async fn list_watchers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(params): Query<PaginationParams>,
) -> Result<Json<PaginatedResponse<WatcherResponse>>, AppError> {
    let repo = require_read(&state, &headers, &owner, &name).await?;
    let pagination = params.clamp();
    let limit = pagination.limit();
    let offset = (pagination.page - 1).saturating_mul(limit);
    let (watchers, total) =
        rg_db::ops::repo_watch_ops::list_watchers(&state.db, repo.id, offset, limit).await?;
    let mut usernames =
        participant_usernames(&state.db, watchers.iter().map(|watcher| watcher.user_id)).await?;
    let rows = watchers
        .into_iter()
        .map(|watcher| WatcherResponse {
            id: watcher.id,
            user_id: watcher.user_id,
            repo_id: watcher.repo_id,
            created_at: watcher.created_at,
            updated_at: watcher.updated_at,
            username: usernames.remove(&watcher.user_id),
        })
        .collect();
    Ok(Json(PaginatedResponse::new(
        rows,
        &pagination,
        total as u64,
    )))
}

/// GET /api/v1/repos/:owner/:name/watch
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/watch",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_watch_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_authenticated_read(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };

    match rg_core::repo::service::get_watch(&state.db, user_id, repo.id).await {
        Ok(watch_state) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "watch_state": watch_state.unwrap_or_else(|| "not_watching".to_string())
            })),
        )
            .into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

/// PUT /api/v1/repos/:owner/:name/watch
#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/watch",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn watch_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<WatchRequest>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_authenticated_read(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };

    match rg_core::repo::service::set_watch(&state.db, user_id, repo.id, &body.state).await {
        Ok(watch_state) => (
            StatusCode::OK,
            Json(serde_json::json!({ "watch_state": watch_state })),
        )
            .into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

/// DELETE /api/v1/repos/:owner/:name/watch
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/watch",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn unwatch_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_authenticated_read(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };

    match rg_core::repo::service::set_watch(&state.db, user_id, repo.id, "not_watching").await {
        Ok(_) => (
            StatusCode::OK,
            Json(serde_json::json!({ "watch_state": "not_watching" })),
        )
            .into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

/// DELETE /api/v1/repos/:owner/:name
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn delete_repo_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };
    // Extract claims for audit log username
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };

    match rg_core::repo::service::delete_repo(&state.db, &state.repo_root, repo.id).await {
        Ok(()) => {
            // Record audit log
            let resource_name = format!("{}/{}", owner, name);
            let details = serde_json::json!({
                "owner": owner,
                "name": name
            });
            record_audit(
                &state.db,
                user_id,
                &claims.username,
                "repo.delete",
                Some("repo"),
                Some(repo.id),
                Some(&resource_name),
                &headers,
                Some(details),
            )
            .await;

            (StatusCode::OK, Json(serde_json::json!({ "deleted": true }))).into_response()
        }
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

// ── Rename / archive handlers ─────────────────────────────────────────

/// Body of `POST /repos/{owner}/{name}/rename`.
#[derive(serde::Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameRepoRequest {
    /// New repository name in the same owner namespace.
    pub new_name: String,
    /// `settings_version` from the repository GET response.
    pub expected_version: String,
}

/// POST /api/v1/repos/{owner}/{name}/rename
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/rename",
    tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = RenameRepoRequest,
    responses(
        (status = 200, description = "Renamed repository", body = RepoResponse),
        (status = 400, description = "Invalid name", body = crate::error::ErrorResponse),
        (status = 401, description = "Authentication required", body = crate::error::ErrorResponse),
        (status = 403, description = "Repository administrator required", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Name conflict, stale version or identity changed", body = crate::error::ErrorResponse),
    )
)]
pub async fn rename_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<RenameRepoRequest>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(found) => found,
        Err(err) => return err.into_response(),
    };
    let Some(claims) = extract_claims(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    match rg_core::repo::service::rename_repo(
        &state.db,
        repo.id,
        repo.owner_id,
        repo.org_id,
        &repo.name,
        &body.new_name,
        &body.expected_version,
        &state.repo_root,
    )
    .await
    {
        Ok(updated) => {
            record_audit(
                &state.db,
                user_id,
                &claims.username,
                "repo.rename",
                Some("repo"),
                Some(updated.id),
                Some(&format!("{owner}/{}", updated.name)),
                &headers,
                Some(serde_json::json!({
                    "old_name": name,
                    "new_name": updated.name,
                })),
            )
            .await;
            (StatusCode::OK, Json(repo_with_settings_version(&updated))).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

/// POST /api/v1/repos/{owner}/{name}/archive
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/archive",
    tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses(
        (status = 200, description = "Repository archived", body = RepoResponse),
        (status = 401, description = "Authentication required", body = crate::error::ErrorResponse),
        (status = 403, description = "Repository administrator required", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository not found", body = crate::error::ErrorResponse),
    )
)]
pub async fn archive_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    set_repo_archived(state, headers, owner, name, true).await
}

/// POST /api/v1/repos/{owner}/{name}/unarchive
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/unarchive",
    tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses(
        (status = 200, description = "Repository unarchived", body = RepoResponse),
        (status = 401, description = "Authentication required", body = crate::error::ErrorResponse),
        (status = 403, description = "Repository administrator required", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository not found", body = crate::error::ErrorResponse),
    )
)]
pub async fn unarchive_repo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
) -> impl IntoResponse {
    set_repo_archived(state, headers, owner, name, false).await
}

async fn set_repo_archived(
    state: AppState,
    headers: HeaderMap,
    owner: String,
    name: String,
    archived: bool,
) -> impl IntoResponse {
    let (repo, user_id) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(found) => found,
        Err(err) => return err.into_response(),
    };
    let Some(claims) = extract_claims(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    match rg_core::repo::service::archive_repo(&state.db, repo.id, archived).await {
        Ok(updated) => {
            record_audit(
                &state.db,
                user_id,
                &claims.username,
                if archived {
                    "repo.archive"
                } else {
                    "repo.unarchive"
                },
                Some("repo"),
                Some(updated.id),
                Some(&format!("{owner}/{}", updated.name)),
                &headers,
                Some(serde_json::json!({ "archived": archived })),
            )
            .await;
            (StatusCode::OK, Json(repo_with_settings_version(&updated))).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

/// Body of `POST /repos/{owner}/{name}/fork/sync`.
#[derive(serde::Deserialize, ToSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct ForkSyncRequest {
    /// Branch to fast-forward from the upstream (default: the fork's default branch).
    #[serde(default)]
    pub branch: Option<String>,
}

/// POST /api/v1/repos/{owner}/{name}/fork/sync
///
/// Server-side fast-forward of a fork branch from its upstream (`origin_repo_id`).
/// Never merges diverged history, never overwrites on branch protection, and is
/// unrelated to mirror refresh.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/fork/sync",
    tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = ForkSyncRequest,
    responses(
        (status = 200, description = "Fork sync result", body = serde_json::Value),
        (status = 400, description = "Not a fork or invalid branch", body = crate::error::ErrorResponse),
        (status = 401, description = "Authentication required", body = crate::error::ErrorResponse),
        (status = 403, description = "Write access denied or repository archived", body = crate::error::ErrorResponse),
        (status = 404, description = "Repository or upstream branch not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Histories diverged, protected branch or concurrent change", body = crate::error::ErrorResponse),
    )
)]
pub async fn sync_fork(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<ForkSyncRequest>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_write(&state, &headers, &owner, &name).await {
        Ok(found) => found,
        Err(err) => return err.into_response(),
    };
    let Some(claims) = extract_claims(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    match rg_core::repo::service::sync_fork(
        &state.db,
        user_id,
        repo.id,
        repo.owner_id,
        repo.org_id,
        &repo.name,
        body.branch.as_deref(),
        &state.repo_root,
    )
    .await
    {
        Ok(result) => {
            let value = serde_json::json!({
                "source_repo_id": result.source_repo_id,
                "source_repository": result.source_repository,
                "target_repo_id": result.target_repo_id,
                "target_repository": result.target_repository,
                "branch": result.branch,
                "status": result.status,
                "updated": result.status == "synced",
                "source_sha": result.source_sha,
                "previous_sha": result.previous_sha,
                "target_sha": result.target_sha,
            });
            record_audit(
                &state.db,
                user_id,
                &claims.username,
                "repo.fork_sync",
                Some("repo"),
                Some(repo.id),
                Some(&format!("{owner}/{}", repo.name)),
                &headers,
                Some(serde_json::json!({
                    "source_repository": result.source_repository,
                    "target_repository": result.target_repository,
                    "branch": result.branch,
                    "status": result.status,
                    "source_sha": result.source_sha,
                    "previous_sha": result.previous_sha,
                    "target_sha": result.target_sha,
                })),
            )
            .await;
            (StatusCode::OK, Json(value)).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

// ── Fork handlers ──────────────────────────────────────────────────────

#[derive(serde::Deserialize, Default, ToSchema)]
pub struct ForkRequest {
    pub org: Option<String>,
    /// Destination name. Defaults to the source repository name.
    pub name: Option<String>,
    /// Copy only the default branch and its reachable history. No tags are copied.
    #[serde(default)]
    pub default_branch_only: bool,
}

/// POST /api/v1/repos/:owner/:name/fork
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/fork",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body = ForkRequest,
    responses(
        (status = 202, description = "Fork created", body = RepoResponse),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 409, description = "Repository already exists at destination", body = serde_json::Value),
    ),
)]
pub async fn fork_repo_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let request: ForkRequest = if body.is_empty() {
        // Older clients call the route without a body.
        ForkRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(request) => request,
            Err(_) => {
                return AppError::bad_request("invalid fork request body").into_response();
            }
        }
    };
    if let Some(org) = request.org.as_deref() {
        if org.trim().is_empty() || org.trim() != org {
            return AppError::bad_request("invalid target organization").into_response();
        }
    }
    let (_repo, user_id) = match require_authenticated_read(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };
    // Extract claims for audit log username
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response();
        }
    };

    match rg_core::repo::service::fork_repo(
        &state.db,
        user_id,
        &owner,
        &name,
        rg_core::repo::service::ForkOptions {
            org: request.org.as_deref(),
            name: request.name.as_deref(),
            default_branch_only: request.default_branch_only,
        },
        &state.repo_root,
    )
    .await
    {
        Ok(repo) => {
            // Record audit log
            let details = serde_json::json!({
                "source_owner": owner,
                "source_name": name,
                "fork_owner": claims.username,
                "target_org": request.org,
                "fork_name": repo.name,
                "default_branch_only": request.default_branch_only,
            });
            let namespace = request.org.as_deref().unwrap_or(&claims.username);
            let resource_name = format!("{namespace}/{}", repo.name);
            record_audit(
                &state.db,
                user_id,
                &claims.username,
                "repo.fork",
                Some("repo"),
                Some(repo.id),
                Some(&resource_name),
                &headers,
                Some(details),
            )
            .await;

            let mut value = serde_json::json!(repo);
            if request.default_branch_only {
                value["default_branch_only"] = serde_json::json!(true);
            }
            (StatusCode::ACCEPTED, Json(value)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/forks
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/forks",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Readable forks, including their owner namespaces", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Repository access or token scope denied"),
    ),
)]
pub async fn list_forks_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(params): Query<PaginationParams>,
) -> Result<Json<PaginatedResponse<rg_db::ops::repo_ops::ForkListEntry>>, AppError> {
    let repo = require_read(&state, &headers, &owner, &name).await?;
    let pagination = params.clamp();
    let limit = pagination.limit();
    let offset = (pagination.page - 1).saturating_mul(limit);
    let reader_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    let (forks, total) =
        rg_core::repo::service::list_forks(&state.db, repo.id, reader_id, offset, limit).await?;
    Ok(Json(PaginatedResponse::new(forks, &pagination, total)))
}

// ── Transfer handler ──────────────────────────────────────────────────

#[derive(serde::Deserialize, ToSchema)]
pub struct TransferRequest {
    pub new_owner: String,
}

/// POST /api/v1/repos/:owner/:name/transfer
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/transfer",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn transfer_repo_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<TransferRequest>,
) -> impl IntoResponse {
    let (_repo, user_id) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };
    // Extract claims for audit log username
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response();
        }
    };

    match rg_core::repo::service::transfer_repo(
        &state.db,
        user_id,
        &owner,
        &name,
        &body.new_owner,
        &state.repo_root,
    )
    .await
    {
        Ok(repo) => {
            // Record audit log
            let details = serde_json::json!({
                "old_owner": owner,
                "new_owner": body.new_owner,
                "name": name
            });
            let resource_name = format!("{}/{}", body.new_owner, name);
            record_audit(
                &state.db,
                user_id,
                &claims.username,
                "repo.transfer",
                Some("repo"),
                Some(repo.id),
                Some(&resource_name),
                &headers,
                Some(details),
            )
            .await;

            (StatusCode::OK, Json(serde_json::json!(repo))).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── Commit Status handlers ─────────────────────────────────────────────

#[derive(serde::Deserialize, ToSchema)]
pub struct CreateCommitStatusRequest {
    pub state: String,
    pub context: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
}

/// POST /api/v1/repos/:owner/:name/statuses/:sha
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/statuses/{sha}",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("sha" = String, Path, description = "sha"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn create_commit_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, sha)): Path<(String, String, String)>,
    Json(body): Json<CreateCommitStatusRequest>,
) -> impl IntoResponse {
    let (repo, user_id) = match require_write(&state, &headers, &owner, &name).await {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };

    match rg_core::repo::service::create_commit_status(
        &state.db,
        repo.id,
        &sha,
        &body.state,
        &body.context,
        body.description.as_deref(),
        body.target_url.as_deref(),
        user_id,
    )
    .await
    {
        Ok(status) => (StatusCode::CREATED, Json(serde_json::json!(status))).into_response(),
        Err(e) => AppError::bad_request(e.to_string()).into_response(),
    }
}

/// GET /api/v1/repos/:owner/:name/commits/:sha/statuses
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/commits/{sha}/statuses",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("sha" = String, Path, description = "sha"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_commit_statuses(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, sha)): Path<(String, String, String)>,
) -> impl IntoResponse {
    if let Err(e) = require_read(&state, &headers, &owner, &name).await {
        return e.into_response();
    }

    match rg_core::repo::service::list_commit_statuses(&state.db, &owner, &name, &sha).await {
        Ok(statuses) => (StatusCode::OK, Json(serde_json::json!(statuses))).into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

#[derive(serde::Deserialize)]
pub struct StatusOptions {
    #[serde(default)]
    include_ci: bool,
}

/// GET /api/v1/repos/:owner/:name/commits/:sha/status
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/commits/{sha}/status",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("sha" = String, Path, description = "sha"),
        ("include_ci" = Option<bool>, Query, description = "Include the latest native pipeline for this exact commit"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_combined_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, sha)): Path<(String, String, String)>,
    axum::extract::Query(options): axum::extract::Query<StatusOptions>,
) -> impl IntoResponse {
    if let Err(e) = require_read(&state, &headers, &owner, &name).await {
        return e.into_response();
    }

    match rg_core::repo::service::combined_status_with_ci(
        &state.db,
        &owner,
        &name,
        &sha,
        options.include_ci,
    )
    .await
    {
        Ok(combined) => (StatusCode::OK, Json(combined)).into_response(),
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}

// ── Template listing endpoints ─────────────────────────────────────────

/// GET /api/v1/repos/templates/gitignores
/// List available .gitignore templates.
#[utoipa::path(
    get,
    path = "/repos/templates/gitignores",
    tag = "Repositories",
    responses(
        (status = 200, description = "List of .gitignore template options", body = serde_json::Value),
    )
)]
pub async fn list_gitignore_templates() -> impl IntoResponse {
    let options = rg_core::repo::templates::gitignore_options();
    (StatusCode::OK, Json(serde_json::json!({ "data": options }))).into_response()
}

/// GET /api/v1/repos/templates/licenses
/// List available LICENSE templates.
#[utoipa::path(
    get,
    path = "/repos/templates/licenses",
    tag = "Repositories",
    responses(
        (status = 200, description = "List of LICENSE template options", body = serde_json::Value),
    )
)]
pub async fn list_license_templates() -> impl IntoResponse {
    let options = rg_core::repo::templates::license_options();
    (StatusCode::OK, Json(serde_json::json!({ "data": options }))).into_response()
}

/// GET /api/v1/repos/templates/gitignores/{key}
/// Show one .gitignore template including its content.
#[utoipa::path(
    get,
    path = "/repos/templates/gitignores/{key}",
    tag = "Repositories",
    params(("key" = String, Path, description = "Template key")),
    responses(
        (status = 200, description = "Template metadata and content", body = serde_json::Value),
        (status = 404, description = "Template not found", body = crate::error::ErrorResponse),
    )
)]
pub async fn get_gitignore_template(Path(key): Path<String>) -> impl IntoResponse {
    let Some(template) = rg_core::repo::templates::gitignore_content(&key) else {
        return AppError::not_found("template not found").into_response();
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "key": template.key,
            "name": template.name,
            "description": template.description,
            "content": template.content,
        })),
    )
        .into_response()
}

/// GET /api/v1/repos/templates/licenses/{key}
/// Show one license template including its content.
#[utoipa::path(
    get,
    path = "/repos/templates/licenses/{key}",
    tag = "Repositories",
    params(("key" = String, Path, description = "Template key")),
    responses(
        (status = 200, description = "Template metadata and content", body = serde_json::Value),
        (status = 404, description = "Template not found", body = crate::error::ErrorResponse),
    )
)]
pub async fn get_license_template(Path(key): Path<String>) -> impl IntoResponse {
    let Some(template) = rg_core::repo::templates::license_content(&key) else {
        return AppError::not_found("template not found").into_response();
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "key": template.key,
            "name": template.name,
            "description": template.description,
            "content": template.content,
        })),
    )
        .into_response()
}

/// GET /api/v1/repos/templates/readmes
/// List available README templates.
#[utoipa::path(
    get,
    path = "/repos/templates/readmes",
    tag = "Repositories",
    responses(
        (status = 200, description = "List of README template options", body = serde_json::Value),
    )
)]
pub async fn list_readme_templates() -> impl IntoResponse {
    let options = rg_core::repo::templates::readme_options();
    (StatusCode::OK, Json(serde_json::json!({ "data": options }))).into_response()
}

/// GET /api/v1/repos/templates/labels
/// List available default label sets.
#[utoipa::path(
    get,
    path = "/repos/templates/labels",
    tag = "Repositories",
    responses(
        (status = 200, description = "List of label set options", body = serde_json::Value),
    )
)]
pub async fn list_label_sets() -> impl IntoResponse {
    let options = rg_core::repo::templates::label_set_options();
    (StatusCode::OK, Json(serde_json::json!({ "data": options }))).into_response()
}

// ── Public repository listing (Explore) ───────────────────────────────

#[derive(Deserialize)]
pub struct ExploreQuery {
    pub page: Option<u64>,
    pub per_page: Option<u64>,
}

/// GET /api/v1/repos/explore
/// List public repositories for the explore page.
#[utoipa::path(
    get,
    path = "/repos/explore",
    tag = "Repositories",
    params(
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Paginated list of public repositories", body = PaginatedRepoResponse),
    )
)]
pub async fn explore(
    State(state): State<AppState>,
    Query(params): Query<ExploreQuery>,
) -> impl IntoResponse {
    let pagination = PaginationParams {
        page: params.page.unwrap_or(1),
        per_page: params.per_page.unwrap_or(20),
    }
    .clamp();
    let offset = pagination.offset();
    let limit = pagination.limit();

    match rg_db::ops::repo_ops::list_public_paginated(&state.db, offset, limit).await {
        Ok((data, total)) => {
            // Enrich with owner names
            let enriched: Vec<serde_json::Value> =
                futures::future::join_all(data.iter().map(|repo| async {
                    let owner_name = rg_db::ops::user_ops::find_by_id(&state.db, repo.owner_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|u| u.username)
                        .unwrap_or_else(|| "unknown".to_string());
                    serde_json::json!({
                        "id": repo.id,
                        "owner_id": repo.owner_id,
                        "owner_name": owner_name,
                        "name": repo.name,
                        "description": repo.description,
                        "stars_count": repo.stars_count,
                        "forks_count": repo.forks_count,
                        "updated_at": repo.updated_at,
                    })
                }))
                .await;

            (
                StatusCode::OK,
                Json(PaginatedResponse::new(enriched, &pagination, total as u64)),
            )
                .into_response()
        }
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
}
