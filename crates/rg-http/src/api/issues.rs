//! REST API handlers for Issues and Issue Comments.

mod develop;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::{Extension, Json};
use rg_db::ops::issue_ops::IssueSort;
use serde::de::Error as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

use crate::api::auth::extract_claims;
use crate::api::repo_access;
use crate::error::AppError;
use crate::pagination::{PaginatedResponse, PaginationParams};
use crate::AppState;

// ── Request / Response types ────────────────────────────────────────────

/// Deserialize a tri-state i64 field (PATCH semantics):
/// absent → `None` (leave untouched), JSON `null` → `Some(None)` (clear),
/// integer → `Some(Some(n))` (set). Plain `Option<Option<T>>` cannot tell
/// a JSON `null` apart from a missing field, so we deserialize the raw value.
pub(crate) fn de_clearable_i64<'de, D>(d: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::de::Deserializer<'de>,
{
    let v = Value::deserialize(d)?;
    match v {
        Value::Null => Ok(Some(None)),
        Value::Number(n) => n
            .as_i64()
            .map(|i| Some(Some(i)))
            .ok_or_else(|| D::Error::custom("expected an integer or null")),
        _ => Err(D::Error::custom("expected an integer or null")),
    }
}

/// Deserialize a tri-state String field (PATCH semantics):
/// absent → `None` (leave untouched), JSON `null` → `Some(None)` (clear),
/// string → `Some(Some(s))` (set).
pub(crate) fn de_clearable_str<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::de::Deserializer<'de>,
{
    let v = Value::deserialize(d)?;
    match v {
        Value::Null => Ok(Some(None)),
        Value::String(s) => Ok(Some(Some(s))),
        _ => Err(D::Error::custom("expected a string or null")),
    }
}

#[derive(Deserialize, serde::Serialize, utoipa::ToSchema)]
pub struct CreateIssueRequest {
    pub title: String,
    /// bug, feature or task. Omit to leave the type unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub milestone_id: Option<i64>,
    /// Usernames to assign (ISSUE-105). Requires write access.
    #[serde(default)]
    pub assignees: Option<Vec<String>>,
    /// Parent issue number in the same repository.
    #[serde(default)]
    pub parent: Option<i64>,
    /// Issues whose parent becomes the new issue.
    #[serde(default)]
    pub children: Option<Vec<i64>>,
    /// Issues blocked by the new issue.
    #[serde(default)]
    pub blocks: Option<Vec<i64>>,
    /// Issues that block the new issue.
    #[serde(default)]
    pub blocked_by: Option<Vec<i64>>,
    #[schema(ignore)]
    issue_form: Option<IssueFormSubmission>,
}

#[derive(Deserialize, serde::Serialize, utoipa::ToSchema)]
struct IssueFormSubmission {
    file_name: String,
    version: String,
    #[serde(default)]
    #[schema(value_type = Object)]
    answers: BTreeMap<String, rg_core::issue_template::FormAnswer>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdateIssueRequest {
    /// bug, feature or task; null clears; omit to preserve.
    #[serde(default, deserialize_with = "de_clearable_str")]
    #[schema(value_type = Option<String>)]
    pub issue_type: Option<Option<String>>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    /// Replace the label set; an empty array clears all labels.
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    /// Incrementally add labels by name.
    #[serde(default)]
    pub add_labels: Option<Vec<String>>,
    /// Incrementally remove labels by name.
    #[serde(default)]
    pub remove_labels: Option<Vec<String>>,
    /// Replace the full assignee set by username; empty clears all assignees.
    #[serde(default)]
    pub assignees: Option<Vec<String>>,
    /// Incrementally add assignees by username.
    #[serde(default)]
    pub add_assignees: Option<Vec<String>>,
    /// Incrementally remove assignees by username.
    #[serde(default)]
    pub remove_assignees: Option<Vec<String>>,
    #[serde(default, deserialize_with = "de_clearable_i64")]
    pub assignee_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "de_clearable_i64")]
    pub milestone_id: Option<Option<i64>>,
    /// Optimistic concurrency token: the issue's `updated_at` from a previous
    /// response. A mismatch returns 409 VERSION_CONFLICT.
    #[serde(default)]
    pub expected_updated_at: Option<String>,
    /// Set/replace (`number`) or clear (`null`) the parent; absent leaves it unchanged.
    #[serde(default, deserialize_with = "de_clearable_i64")]
    pub parent: Option<Option<i64>>,
    /// Add child issues (their parent becomes this issue).
    #[serde(default)]
    pub add_children: Option<Vec<i64>>,
    /// Remove child issues whose parent is this issue.
    #[serde(default)]
    pub remove_children: Option<Vec<i64>>,
    /// Add issues that block this issue.
    #[serde(default)]
    pub add_blocked_by: Option<Vec<i64>>,
    /// Remove blockers of this issue.
    #[serde(default)]
    pub remove_blocked_by: Option<Vec<i64>>,
    /// Add issues blocked by this issue.
    #[serde(default)]
    pub add_blocks: Option<Vec<i64>>,
    /// Remove issues blocked by this issue.
    #[serde(default)]
    pub remove_blocks: Option<Vec<i64>>,
}

#[derive(Deserialize)]
pub struct UpdateCommentRequest {
    pub body: String,
}

#[derive(Deserialize)]
pub struct CreateCommentRequest {
    pub body: String,
}

#[derive(Deserialize)]
pub struct ReactionRequest {
    /// One of `+1`, `-1`, `laugh`, `confused`, `heart`, `hooray`, `rocket`, `eyes`
    pub content: String,
}

/// Aggregated reaction summary for one target, consumed by the SPA.
#[derive(Serialize)]
pub struct ReactionSummary {
    pub content: String,
    pub count: i64,
    /// Whether the current viewer (when authenticated) reacted with this content
    pub reacted_by_me: bool,
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// Explicit advanced search query.
    pub query: Option<String>,
    /// A user mentioned in the title, body or discussion.
    pub mention: Option<String>,
    /// bug, feature, task, or none (untyped).
    pub issue_type: Option<String>,
    pub state: Option<String>,
    #[serde(default)]
    pub labels: Option<String>,
    /// Filter by an exact repository label ID in addition to any label names.
    pub label_id: Option<i64>,
    /// Filter by assignee username (ISSUE-105).
    #[serde(default)]
    pub assignee: Option<String>,
    /// Filter by author username.
    #[serde(default)]
    pub author: Option<String>,
    /// Filter by milestone: `{id}`, `none` (no milestone) or `*` (any milestone).
    #[serde(default)]
    pub milestone: Option<String>,
    /// Case-insensitive substring of the issue title or body.
    pub q: Option<String>,
    #[serde(default)]
    pub sort: Option<IssueSort>,
    #[serde(flatten)]
    pub pagination: PaginationParams,
}

#[derive(Serialize)]
pub struct IssueResponse {
    #[serde(flatten)]
    pub issue: rg_db::entities::issue::Model,
    pub author: Option<String>,
    /// Assignee usernames (primary first) — ISSUE-105.
    pub assignees: Vec<String>,
    /// Milestone title when the issue belongs to a milestone (A3 enrich).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_title: Option<String>,
}

#[derive(Deserialize)]
pub struct SetAssigneesRequest {
    /// Assignee usernames; empty list clears all assignees.
    #[serde(default)]
    pub assignees: Vec<String>,
}

/// Resolve the `@me` list filter to the authenticated actor. Anonymous
/// callers and missing actors are refused explicitly instead of treating `@me`
/// as a username or dropping the filter.
async fn resolve_me_filter_user(
    state: &AppState,
    actor_id: Option<i64>,
    field: &str,
) -> Result<i64, AppError> {
    let Some(actor_id) = actor_id else {
        return Err(AppError::bad_request("@me needs an authenticated caller"));
    };
    let user = rg_db::ops::user_ops::find_by_id(&state.db, actor_id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::bad_request("the acting account no longer exists"))?;
    let _ = field;
    Ok(user.id)
}

/// List valid Markdown and YAML issue templates from the repository default branch.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issue_templates",
    tag = "Issues",
    responses(
        (status = 200, description = "Gitea-compatible issue templates", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = serde_json::Value),
    ),
)]
pub async fn list_issue_templates(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let path = state.repo_root.join(format!("{owner}/{repo}.git"));
    let default_branch = repo_model.default_branch;
    match tokio::task::spawn_blocking(move || {
        rg_core::issue_template::discover_issue_templates(&path, &default_branch)
    })
    .await
    {
        Ok(Ok(discovery)) => {
            for (file, error) in discovery.errors {
                tracing::warn!(%file, %error, "ignored invalid issue template");
            }
            (StatusCode::OK, Json(discovery.templates)).into_response()
        }
        Ok(Err(error)) => AppError::internal(error).into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

/// Read `.gitea`/`.github` issue chooser configuration.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issue_config",
    tag = "Issues",
    responses((status = 200, body = serde_json::Value)),
)]
pub async fn get_issue_config(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let path = state.repo_root.join(format!("{owner}/{repo}.git"));
    let default_branch = repo_model.default_branch;
    match tokio::task::spawn_blocking(move || {
        rg_core::issue_template::read_issue_config(&path, &default_branch)
    })
    .await
    {
        Ok(Ok(config)) => (StatusCode::OK, Json(config)).into_response(),
        Ok(Err(error)) => AppError::from(error).into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

#[derive(Serialize)]
pub struct IssueConfigValidation {
    valid: bool,
    message: String,
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issue_config/validate",
    tag = "Issues",
    responses((status = 200, body = serde_json::Value)),
)]
pub async fn validate_issue_config(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let path = state.repo_root.join(format!("{owner}/{repo}.git"));
    let default_branch = repo_model.default_branch;
    match tokio::task::spawn_blocking(move || {
        rg_core::issue_template::read_issue_config(&path, &default_branch)
    })
    .await
    {
        Ok(Ok(_)) => Json(IssueConfigValidation {
            valid: true,
            message: String::new(),
        })
        .into_response(),
        // A malformed config is a verdict, not a failure: report it with the
        // content-level message. Anything else (unreadable repository, ...)
        // is an internal error and must not be echoed to the client.
        Ok(Err(rg_core::error::CoreError::InvalidInput(message))) => Json(IssueConfigValidation {
            valid: false,
            message,
        })
        .into_response(),
        Ok(Err(error)) => AppError::from(error).into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pull_request_template",
    tag = "Pull Requests",
    responses(
        (status = 200, body = serde_json::Value),
        (status = 204, description = "No pull request template"),
    ),
)]
pub async fn get_pull_request_template(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let path = state.repo_root.join(format!("{owner}/{repo}.git"));
    let default_branch = repo_model.default_branch;
    match tokio::task::spawn_blocking(move || {
        rg_core::issue_template::read_pull_request_template(&path, &default_branch)
    })
    .await
    {
        Ok(Ok(Some(template))) => (StatusCode::OK, Json(template)).into_response(),
        Ok(Ok(None)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => AppError::internal(error).into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

#[derive(Serialize)]
pub struct CommentResponse {
    #[serde(flatten)]
    pub comment: rg_db::entities::issue_comment::Model,
    pub author: Option<String>,
    /// T26: who wrote it (person or agent, and an agent's owner). `null` when
    /// the account no longer exists. Additive: `author` is unchanged.
    pub author_ref: Option<rg_core::agent::ActorRef>,
}

// ── Issue handlers ──────────────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("state" = Option<String>, Query, description = "open, closed or all"),
        ("issue_type" = Option<String>, Query, description = "bug, feature, task, or none"),
        ("labels" = Option<String>, Query, description = "Comma-separated label names"),
        ("assignee" = Option<String>, Query, description = "Assignee username, or @me for the authenticated caller"),
        ("author" = Option<String>, Query, description = "Author username, or @me for the authenticated caller"),
        ("milestone" = Option<String>, Query, description = "Milestone id, none or *"),
        ("q" = Option<String>, Query, description = "Search issue titles and bodies"),
        ("query" = Option<String>, Query, description = "Repository-scoped advanced search query. Cannot be combined with q"),
        ("mention" = Option<String>, Query, description = "Filter issues that mention this username or @me"),
        ("sort" = Option<String>, Query, description = "newest (default), oldest, recently_updated, least_recently_updated"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_issues(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    grant: Option<Extension<super::org_grants::GrantAccess>>,
    Query(params): Query<ListQuery>,
) -> impl IntoResponse {
    use rg_db::ops::issue_ops::{list_by_repo_filtered, IssueFilters, MilestoneFilter};

    let repository = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repository) => repository,
        Err(e) => return e.into_response(),
    };
    if let Err(error) = super::org_grants::ensure_repository(grant.as_deref(), &repository) {
        return error.into_response();
    }
    if let Some(value) = params.issue_type.as_deref() {
        if let Err(error) = rg_core::issue::lifecycle::validate_issue_type(value, true) {
            return AppError::from(error).into_response();
        }
    }
    let pagination = params.pagination.clamp();
    if params.query.is_some() || params.mention.is_some() {
        let scope = super::list_query::Scope {
            state: &state,
            headers: &headers,
            owner: &owner,
            name: &repo,
            grant: grant.as_deref(),
        };
        return super::list_query::within_budget(query_issues(&scope, &params, &pagination))
            .await
            .into_response();
    }
    let limit = pagination.limit();
    let keyword = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    if keyword.is_some_and(|q| q.chars().count() > 200) {
        return AppError::bad_request("issue search must be at most 200 characters")
            .into_response();
    }
    let actor_id = super::auth::extract_user_id(&headers, &state.jwt_secret);
    let assignee = match params.assignee.as_deref().map(str::trim) {
        Some("") => {
            return AppError::bad_request("assignee filter cannot be empty").into_response();
        }
        Some("@me") => match resolve_me_filter_user(&state, actor_id, "assignee").await {
            Ok(id) => Some(id),
            Err(error) => return error.into_response(),
        },
        Some(username) => match rg_db::ops::user_ops::find_by_username(&state.db, username).await {
            Ok(Some(user)) => Some(user.id),
            Ok(None) => {
                return AppError::not_found(format!("unknown assignee: {username}"))
                    .into_response();
            }
            Err(e) => return AppError::from(e).into_response(),
        },
        None => None,
    };
    let author = match params.author.as_deref().map(str::trim) {
        Some("") => {
            return AppError::bad_request("author filter cannot be empty").into_response();
        }
        Some("@me") => match resolve_me_filter_user(&state, actor_id, "author").await {
            Ok(id) => Some(id),
            Err(error) => return error.into_response(),
        },
        Some(username) => match rg_db::ops::user_ops::find_by_username(&state.db, username).await {
            Ok(Some(user)) => Some(user.id),
            Ok(None) => {
                return AppError::not_found(format!("unknown author: {username}")).into_response();
            }
            Err(e) => return AppError::from(e).into_response(),
        },
        None => None,
    };
    let milestone = match params.milestone.as_deref().map(str::trim) {
        None | Some("") => None,
        Some("none") => Some(MilestoneFilter::None),
        Some("*") => Some(MilestoneFilter::Any),
        Some(raw) => match raw.parse::<i64>() {
            Ok(id) if id > 0 => Some(MilestoneFilter::Id(id)),
            _ => {
                return AppError::bad_request(format!(
                    "invalid milestone filter '{raw}': expected an id, 'none' or '*'"
                ))
                .into_response();
            }
        },
    };

    let mut label_ids: Vec<i64> = params.label_id.into_iter().collect();
    if let Some(raw) = params.labels.as_deref() {
        let names: std::collections::BTreeSet<_> = raw
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        if !names.is_empty() {
            let labels = match rg_db::ops::label_ops::list_by_repo(&state.db, repository.id).await {
                Ok(labels) => labels,
                Err(e) => return AppError::from(e).into_response(),
            };
            let matching: Vec<_> = labels
                .iter()
                .filter(|label| names.contains(label.name.as_str()))
                .map(|label| label.id)
                .collect();
            if matching.len() != names.len() {
                return Json(PaginatedResponse::<IssueResponse>::new(
                    Vec::new(),
                    &pagination,
                    0,
                ))
                .into_response();
            }
            label_ids.extend(matching);
            label_ids.sort_unstable();
            label_ids.dedup();
        }
    }

    let filters = IssueFilters {
        issue_type: params.issue_type.as_deref(),
        state: params.state.as_deref(),
        milestone,
        label_ids: &label_ids,
        assignee_id: assignee,
        author_id: author,
        keyword,
        sort: params.sort.unwrap_or_default(),
    };
    match list_by_repo_filtered(
        &state.db,
        repository.id,
        filters,
        (pagination.page - 1).saturating_mul(limit),
        limit,
    )
    .await
    {
        Ok((data, total)) => {
            let data = issues_with_authors(&state.db, data).await;
            Json(PaginatedResponse::new(data, &pagination, total as u64)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

async fn query_issues(
    scope: &super::list_query::Scope<'_>,
    params: &ListQuery,
    pagination: &PaginationParams,
) -> Result<Json<Value>, AppError> {
    use rg_core::search::filters::Kind;
    use rg_db::entities::issue;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    if params.q.is_some() || params.label_id.is_some() || params.sort.is_some() {
        return Err(AppError::bad_request(
            "advanced issue queries conflict with q, label_id and sort parameters; use query qualifiers for labels and sorting",
        ));
    }
    let mut filters = super::list_query::filters(
        params.query.as_deref(),
        Kind::Issues,
        [
            (
                "state",
                params.state.as_deref().filter(|state| *state != "all"),
            ),
            ("author", params.author.as_deref()),
            ("assignee", params.assignee.as_deref()),
            ("milestone", params.milestone.as_deref()),
            ("mentions", params.mention.as_deref()),
        ],
        params
            .labels
            .as_deref()
            .into_iter()
            .flat_map(|labels| labels.split(',')),
    )?;
    filters.issue_type.clone_from(&params.issue_type);
    let page = scope.search(Kind::Issues, filters, pagination).await?;
    let rows = if page.ids.is_empty() {
        Vec::new()
    } else {
        issue::Entity::find()
            .filter(issue::Column::RepoId.eq(page.repository_id))
            .filter(issue::Column::DeletedAt.is_null())
            .filter(issue::Column::Id.is_in(page.ids.iter().copied()))
            .all(&scope.state.db)
            .await?
    };
    let rows = super::list_query::in_search_order(rows, |issue| issue.id, &page)?;
    let data = issues_with_authors(&scope.state.db, rows).await;
    scope.respond(page, data, pagination).await
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/{number}",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_issue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    match rg_core::issue::get_issue(&state.db, &owner, &repo, number).await {
        Ok(issue) => match issue_close_detail(&state, &headers, issue).await {
            Ok(issue) => (StatusCode::OK, Json(issue)).into_response(),
            Err(error) => error.into_response(),
        },
        Err(rg_core::error::CoreError::NotFound(message)) => {
            // A transferred issue keeps its old reference alive: redirect the
            // old repository/number to the issue's new location.
            match transferred_issue_location(&state, &headers, repo_model.id, number).await {
                Ok(Some(location)) => (
                    StatusCode::PERMANENT_REDIRECT,
                    [
                        (axum::http::header::LOCATION, location),
                        (
                            axum::http::header::CACHE_CONTROL,
                            "private, no-store".to_owned(),
                        ),
                    ],
                )
                    .into_response(),
                Ok(None) => AppError::not_found(message).into_response(),
                Err(error) => AppError::from(error).into_response(),
            }
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

// The middleware checked the source path, not this second repository.
async fn token_allows_destination(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> rg_core::error::CoreResult<bool> {
    let Some(claims) = extract_claims(headers, &state.jwt_secret) else {
        return Ok(true);
    };
    let Some(tid) = claims.tid else {
        return Ok(true);
    };
    let Some(token) = rg_db::ops::token_ops::find_by_id(&state.db, tid).await? else {
        return Ok(false);
    };
    if token.user_id.to_string() != claims.sub
        || token.expires_at.is_some_and(|t| t <= chrono::Utc::now())
    {
        return Ok(false);
    }
    use rg_core::auth::pat_scope::{parse_repo_allowlist, repo_in_allowlist};
    Ok(token
        .repo_allowlist
        .as_deref()
        .is_none_or(|raw| repo_in_allowlist(owner, name, &parse_repo_allowlist(raw))))
}

async fn transferred_issue_location(
    state: &AppState,
    headers: &HeaderMap,
    from_repo_id: i64,
    from_number: i64,
) -> rg_core::error::CoreResult<Option<String>> {
    let Some(target) =
        rg_core::issue::find_transfer_target(&state.db, from_repo_id, from_number).await?
    else {
        return Ok(None);
    };
    let Some(repo) = rg_db::ops::repo_ops::find_by_id(&state.db, target.to_repo_id).await? else {
        return Ok(None);
    };
    let owner = rg_core::repo::service::repo_namespace(&state.db, &repo).await?;
    let actor = super::auth::extract_user_id(headers, &state.jwt_secret);
    if !token_allows_destination(state, headers, &owner, &repo.name).await?
        || !rg_core::repo::service::can_read_repo(&state.db, &repo, actor).await?
        || !rg_core::repo::features::get(&state.db, repo.id)
            .await?
            .issues_enabled
    {
        return Ok(None);
    }
    Ok(Some(format!(
        "/api/v1/repos/{owner}/{}/issues/{}",
        repo.name, target.to_number
    )))
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = CreateIssueRequest),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn create_issue(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    grant: Option<Extension<super::org_grants::GrantAccess>>,
    Json(req): Json<CreateIssueRequest>,
) -> impl IntoResponse {
    let user_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };

    // Design decision: issue creation requires only read access (not write),
    // consistent with GitHub's behavior where any authenticated user with read
    // access can open issues. Write access is enforced for issue updates that
    // touch management fields (labels, assignee, milestone) and for creating
    // with assignees pre-set (ISSUE-105).
    let repo_model = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    if let Err(error) = super::org_grants::ensure_repository(grant.as_deref(), &repo_model) {
        return error.into_response();
    }
    if repo_model.archived {
        return AppError::forbidden("repository is archived").into_response();
    }

    // Assigning users or attaching labels/milestones are management fields:
    // they require write access (same rule as PATCH).
    let relation_input = rg_core::issue::relations::IssueRelationInput {
        parent: req.parent,
        children: req.children.clone().unwrap_or_default(),
        blocks: req.blocks.clone().unwrap_or_default(),
        blocked_by: req.blocked_by.clone().unwrap_or_default(),
    };
    let touches_management = req.issue_type.is_some()
        || req.assignees.as_ref().is_some_and(|l| !l.is_empty())
        || req.labels.as_ref().is_some_and(|l| !l.is_empty())
        || req.milestone_id.is_some()
        || !relation_input.is_empty();
    if touches_management {
        let can_write =
            rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(user_id))
                .await
                .unwrap_or(false);
        if !can_write {
            return AppError::forbidden(
                "setting type, labels, assignees, milestone or relationships at creation requires write access",
            )
            .into_response();
        }
    }

    // Input validation
    let title = match super::validation::require_valid_text(
        &req.title,
        super::validation::MAX_TITLE_LEN,
        "issue title",
    ) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let recovery = match super::write_recovery::key(
        &headers,
        repo_model.id,
        user_id,
        rg_core::write_receipt::Operation::IssueCreate,
        &req,
    ) {
        Ok(key) => key,
        Err(error) => return error.into_response(),
    };
    let body = if let Some(form) = req.issue_form {
        if req.body.is_some() {
            return AppError::bad_request("submit either an issue body or issue form answers")
                .into_response();
        }
        let storage_owner =
            match super::ci::resolve_repo_storage_owner(&state, &repo_model, &owner).await {
                Ok(storage_owner) => storage_owner,
                Err(error) => return error.into_response(),
            };
        if let Err(error) =
            super::repo_content::validate_owner_repo(&storage_owner, &repo_model.name)
        {
            return error.into_response();
        }
        let path = state
            .repo_root
            .join(format!("{storage_owner}/{}.git", repo_model.name));
        match render_issue_form(path, repo_model.default_branch, form).await {
            Ok(body) => Some(body),
            Err(error) => return error.into_response(),
        }
    } else {
        req.body
    };
    if let Err(e) = super::validation::validate_optional_text(
        &body,
        super::validation::MAX_BODY_LEN,
        "issue body",
    ) {
        return e.into_response();
    }

    match rg_core::issue::create_issue_with_receipt(
        &state.db,
        repo_model.id,
        user_id,
        title,
        body,
        req.labels,
        req.milestone_id,
        req.assignees.filter(|l| !l.is_empty()),
        relation_input,
        req.issue_type,
        recovery.as_ref(),
    )
    .await
    {
        Ok(issue) => {
            let issue = issue_with_author(&state.db, issue).await;
            (StatusCode::CREATED, Json(issue)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

async fn render_issue_form(
    repository: std::path::PathBuf,
    default_branch: String,
    submission: IssueFormSubmission,
) -> Result<String, AppError> {
    let IssueFormSubmission {
        file_name,
        version,
        answers,
    } = submission;
    let result = super::repo_content::run_blocking(move || {
        let current =
            rg_core::issue_template::read_issue_form(&repository, &default_branch, &file_name)?;
        Ok(current
            .filter(|form| form.version == version)
            .map(|form| form.render(answers)))
    })
    .await?;
    match result {
        Some(Ok(body)) => Ok(body),
        Some(Err(error)) => {
            Err(
                AppError::coded(StatusCode::BAD_REQUEST, "INVALID_ISSUE_FORM", &error)
                    .with_details(serde_json::json!({ "field": error.field })),
            )
        }
        None => Err(AppError::conflict_because(
            "ISSUE_FORM_CHANGED",
            true,
            "the issue form changed since it was opened",
            serde_json::json!({}),
            "go back to the template chooser and open the form again",
        )),
    }
}

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/issues/{number}",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body(content = UpdateIssueRequest),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn update_issue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<UpdateIssueRequest>,
) -> impl IntoResponse {
    let user_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };

    let existing = match rg_core::issue::get_issue(&state.db, &owner, &repo, number).await {
        Ok(issue) => issue,
        Err(e) => return AppError::from(e).into_response(),
    };

    let repo_model = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &repo)
        .await
    {
        Ok(Some(repo)) => repo,
        Ok(None) => return AppError::not_found("repository not found".to_string()).into_response(),
        Err(e) => return AppError::from(e).into_response(),
    };

    let can_write =
        match rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(user_id)).await {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(error = %e, "can_write_repo check failed");
                return AppError::internal("permission check failed").into_response();
            }
        };
    let can_read =
        match rg_core::repo::service::can_read_repo(&state.db, &repo_model, Some(user_id)).await {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(error = %e, "can_read_repo check failed");
                return AppError::internal("permission check failed").into_response();
            }
        };
    let relations = rg_core::issue::relations::RelationPatch {
        parent: req.parent,
        add_children: req.add_children.clone().unwrap_or_default(),
        remove_children: req.remove_children.clone().unwrap_or_default(),
        add_blocked_by: req.add_blocked_by.clone().unwrap_or_default(),
        remove_blocked_by: req.remove_blocked_by.clone().unwrap_or_default(),
        add_blocks: req.add_blocks.clone().unwrap_or_default(),
        remove_blocks: req.remove_blocks.clone().unwrap_or_default(),
    };
    let touches_management_fields = req.issue_type.is_some()
        || req.labels.is_some()
        || req.add_labels.is_some()
        || req.remove_labels.is_some()
        || req.assignees.is_some()
        || req.add_assignees.is_some()
        || req.remove_assignees.is_some()
        || req.assignee_id.is_some()
        || req.milestone_id.is_some()
        || !relations.is_empty();

    if !can_read {
        return AppError::forbidden("access denied").into_response();
    }

    if !can_write && (existing.author_id != user_id || touches_management_fields) {
        return AppError::forbidden("write access required").into_response();
    }
    if repo_model.archived {
        return AppError::forbidden("repository is archived").into_response();
    }

    // Input validation (only on fields being updated)
    if let Some(ref title) = req.title {
        if let Err(e) = super::validation::require_valid_text(
            title,
            super::validation::MAX_TITLE_LEN,
            "issue title",
        ) {
            return e.into_response();
        }
    }
    if let Err(e) = super::validation::validate_optional_text(
        &req.body,
        super::validation::MAX_BODY_LEN,
        "issue body",
    ) {
        return e.into_response();
    }

    let patch = rg_core::issue::IssuePatch {
        title: req.title,
        issue_type: req.issue_type,
        body: req.body,
        state: req.state,
        labels: req.labels,
        add_labels: req.add_labels,
        remove_labels: req.remove_labels,
        assignees: req.assignees,
        add_assignees: req.add_assignees,
        remove_assignees: req.remove_assignees,
        assignee_id: req.assignee_id,
        milestone_id: req.milestone_id,
        expected_updated_at: req.expected_updated_at,
        relations,
    };
    match rg_core::issue::patch_issue(&state.db, &owner, &repo, number, &patch, user_id).await {
        Ok(issue) => {
            let issue = issue_with_author(&state.db, issue).await;
            (StatusCode::OK, Json(issue)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── Comment handlers ────────────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/{number}/comments",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_comments(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }

    match rg_core::issue::list_comments(&state.db, &owner, &repo, number).await {
        Ok(comments) => {
            let comments = comments_with_authors(&state.db, comments).await;
            (StatusCode::OK, Json(comments)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/comments",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn add_comment(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<CreateCommentRequest>,
) -> impl IntoResponse {
    let user_id = match super::auth::extract_user_id(&headers, &state.jwt_secret) {
        Some(id) => id,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };

    let repo_model = match resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };

    // Locked conversations only accept comments from users who can write to
    // the repository (the author of a comment does not bypass the lock).
    match rg_core::issue::get_issue(&state.db, &owner, &repo, number).await {
        Ok(issue) if issue.is_locked => {
            let can_write =
                rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(user_id))
                    .await
                    .unwrap_or(false);
            if !can_write {
                return AppError::forbidden(
                    "issue is locked; only users with write access can comment",
                )
                .into_response();
            }
        }
        Ok(_) => {}
        Err(e) => return AppError::from(e).into_response(),
    }

    match rg_core::issue::add_comment(&state.db, &owner, &repo, number, user_id, req.body).await {
        Ok(comment) => {
            let comment = comment_with_author(&state.db, comment).await;
            (StatusCode::CREATED, Json(comment)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── Issue comment edit/delete (author only) ─────────────────────────────

async fn resolve_owned_comment(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo: &str,
    comment_id: i64,
) -> Result<(rg_db::entities::issue_comment::Model, i64), AppError> {
    let user_id = super::auth::extract_user_id(headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let repo_model = resolve_and_check_read_access(state, headers, owner, repo).await?;
    let comment = rg_db::ops::issue_comment_ops::find_by_id(&state.db, comment_id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("comment not found"))?;
    let issue = rg_db::ops::issue_ops::find_by_id(&state.db, comment.issue_id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("comment not found"))?;
    // Never let a comment id of another repository be reached through this
    // path, even when the caller can read the named repository.
    if issue.repo_id != repo_model.id {
        return Err(AppError::not_found("comment not found"));
    }
    if repo_model.archived {
        return Err(AppError::forbidden("repository is archived"));
    }
    if comment.author_id != user_id {
        return Err(AppError::forbidden(
            "only the comment author can modify this comment",
        ));
    }
    Ok((comment, user_id))
}

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/issues/comments/{comment_id}",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("comment_id" = i64, Path, description = "comment_id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
    ),
)]
pub async fn update_comment(
    State(state): State<AppState>,
    Path((owner, repo, comment_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<UpdateCommentRequest>,
) -> impl IntoResponse {
    let (comment, _user_id) =
        match resolve_owned_comment(&state, &headers, &owner, &repo, comment_id).await {
            Ok(value) => value,
            Err(error) => return error.into_response(),
        };
    match rg_core::issue::update_comment(&state.db, comment.id, req.body).await {
        Ok(updated) => {
            let updated = comment_with_author(&state.db, updated).await;
            (StatusCode::OK, Json(updated)).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/issues/comments/{comment_id}",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("comment_id" = i64, Path, description = "comment_id"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
    ),
)]
pub async fn delete_comment(
    State(state): State<AppState>,
    Path((owner, repo, comment_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (comment, _user_id) =
        match resolve_owned_comment(&state, &headers, &owner, &repo, comment_id).await {
            Ok(value) => value,
            Err(error) => return error.into_response(),
        };
    match rg_core::issue::delete_comment(&state.db, comment.id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

// ── Reactions ───────────────────────────────────────────────────────────

/// Aggregate reaction rows into per-content summaries.
fn summarize_reactions(
    rows: Vec<rg_db::entities::reactions::Model>,
    viewer_id: Option<i64>,
) -> Vec<ReactionSummary> {
    let mut summaries: Vec<ReactionSummary> = Vec::new();
    for row in rows {
        let reacted_by_me = Some(row.user_id) == viewer_id;
        match summaries.iter_mut().find(|s| s.content == row.content) {
            Some(s) => {
                s.count += 1;
                s.reacted_by_me = s.reacted_by_me || reacted_by_me;
            }
            None => summaries.push(ReactionSummary {
                content: row.content,
                count: 1,
                reacted_by_me,
            }),
        }
    }
    summaries
}

fn reaction_error_response(e: rg_core::error::CoreError) -> axum::response::Response {
    AppError::from(e).into_response()
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/{number}/reactions",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "issue number"),
    ),
    responses(
        (status = 200, description = "Aggregated reactions", body = serde_json::Value),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn list_issue_reactions(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = repo_access::require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }
    let viewer = super::auth::extract_user_id(&headers, &state.jwt_secret);
    match rg_core::issue::list_issue_reactions(&state.db, &owner, &repo, number).await {
        Ok(rows) => (StatusCode::OK, Json(summarize_reactions(rows, viewer))).into_response(),
        Err(e) => reaction_error_response(e),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/reactions",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "issue number"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Reaction added (aggregated list returned)", body = serde_json::Value),
        (status = 400, description = "Invalid reaction content", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = serde_json::Value),
        (status = 409, description = "Reaction already exists", body = serde_json::Value),
    ),
)]
pub async fn add_issue_reaction(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<ReactionRequest>,
) -> impl IntoResponse {
    let Some(user_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required".to_string()).into_response();
    };
    if let Err(e) = repo_access::require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }
    match rg_core::issue::add_issue_reaction(
        &state.db,
        &owner,
        &repo,
        number,
        user_id,
        &req.content,
    )
    .await
    {
        Ok(_) => {
            let rows = rg_core::issue::list_issue_reactions(&state.db, &owner, &repo, number)
                .await
                .unwrap_or_default();
            (
                StatusCode::CREATED,
                Json(summarize_reactions(rows, Some(user_id))),
            )
                .into_response()
        }
        Err(e) => reaction_error_response(e),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/issues/{number}/reactions",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "issue number"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Reaction removed (aggregated list returned)", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = serde_json::Value),
    ),
)]
pub async fn remove_issue_reaction(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<ReactionRequest>,
) -> impl IntoResponse {
    let Some(user_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required".to_string()).into_response();
    };
    if let Err(e) = repo_access::require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }
    match rg_core::issue::remove_issue_reaction(
        &state.db,
        &owner,
        &repo,
        number,
        user_id,
        &req.content,
    )
    .await
    {
        Ok(_) => {
            let rows = rg_core::issue::list_issue_reactions(&state.db, &owner, &repo, number)
                .await
                .unwrap_or_default();
            (
                StatusCode::OK,
                Json(summarize_reactions(rows, Some(user_id))),
            )
                .into_response()
        }
        Err(e) => reaction_error_response(e),
    }
}

/// Resolve an issue comment and prove it belongs to `repo`.
///
/// The reaction routes address a comment by id alone, so the repository in the
/// URL is the only thing that authorizes them. Without this check a caller who
/// can read *any* repository could react to comments of a private one by
/// naming the public repository in the path (cross-repository IDOR).
async fn require_comment_in_repo(
    state: &AppState,
    repo: &rg_db::entities::repository::Model,
    comment_id: i64,
) -> Result<rg_db::entities::issue_comment::Model, AppError> {
    let comment = rg_db::ops::issue_comment_ops::find_by_id(&state.db, comment_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::not_found("comment not found"))?;
    let issue = rg_db::ops::issue_ops::find_by_id(&state.db, comment.issue_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::not_found("comment not found"))?;
    if issue.repo_id != repo.id || issue.deleted_at.is_some() {
        return Err(AppError::not_found("comment not found"));
    }
    Ok(comment)
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/comments/{comment_id}/reactions",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("comment_id" = i64, Path, description = "comment id"),
    ),
    responses(
        (status = 200, description = "Aggregated reactions", body = serde_json::Value),
        (status = 404, description = "Comment not found", body = serde_json::Value),
    ),
)]
pub async fn list_comment_reactions(
    State(state): State<AppState>,
    Path((owner, repo, comment_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo = match repo_access::require_read(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = require_comment_in_repo(&state, &repo, comment_id).await {
        return e.into_response();
    }
    let viewer = super::auth::extract_user_id(&headers, &state.jwt_secret);
    match rg_core::issue::list_comment_reactions(&state.db, comment_id).await {
        Ok(rows) => (StatusCode::OK, Json(summarize_reactions(rows, viewer))).into_response(),
        Err(e) => reaction_error_response(e),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/comments/{comment_id}/reactions",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("comment_id" = i64, Path, description = "comment id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Reaction added (aggregated list returned)", body = serde_json::Value),
        (status = 400, description = "Invalid reaction content", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = serde_json::Value),
        (status = 409, description = "Reaction already exists", body = serde_json::Value),
    ),
)]
pub async fn add_comment_reaction(
    State(state): State<AppState>,
    Path((owner, repo, comment_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<ReactionRequest>,
) -> impl IntoResponse {
    let Some(user_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required".to_string()).into_response();
    };
    let repo = match repo_access::require_read(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = require_comment_in_repo(&state, &repo, comment_id).await {
        return e.into_response();
    }
    match rg_core::issue::add_comment_reaction(&state.db, comment_id, user_id, &req.content).await {
        Ok(_) => {
            let rows = rg_core::issue::list_comment_reactions(&state.db, comment_id)
                .await
                .unwrap_or_default();
            (
                StatusCode::CREATED,
                Json(summarize_reactions(rows, Some(user_id))),
            )
                .into_response()
        }
        Err(e) => reaction_error_response(e),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/issues/comments/{comment_id}/reactions",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("comment_id" = i64, Path, description = "comment id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Reaction removed (aggregated list returned)", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = serde_json::Value),
    ),
)]
pub async fn remove_comment_reaction(
    State(state): State<AppState>,
    Path((owner, repo, comment_id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<ReactionRequest>,
) -> impl IntoResponse {
    let Some(user_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required".to_string()).into_response();
    };
    let repo = match repo_access::require_read(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = require_comment_in_repo(&state, &repo, comment_id).await {
        return e.into_response();
    }
    match rg_core::issue::remove_comment_reaction(&state.db, comment_id, user_id, &req.content)
        .await
    {
        Ok(_) => {
            let rows = rg_core::issue::list_comment_reactions(&state.db, comment_id)
                .await
                .unwrap_or_default();
            (
                StatusCode::OK,
                Json(summarize_reactions(rows, Some(user_id))),
            )
                .into_response()
        }
        Err(e) => reaction_error_response(e),
    }
}

// ── Assignees (ISSUE-105) ───────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/{number}/assignees",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Assignee usernames (primary first)", body = serde_json::Value),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn list_issue_assignees(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = repo_access::require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }
    match rg_core::issue::list_issue_assignees(&state.db, &owner, &repo, number).await {
        Ok(assignees) => (
            StatusCode::OK,
            Json(serde_json::json!({ "assignees": assignees })),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/issues/{number}/assignees",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Assignees replaced (current list returned)", body = serde_json::Value),
        (status = 400, description = "Unknown assignee username", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = serde_json::Value),
        (status = 403, description = "Write access required", body = serde_json::Value),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn set_issue_assignees(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<SetAssigneesRequest>,
) -> impl IntoResponse {
    let Some(user_id) = super::auth::extract_user_id(&headers, &state.jwt_secret) else {
        return AppError::unauthorized("authentication required".to_string()).into_response();
    };
    if let Err(e) = repo_access::require_write(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }
    match rg_core::issue::set_issue_assignees(
        &state.db,
        &owner,
        &repo,
        number,
        user_id,
        req.assignees,
    )
    .await
    {
        Ok(assignees) => (
            StatusCode::OK,
            Json(serde_json::json!({ "assignees": assignees })),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── Issue workflow: pin, lock, transfer, develop ────────────────────────

#[derive(Deserialize, utoipa::ToSchema)]
pub struct TransferIssueRequest {
    /// Username or organization that owns the target repository.
    pub new_owner: String,
    /// Name of the target repository.
    pub repo_name: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct DevelopIssueRequest {
    /// Branch repository as OWNER/REPO on this instance. Defaults to the issue repository.
    #[serde(default)]
    branch_repo: Option<String>,
    /// Branch name; defaults to `issue-<number>-<slug>`.
    #[serde(default)]
    pub name: Option<String>,
    /// Base branch. Defaults to the branch repository's default branch.
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DevelopIssueResponse {
    pub issue_number: i64,
    /// Current OWNER/REPO of the new branch.
    pub branch_repo: String,
    pub name: String,
    pub base: String,
    pub sha: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DevelopIssueBranchesResponse {
    branches: Vec<develop::LinkedBranch>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DevelopIdentity {
    pub(crate) source_repo_id: i64,
    pub(crate) issue_id: i64,
    pub(crate) branch_repo_id: i64,
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/pin",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Issue pinned", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required", body = serde_json::Value),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn pin_issue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    set_issue_flag(&state, &headers, &owner, &repo, number, IssueFlag::Pinned).await
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/unpin",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Issue unpinned", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required", body = serde_json::Value),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn unpin_issue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    set_issue_flag(&state, &headers, &owner, &repo, number, IssueFlag::Unpinned).await
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/lock",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body = Option<super::write_recovery::LockRequest>,
    responses(
        (status = 200, description = "Issue locked", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required", body = serde_json::Value),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn lock_issue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    request: Option<Json<super::write_recovery::LockRequest>>,
) -> impl IntoResponse {
    set_issue_lock(
        &state,
        &headers,
        &owner,
        &repo,
        number,
        true,
        request.and_then(|Json(req)| req.reason),
    )
    .await
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/unlock",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Issue unlocked", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required", body = serde_json::Value),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn unlock_issue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    set_issue_lock(&state, &headers, &owner, &repo, number, false, None).await
}

async fn set_issue_lock(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo: &str,
    number: i64,
    locked: bool,
    reason: Option<rg_core::discussion::LockReason>,
) -> Result<Json<IssueResponse>, AppError> {
    let (repo, actor) = repo_access::require_write(state, headers, owner, repo).await?;
    let issue =
        rg_core::issue::set_issue_locked(&state.db, repo.id, number, actor, locked, reason).await?;
    Ok(Json(issue_with_author(&state.db, issue).await))
}

enum IssueFlag {
    Pinned,
    Unpinned,
}

async fn set_issue_flag(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo: &str,
    number: i64,
    flag: IssueFlag,
) -> axum::response::Response {
    let (_repo_model, _user_id) =
        match repo_access::require_write(state, headers, owner, repo).await {
            Ok(pair) => pair,
            Err(error) => return error.into_response(),
        };
    let result = match flag {
        IssueFlag::Pinned => {
            rg_core::issue::set_issue_pinned(&state.db, owner, repo, number, true).await
        }
        IssueFlag::Unpinned => {
            rg_core::issue::set_issue_pinned(&state.db, owner, repo, number, false).await
        }
    };
    match result {
        Ok(issue) => {
            let issue = issue_with_author(&state.db, issue).await;
            (StatusCode::OK, Json(issue)).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/transfer",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body = TransferIssueRequest,
    responses(
        (status = 200, description = "Issue transferred", body = serde_json::Value),
        (status = 400, description = "Invalid transfer target", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required on both repositories", body = serde_json::Value),
        (status = 404, description = "Issue or target repository not found", body = serde_json::Value),
        (status = 409, description = "Transfer would lose data", body = serde_json::Value),
    ),
)]
pub async fn transfer_issue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(body): Json<TransferIssueRequest>,
) -> impl IntoResponse {
    let (source_repo, user_id) =
        match repo_access::require_write(&state, &headers, &owner, &repo).await {
            Ok(pair) => pair,
            Err(error) => return error.into_response(),
        };
    let new_owner = body.new_owner.trim();
    let repo_name = body.repo_name.trim();
    if new_owner.is_empty() || repo_name.is_empty() {
        return AppError::bad_request("new_owner and repo_name are required").into_response();
    }
    let target_repo = match rg_core::repo::service::find_repo_by_owner_name(
        &state.db, new_owner, repo_name,
    )
    .await
    {
        Ok(Some(target)) => target,
        Ok(None) => return AppError::not_found("target repository not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    if target_repo.id == source_repo.id {
        return AppError::bad_request("source and target repository are the same").into_response();
    }
    match token_allows_destination(&state, &headers, new_owner, &target_repo.name).await {
        Ok(true) => {}
        Ok(false) => {
            return AppError::forbidden("token does not allow the target repository")
                .into_response()
        }
        Err(e) => return AppError::from(e).into_response(),
    }
    match rg_core::repo::service::can_write_repo(&state.db, &target_repo, Some(user_id)).await {
        Ok(true) => {}
        Ok(false) => {
            return AppError::forbidden("write access required on the target repository")
                .into_response()
        }
        Err(error) => return AppError::from(error).into_response(),
    }
    match rg_core::issue::transfer_issue(
        &state.db,
        state.blob_storage.as_ref(),
        &source_repo,
        &target_repo,
        number,
    )
    .await
    {
        Ok(outcome) => {
            let issue = issue_with_author(&state.db, outcome.issue).await;
            (StatusCode::OK, Json(issue)).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/{number}/branches",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Linked branches visible to the caller", body = DevelopIssueBranchesResponse),
        (status = 404, description = "Issue not found", body = serde_json::Value),
    ),
)]
pub async fn list_issue_develop(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match develop::list(&state, &headers, (&owner, &repo, number)).await {
        Ok(branches) => (
            [(axum::http::header::CACHE_CONTROL, "private, no-store")],
            Json(DevelopIssueBranchesResponse { branches }),
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/issues/{number}/develop",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body = DevelopIssueRequest,
    responses(
        (status = 201, description = "Branch created and linked", body = DevelopIssueResponse),
        (status = 400, description = "Invalid branch name", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Write access required on both repositories and the branch", body = serde_json::Value),
        (status = 404, description = "Issue, branch repository or base branch not found", body = serde_json::Value),
        (status = 409, description = "Branch name is occupied or already linked to the issue", body = serde_json::Value),
    ),
)]
pub async fn develop_issue(
    State(state): State<AppState>,
    Path((owner, repo_name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    identity: Option<Extension<DevelopIdentity>>,
    Json(body): Json<DevelopIssueRequest>,
) -> impl IntoResponse {
    use super::{auth, repo_content, repo_refs};
    use rg_core::{issue, repo::service};
    use rg_git::ref_updates::RefUpdateGuard;

    // Finish the Git/database operation if the client goes away before the
    // response. A caller can inspect the link or retry with its existing key.
    let result = tokio::spawn(async move {
        let _lifecycle = service::lock_repository_lifecycle().await;
        let source = (owner.as_str(), repo_name.as_str());
        let repositories = develop::authorize(&state, &headers, source, &body).await?;
        let path = repo_content::existing_repo_path(
            &state,
            &repositories.target_owner,
            &repositories.target.name,
        )?;
        let mut ref_order = RefUpdateGuard::acquire(&path).await;
        let repositories = develop::authorize(&state, &headers, source, &body).await?;
        let issue = develop::current_issue(&state, repositories.source.id, number).await?;
        let current = DevelopIdentity {
            source_repo_id: repositories.source.id,
            issue_id: issue.id,
            branch_repo_id: repositories.target.id,
        };
        if identity.is_some_and(|Extension(expected)| expected != current) {
            return Err(AppError::conflict("repository or issue identity changed"));
        }
        let branch = match body.name.as_deref().map(str::trim) {
            Some("") => return Err(AppError::bad_request("branch name cannot be empty")),
            Some(name) => name.to_owned(),
            None => issue::default_develop_branch_name(issue.number, &issue.title),
        };
        issue::validate_develop_branch_name(&branch)?;
        let base = body
            .base
            .as_deref()
            .map(str::trim)
            .filter(|base| !base.is_empty())
            .unwrap_or(&repositories.target.default_branch);
        for claims in [
            auth::extract_claims(&headers, &state.jwt_secret),
            auth::extract_bearer_claims(&headers, &state.jwt_secret),
        ]
        .into_iter()
        .flatten()
        {
            auth::ensure_token_may_write_branch(&state.db, &claims, &branch).await?;
        }
        let target_id = repositories.target.id;
        repo_refs::check_branch_destination(&state, target_id, repositories.actor, &branch).await?;
        repo_refs::check_draft_reference(&state, target_id, base).await?;

        let _safety = rg_core::repo::ref_safety::lock_repositories(&[target_id]).await;
        let txn = issue::begin_issue_branch_write(&state.db, &issue).await?;
        // Check again inside the transaction, bypassing the permission cache.
        for repo_id in [repositories.source.id, target_id] {
            let current = rg_db::ops::repo_ops::find_by_id(&txn, repo_id)
                .await?
                .ok_or_else(|| AppError::not_found("repository not found"))?;
            service::require_current_write(&txn, &current, repositories.actor).await?;
        }
        issue::link_issue_branch(&txn, issue.id, target_id, &branch).await?;
        let sha = repo_refs::create_issue_branch_ref(&path, &branch, base).await?;
        if let Err(error) = txn.commit().await {
            match issue::issue_branch_link_exists(&state.db, issue.id, target_id, &branch).await {
                Ok(true) => {}
                Ok(false) => {
                    repo_refs::rollback_issue_branch(path, &branch, sha).await;
                    return Err(error.into());
                }
                Err(check) => {
                    tracing::warn!(%check, issue_id = issue.id, target_id, "could not verify the outcome of the issue branch link");
                    return Err(error.into());
                }
            }
        }
        let target = (repositories.target_owner.as_str(), repositories.target.name.as_str());
        repo_refs::announce_creation(
            &mut ref_order,
            &state,
            &headers,
            target,
            target_id,
            repositories.actor,
            path,
            repo_refs::Kind::Branch,
            &branch,
            sha,
        )
        .await;
        Ok::<_, AppError>(DevelopIssueResponse {
            issue_number: issue.number,
            branch_repo: format!("{}/{}", target.0, target.1),
            name: branch,
            base: base.to_owned(),
            sha: sha.to_string(),
        })
    })
    .await;
    match result {
        Ok(Ok(value)) => (
            StatusCode::CREATED,
            [(axum::http::header::CACHE_CONTROL, "private, no-store")],
            Json(value),
        )
            .into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(error) => {
            AppError::internal(format!("issue development task failed: {error}")).into_response()
        }
    }
}

/// Bind keyed cross-repository requests to current repository and issue
/// identity. Permission changes are checked before cached data is served.
pub(crate) async fn develop_idempotency_identity(
    state: &AppState,
    headers: &HeaderMap,
    (owner, repo, number): (&str, &str, i64),
    bytes: &[u8],
) -> Result<Option<DevelopIdentity>, AppError> {
    let Ok(request) = serde_json::from_slice::<DevelopIssueRequest>(bytes) else {
        return Ok(None); // Let the handler return its normal JSON error.
    };
    if request.branch_repo.is_none() {
        return Ok(None);
    }
    let _lifecycle = rg_core::repo::service::lock_repository_lifecycle().await;
    let repos = develop::authorize(state, headers, (owner, repo), &request).await?;
    let issue = develop::current_issue(state, repos.source.id, number).await?;
    Ok(Some(DevelopIdentity {
        source_repo_id: repos.source.id,
        issue_id: issue.id,
        branch_repo_id: repos.target.id,
    }))
}

// ── Helpers ─────────────────────────────────────────────────────────────

async fn author_name(
    db: &sea_orm::DatabaseConnection,
    cache: &mut HashMap<i64, Option<String>>,
    user_id: i64,
) -> Option<String> {
    if let Some(cached) = cache.get(&user_id) {
        return cached.clone();
    }

    let name = rg_db::ops::user_ops::find_by_id(db, user_id)
        .await
        .ok()
        .flatten()
        .map(|user| user.username);
    cache.insert(user_id, name.clone());
    name
}

async fn issue_with_author(
    db: &sea_orm::DatabaseConnection,
    issue: rg_db::entities::issue::Model,
) -> IssueResponse {
    let mut cache = HashMap::new();
    let author = author_name(db, &mut cache, issue.author_id).await;
    let assignees = rg_core::issue::assignee_names_by_issue(db, issue.id)
        .await
        .unwrap_or_default();
    let milestone_title = milestone_title_for(db, issue.milestone_id).await;
    IssueResponse {
        issue,
        author,
        assignees,
        milestone_title,
    }
}

async fn issues_with_authors(
    db: &sea_orm::DatabaseConnection,
    issues: Vec<rg_db::entities::issue::Model>,
) -> Vec<IssueResponse> {
    let mut cache = HashMap::new();
    let mut responses = Vec::with_capacity(issues.len());

    // One batched lookup for all milestone titles on this page (A3, avoids N+1).
    let milestone_ids: Vec<i64> = issues
        .iter()
        .filter_map(|issue| issue.milestone_id)
        .collect();
    let titles = rg_db::ops::milestone_ops::titles_by_ids(db, &milestone_ids)
        .await
        .unwrap_or_default();

    for issue in issues {
        let author = author_name(db, &mut cache, issue.author_id).await;
        let assignees = rg_core::issue::assignee_names_by_issue(db, issue.id)
            .await
            .unwrap_or_default();
        let milestone_title = issue.milestone_id.and_then(|id| titles.get(&id).cloned());
        responses.push(IssueResponse {
            issue,
            author,
            assignees,
            milestone_title,
        });
    }
    responses
}

/// Resolve the title of a single milestone (used by create/update/get paths).
async fn milestone_title_for(
    db: &sea_orm::DatabaseConnection,
    milestone_id: Option<i64>,
) -> Option<String> {
    let id = milestone_id?;
    rg_db::ops::milestone_ops::titles_by_ids(db, &[id])
        .await
        .ok()
        .and_then(|map| map.get(&id).cloned())
}

async fn comment_with_author(
    db: &sea_orm::DatabaseConnection,
    comment: rg_db::entities::issue_comment::Model,
) -> CommentResponse {
    let mut cache = HashMap::new();
    let author = author_name(db, &mut cache, comment.author_id).await;
    let author_ref = rg_core::agent::resolve_actors(db, [comment.author_id])
        .await
        .ok()
        .and_then(|mut map| map.remove(&comment.author_id));
    CommentResponse {
        comment,
        author,
        author_ref,
    }
}

async fn comments_with_authors(
    db: &sea_orm::DatabaseConnection,
    comments: Vec<rg_db::entities::issue_comment::Model>,
) -> Vec<CommentResponse> {
    let mut cache = HashMap::new();
    // T26: one batch for the whole list (a failed lookup renders `null`).
    let actors = rg_core::agent::resolve_actors(db, comments.iter().map(|c| c.author_id))
        .await
        .unwrap_or_default();
    let mut responses = Vec::with_capacity(comments.len());
    for comment in comments {
        let author = author_name(db, &mut cache, comment.author_id).await;
        let author_ref = actors.get(&comment.author_id).cloned();
        responses.push(CommentResponse {
            comment,
            author,
            author_ref,
        });
    }
    responses
}

pub(super) async fn resolve_and_check_read_access(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo_name: &str,
) -> Result<rg_db::entities::repository::Model, AppError> {
    let repo = rg_core::repo::service::find_repo_by_owner_name(&state.db, owner, repo_name)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("repository not found"))?;

    if repo.is_private {
        let claims = extract_claims(headers, &state.jwt_secret)
            .ok_or_else(|| AppError::unauthorized("authentication required"))?;
        let user_id = claims
            .sub
            .parse::<i64>()
            .map_err(|_| AppError::unauthorized("invalid token subject".to_string()))?;

        if !rg_core::repo::service::can_read_repo(&state.db, &repo, Some(user_id))
            .await
            .unwrap_or(false)
        {
            return Err(AppError::forbidden("access denied"));
        }
    }

    Ok(repo)
}

// ── Milestone handlers ──────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ListMilestonesQuery {
    pub state: Option<String>,
}

/// Milestone with issue counts (A2 enrich). The milestone model fields are
/// flattened, so existing consumers of the raw model keep working.
#[derive(Serialize)]
pub struct MilestoneResponse {
    #[serde(flatten)]
    pub milestone: rg_db::entities::milestone::Model,
    /// Open (non-closed) issues under this milestone.
    pub open_issues: i64,
    /// Closed issues under this milestone.
    pub closed_issues: i64,
}

async fn milestone_with_counts(
    db: &sea_orm::DatabaseConnection,
    milestone: rg_db::entities::milestone::Model,
) -> MilestoneResponse {
    let mut result = milestones_with_counts(db, vec![milestone]).await;
    result.pop().expect("one milestone submitted")
}

async fn milestones_with_counts(
    db: &sea_orm::DatabaseConnection,
    milestones: Vec<rg_db::entities::milestone::Model>,
) -> Vec<MilestoneResponse> {
    let ids: Vec<i64> = milestones.iter().map(|m| m.id).collect();
    let mut counts = Default::default();
    if let Some(first) = milestones.first() {
        if rg_core::repo::features::get(db, first.repo_id)
            .await
            .is_ok_and(|features| features.issues_enabled)
        {
            counts = rg_db::ops::milestone_ops::counts_by_milestones(db, &ids)
                .await
                .unwrap_or_default();
        }
    }
    milestones
        .into_iter()
        .map(|milestone| {
            let (open_issues, closed_issues) = counts.get(&milestone.id).copied().unwrap_or((0, 0));
            MilestoneResponse {
                milestone,
                open_issues,
                closed_issues,
            }
        })
        .collect()
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/milestones",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_milestones(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(params): Query<ListMilestonesQuery>,
) -> impl IntoResponse {
    let repo = match resolve_and_check_read_access(&state, &headers, &owner, &name).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    match rg_db::ops::milestone_ops::list_by_repo(&state.db, repo.id, params.state.as_deref()).await
    {
        Ok(milestones) => {
            let data = milestones_with_counts(&state.db, milestones).await;
            (StatusCode::OK, Json(data)).into_response()
        }
        Err(e) => {
            tracing::error!(%e, "handler error");
            AppError::internal(e).into_response()
        }
    }
}

#[derive(Deserialize)]
pub struct CreateMilestoneRequest {
    pub title: String,
    pub description: Option<String>,
    pub due_date: Option<String>,
    pub state: Option<String>,
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/milestones",
    tag = "Issues",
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
pub async fn create_milestone(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<CreateMilestoneRequest>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };
    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,
        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response()
        }
    };

    let repo = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &name).await
    {
        Ok(Some(r)) => r,
        Ok(None) => return AppError::not_found("repository not found".to_string()).into_response(),
        Err(e) => {
            return {
                tracing::error!(%e, "handler error");
                AppError::internal(e).into_response()
            }
        }
    };
    if !rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id))
        .await
        .unwrap_or(false)
    {
        return AppError::forbidden("forbidden".to_string()).into_response();
    }
    let now = chrono::Utc::now();
    let due_date = body
        .due_date
        .as_deref()
        .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));
    let model = rg_db::entities::milestone::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: sea_orm::Set(repo.id),
        title: sea_orm::Set(body.title),
        description: sea_orm::Set(body.description),
        state: sea_orm::Set(body.state.unwrap_or_else(|| "open".to_string())),
        due_date: sea_orm::Set(due_date),
        created_at: sea_orm::Set(now),
        updated_at: sea_orm::Set(now),
    };
    match rg_db::ops::milestone_ops::create(&state.db, model).await {
        Ok(m) => {
            let data = milestone_with_counts(&state.db, m).await;
            (StatusCode::CREATED, Json(data)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/milestones/{id}",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_milestone(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let repo = match resolve_and_check_read_access(&state, &headers, &owner, &name).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    match rg_db::ops::milestone_ops::find_by_id(&state.db, id).await {
        Ok(Some(m)) if m.repo_id == repo.id => {
            let data = milestone_with_counts(&state.db, m).await;
            (StatusCode::OK, Json(data)).into_response()
        }
        Ok(Some(_)) => AppError::not_found("milestone not found".to_string()).into_response(),
        Ok(None) => AppError::not_found("milestone not found".to_string()).into_response(),
        Err(e) => {
            tracing::error!(%e, "handler error");
            AppError::internal(e).into_response()
        }
    }
}

#[derive(Deserialize)]
pub struct UpdateMilestoneRequest {
    pub title: Option<String>,
    #[serde(default, deserialize_with = "de_clearable_str")]
    pub description: Option<Option<String>>,
    pub state: Option<String>,
    #[serde(default, deserialize_with = "de_clearable_str")]
    pub due_date: Option<Option<String>>,
}

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/milestones/{id}",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn update_milestone(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
    Json(body): Json<UpdateMilestoneRequest>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };
    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,
        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response()
        }
    };

    if !rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id))
        .await
        .unwrap_or(false)
    {
        return AppError::forbidden("forbidden".to_string()).into_response();
    }
    let repo = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &name).await
    {
        Ok(Some(r)) => r,
        Ok(None) => return AppError::not_found("repository not found".to_string()).into_response(),
        Err(e) => {
            return {
                tracing::error!(%e, "handler error");
                AppError::internal(e).into_response()
            }
        }
    };
    let existing = match rg_db::ops::milestone_ops::find_by_id(&state.db, id).await {
        Ok(Some(m)) if m.repo_id == repo.id => m,
        Ok(Some(_)) => {
            return AppError::not_found("milestone not found".to_string()).into_response()
        }
        Ok(None) => return AppError::not_found("milestone not found".to_string()).into_response(),
        Err(e) => {
            return {
                tracing::error!(%e, "handler error");
                AppError::internal(e).into_response()
            }
        }
    };
    // Convert to ActiveModel; use Set() for changed fields (Unchanged means "skip in UPDATE")
    let mut active: rg_db::entities::milestone::ActiveModel = existing.into();
    if let Some(t) = body.title {
        active.title = sea_orm::Set(t);
    }
    if let Some(d) = body.description {
        active.description = sea_orm::Set(d);
    }
    if let Some(s) = body.state {
        if s == "open" || s == "closed" {
            active.state = sea_orm::Set(s);
        }
    }
    if let Some(d) = body.due_date {
        let dt = d
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc));
        active.due_date = sea_orm::Set(dt);
    }
    active.updated_at = sea_orm::Set(chrono::Utc::now());
    match rg_db::ops::milestone_ops::update(&state.db, active).await {
        Ok(m) => {
            let data = milestone_with_counts(&state.db, m).await;
            (StatusCode::OK, Json(data)).into_response()
        }
        Err(e) => {
            tracing::error!(%e, "handler error");
            AppError::internal(e).into_response()
        }
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/milestones/{id}",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn delete_milestone(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let claims = match extract_claims(&headers, &state.jwt_secret) {
        Some(c) => c,
        None => {
            return AppError::unauthorized("authentication required".to_string()).into_response()
        }
    };
    let user_id: i64 = match claims.sub.parse::<i64>() {
        Ok(id) => id,
        Err(_) => {
            return AppError::unauthorized("invalid token subject".to_string()).into_response()
        }
    };

    if !rg_core::repo::service::can_write(&state.db, &owner, &name, Some(user_id))
        .await
        .unwrap_or(false)
    {
        return AppError::forbidden("forbidden".to_string()).into_response();
    }
    let repo = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &name).await
    {
        Ok(Some(r)) => r,
        Ok(None) => return AppError::not_found("repository not found".to_string()).into_response(),
        Err(e) => {
            return {
                tracing::error!(%e, "handler error");
                AppError::internal(e).into_response()
            }
        }
    };
    // Ownership guard: never let a write to repo A delete/leak repo B's milestone.
    let milestone = match rg_db::ops::milestone_ops::find_by_id(&state.db, id).await {
        Ok(Some(m)) if m.repo_id == repo.id => m,
        Ok(Some(_)) => {
            return AppError::not_found("milestone not found".to_string()).into_response()
        }
        Ok(None) => return AppError::not_found("milestone not found".to_string()).into_response(),
        Err(e) => {
            return {
                tracing::error!(%e, "handler error");
                AppError::internal(e).into_response()
            }
        }
    };
    // Cascade: detach linked issues/PRs, then delete (A5).
    match rg_db::ops::milestone_ops::delete_cascade(&state.db, milestone.id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            tracing::error!(%e, "handler error");
            AppError::internal(e).into_response()
        }
    }
}

// ── Issue Labels handlers ───────────────────────────────────────────────

/// GET /api/v1/repos/:owner/:name/issues/:number/labels
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/issues/{number}/labels",
    tag = "Issues",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_issue_labels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, repo, number)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    if let Err(e) = resolve_and_check_read_access(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }
    match rg_core::issue::get_issue(&state.db, &owner, &repo, number).await {
        Ok(issue) => match rg_core::label::service::get_issue_labels(&state.db, issue.id).await {
            Ok(labels) => (StatusCode::OK, Json(serde_json::json!(labels))).into_response(),
            Err(e) => AppError::from(e).into_response(),
        },
        Err(e) => AppError::from(e).into_response(),
    }
}

async fn issue_close_detail(
    state: &AppState,
    headers: &HeaderMap,
    issue: rg_db::entities::issue::Model,
) -> Result<Value, AppError> {
    use sea_orm::EntityTrait;
    let metadata = rg_db::entities::issue_close_metadata::Entity::find_by_id(issue.id)
        .one(&state.db)
        .await
        .map_err(AppError::internal)?;
    let mut result = serde_json::to_value(issue_with_author(&state.db, issue.clone()).await)
        .map_err(AppError::internal)?;
    result["supports_issue_close_metadata"] = serde_json::json!(true);
    result["supports_reopen_with_comment"] = serde_json::json!(true);
    result["supports_lock_reason"] = serde_json::json!(true);
    if let Some(metadata) = metadata.filter(|_| issue.state == "closed") {
        result["close_reason"] = serde_json::json!(metadata.reason);
        if let Some(target_id) = metadata.duplicate_issue_id {
            if let Some(target) = rg_db::ops::issue_ops::find_by_id(&state.db, target_id)
                .await
                .map_err(AppError::internal)?
                .filter(|row| row.deleted_at.is_none())
            {
                if let Some(repo) = rg_db::ops::repo_ops::find_by_id(&state.db, target.repo_id)
                    .await
                    .map_err(AppError::internal)?
                {
                    let owner = rg_core::repo::service::repo_namespace(&state.db, &repo)
                        .await
                        .map_err(AppError::from)?;
                    let actor = super::auth::extract_user_id(headers, &state.jwt_secret);
                    if token_allows_destination(state, headers, &owner, &repo.name)
                        .await
                        .map_err(AppError::from)?
                        && rg_core::repo::service::can_read_repo(&state.db, &repo, actor)
                            .await
                            .map_err(AppError::from)?
                        && rg_db::ops::issue_ops::find_by_repo_and_number(
                            &state.db,
                            repo.id,
                            target.number,
                        )
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|row| row.id == target.id)
                    {
                        result["duplicate_of"] = serde_json::json!({"owner":owner,"repo":repo.name,"number":target.number});
                    }
                }
            }
        }
    }
    Ok(result)
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CloseIssueTarget {
    pub owner: String,
    pub repo: String,
    pub number: i64,
}
#[derive(Deserialize, utoipa::ToSchema)]
pub struct CloseIssueRequest {
    pub expected_updated_at: String,
    #[schema(value_type = Object)]
    pub expected_snapshot: Value,
    pub reason: String,
    pub duplicate_of: Option<CloseIssueTarget>,
    pub comment: Option<String>,
}

#[utoipa::path(post, path = "/repos/{owner}/{name}/issues/{number}/close", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = CloseIssueRequest,
    responses((status = 200, description = "Issue closed atomically", body = serde_json::Value), (status = 409, description = "Version or state conflict")))]
pub async fn close_issue_with_metadata(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<CloseIssueRequest>,
) -> impl IntoResponse {
    let (source, actor) =
        match super::repo_access::require_authenticated_read(&state, &headers, &owner, &repo).await
        {
            Ok(value) => value,
            Err(error) => return error.into_response(),
        };
    let current = match rg_core::issue::get_issue(&state.db, &owner, &repo, number).await {
        Ok(value) => value,
        Err(error) => return AppError::from(error).into_response(),
    };
    let writer = match rg_core::repo::service::can_write_repo(&state.db, &source, Some(actor)).await
    {
        Ok(value) => value,
        Err(error) => return AppError::from(error).into_response(),
    };
    if source.archived {
        return AppError::forbidden("repository is archived").into_response();
    }
    if current.author_id != actor && !writer {
        return AppError::forbidden("only the author or a repository writer may close this issue")
            .into_response();
    }
    if current.is_locked && req.comment.is_some() && !writer {
        return AppError::forbidden("issue is locked; only users with write access can comment")
            .into_response();
    }
    if let Err(error) = super::validation::validate_optional_text(
        &req.comment,
        super::validation::MAX_BODY_LEN,
        "comment body",
    ) {
        return error.into_response();
    }
    let target = if let Some(target) = req.duplicate_of {
        if !matches!(
            token_allows_destination(&state, &headers, &target.owner, &target.repo).await,
            Ok(true)
        ) {
            return AppError::not_found("duplicate target not found").into_response();
        }
        let target_repo =
            match super::repo_access::require_read(&state, &headers, &target.owner, &target.repo)
                .await
            {
                Ok(value) => value,
                Err(_) => return AppError::not_found("duplicate target not found").into_response(),
            };
        Some((target_repo.id, target.number))
    } else {
        None
    };
    match rg_core::issue::close::close_issue(
        &state.db,
        source.id,
        number,
        actor,
        writer,
        &req.expected_updated_at,
        &req.expected_snapshot,
        &req.reason,
        target,
        req.comment.as_deref(),
    )
    .await
    {
        Ok((issue, changed)) => {
            if changed {
                crate::api::audit::record_write(
                    &state.db,
                    actor,
                    "issue.close",
                    "issue",
                    Some(issue.id),
                    &format!("{owner}/{repo}#{number}"),
                    &headers,
                    serde_json::json!({"reason":req.reason}),
                )
                .await;
            }
            match issue_close_detail(&state, &headers, issue).await {
                Ok(value) => (StatusCode::OK, Json(value)).into_response(),
                Err(error) => error.into_response(),
            }
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(post, path = "/repos/{owner}/{name}/issues/{number}/reopen", tag = "Issues",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = super::write_recovery::ReopenRequest,
    responses((status = 200, description = "Issue reopened atomically", body = serde_json::Value), (status = 409, description = "Version or state conflict")))]
pub async fn reopen_with_comment(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(req): Json<super::write_recovery::ReopenRequest>,
) -> Result<Json<Value>, AppError> {
    let (repo, actor) =
        repo_access::require_authenticated_read(&state, &headers, &owner, &repo).await?;
    let comment = super::validation::require_valid_text(
        &req.comment,
        super::validation::MAX_BODY_LEN,
        "comment body",
    )?;
    let (issue, changed) = rg_core::issue::reopen::reopen(
        &state.db,
        repo.id,
        number,
        actor,
        req.expected_object_id,
        req.expected_updated_at,
        &req.expected_snapshot,
        &comment,
    )
    .await?;
    let mut value = serde_json::to_value(issue_with_author(&state.db, issue).await)
        .map_err(AppError::internal)?;
    value["reopened"] = serde_json::json!(changed);
    Ok(Json(value))
}
