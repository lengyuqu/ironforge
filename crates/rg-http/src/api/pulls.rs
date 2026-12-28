//! REST API handlers for Pull Requests.

use axum::extract::{Path, Query, RawQuery, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use sea_orm::EntityTrait;
use serde::{Deserialize, Serialize};

use super::issues::de_clearable_i64;
use super::repo_access::{require_authenticated_read, require_read, require_write};
use crate::error::AppError;
use crate::pagination::{PaginatedResponse, PaginationParams};
use crate::AppState;

// ── Request / Response types ────────────────────────────────────────────

#[derive(Deserialize, Serialize)]
pub struct CreatePrRequest {
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    /// Head branch reference. Supports "owner:branch" for fork PRs, or just "branch" for same-repo.
    pub head: String,
    pub base: String,
    #[serde(default)]
    pub draft: bool,
    /// Milestone to attach to the new PR (A4). Must belong to the target repo.
    #[serde(default)]
    pub milestone_id: Option<i64>,
    /// Run the checks and report what would be created, writing nothing (also
    /// the `X-Dry-Run: 1` header).
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Deserialize)]
pub struct CompareBranchesQuery {
    base: String,
    head: String,
}

#[derive(Serialize)]
pub struct CompareBranchesResponse {
    #[serde(flatten)]
    comparison: rg_core::pull_request::BranchComparison,
    existing_open_pull_requests: Vec<i64>,
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/compare",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("base" = String, Query, description = "Target branch in this repository"),
        ("head" = String, Query, description = "Source branch in this repository"),
    ),
    responses(
        (status = 200, description = "Commits, file changes and existing PRs", body = serde_json::Value),
        (status = 400, description = "Invalid branch comparison"),
        (status = 401, description = "Unauthorized"),
        (status = 404, description = "Repository or branch not found"),
    ),
)]
pub async fn compare_branches(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CompareBranchesQuery>,
) -> Result<Json<CompareBranchesResponse>, AppError> {
    let (repo, _) = require_authenticated_read(&state, &headers, &owner, &name).await?;
    let namespace = rg_core::repo::service::repo_namespace(&state.db, &repo).await?;
    let path = state
        .repo_root
        .join(namespace)
        .join(format!("{}.git", repo.name));
    let comparison = crate::api::repo_content::run_blocking(move || {
        rg_core::pull_request::compare_branches(&path, &query.base, &query.head)
    })
    .await?;
    let existing = rg_db::ops::pull_request_ops::find_open_by_branches(
        &state.db,
        repo.id,
        &comparison.diff.head_branch,
        &comparison.diff.base_branch,
        None,
    )
    .await?;
    Ok(Json(CompareBranchesResponse {
        comparison,
        existing_open_pull_requests: existing.into_iter().map(|pr| pr.number).collect(),
    }))
}

/// Response returned when a pull request is updated.
#[derive(Serialize, utoipa::ToSchema)]
pub struct UpdatedPrResponse {
    pub id: i64,
    pub repo_id: i64,
    pub number: i64,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    pub is_draft: bool,
    pub auto_merge_enabled: bool,
    pub auto_merge_strategy: Option<String>,
    pub auto_merge_enabled_by_id: Option<i64>,
    pub auto_merge_enabled_at: Option<chrono::DateTime<chrono::Utc>>,
    pub auto_merge_expected_head_sha: Option<String>,
    pub author_id: i64,
    pub reviewer_id: Option<i64>,
    pub head_branch: String,
    pub base_branch: String,
    pub head_sha: Option<String>,
    pub merge_strategy: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub head_repo_id: Option<i64>,
    pub milestone_id: Option<i64>,
    pub labels: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub closed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub merged_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl From<rg_db::entities::pull_request::Model> for UpdatedPrResponse {
    fn from(pr: rg_db::entities::pull_request::Model) -> Self {
        Self {
            id: pr.id,
            repo_id: pr.repo_id,
            number: pr.number,
            title: pr.title,
            body: pr.body,
            state: pr.state,
            is_draft: pr.is_draft,
            auto_merge_enabled: pr.auto_merge_enabled,
            auto_merge_strategy: pr.auto_merge_strategy,
            auto_merge_enabled_by_id: pr.auto_merge_enabled_by_id,
            auto_merge_enabled_at: pr.auto_merge_enabled_at,
            auto_merge_expected_head_sha: pr.auto_merge_expected_head_sha,
            author_id: pr.author_id,
            reviewer_id: pr.reviewer_id,
            head_branch: pr.head_branch,
            base_branch: pr.base_branch,
            head_sha: pr.head_sha,
            merge_strategy: pr.merge_strategy,
            merge_commit_sha: pr.merge_commit_sha,
            head_repo_id: pr.head_repo_id,
            milestone_id: pr.milestone_id,
            labels: pr.labels,
            created_at: pr.created_at,
            updated_at: pr.updated_at,
            closed_at: pr.closed_at,
            merged_at: pr.merged_at,
        }
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdatePrRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub draft: Option<bool>,
    /// Tri-state: absent = untouched, JSON null = clear, integer = set (A4).
    #[serde(default, deserialize_with = "de_clearable_i64")]
    pub milestone_id: Option<Option<i64>>,
    /// New base branch of an open pull request; absent leaves it unchanged.
    #[serde(default)]
    pub base_branch: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct MergePrRequest {
    /// merge / squash / rebase. Omit to use the repository default.
    pub strategy: Option<String>,
    /// Compatibility with clients that send "merge" as a fallback to older servers.
    #[serde(default)]
    pub use_repository_default: bool,
    /// Custom commit subject for an immediate merge or squash.
    pub subject: Option<String>,
    /// Custom commit body for an immediate merge or squash.
    pub body: Option<String>,
    /// The head commit the caller reviewed. If the head branch has moved since,
    /// nothing is merged and the answer is 409 with `reason: "REF_ADVANCED"`.
    /// The check happens just before the merge starts; a push landing in the
    /// instants between the check and the merge is not caught.
    #[serde(default)]
    pub expected_head_sha: Option<String>,
    /// Run the checks and report what would be merged, merging nothing.
    /// `X-Dry-Run: 1` means the same.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Deserialize)]
pub struct EnableAutoMergeRequest {
    /// merge / squash / rebase. Omit to use the repository default.
    pub strategy: Option<String>,
    /// Compatibility with clients that send "merge" as a fallback to older servers.
    #[serde(default)]
    pub use_repository_default: bool,
    pub subject: Option<String>,
    pub body: Option<String>,
    /// Bind auto-merge / the queue entry to this head commit (full SHA). A
    /// later push that moves the head cancels it instead of merging new work.
    #[serde(default)]
    pub expected_head_sha: Option<String>,
}

#[derive(Serialize)]
pub struct MergeQueueEntryResponse {
    pub id: i64,
    pub position: usize,
    pub pr_id: i64,
    pub pr_number: i64,
    pub title: String,
    pub strategy: String,
    pub status: String,
    pub expected_head_sha: Option<String>,
    pub enqueued_by_id: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// Explicit advanced search query.
    pub query: Option<String>,
    pub state: Option<String>,
    /// Author username (or `@me`).
    #[serde(default)]
    pub author: Option<String>,
    /// Exact base branch name.
    #[serde(default)]
    pub base: Option<String>,
    /// Exact head branch name.
    #[serde(default)]
    pub head: Option<String>,
    /// `true` for drafts only, `false` for non-drafts only.
    #[serde(default)]
    pub draft: Option<String>,
    /// Case-insensitive literal substring of the title or body.
    #[serde(default)]
    pub q: Option<String>,
    /// Alias of `q` kept for clients that spell it `search`.
    #[serde(default)]
    pub search: Option<String>,
    /// Assignee username (or `@me`).
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(flatten)]
    pub pagination: PaginationParams,
}

fn percent_decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
                if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                    out.push(byte);
                    index += 3;
                } else {
                    out.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_filter_bool(value: &str, name: &str) -> Result<bool, AppError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(AppError::bad_request(format!(
            "invalid {name} value; expected true or false"
        ))),
    }
}

async fn filter_user_id(state: &AppState, headers: &axum::http::HeaderMap, raw: &str) -> i64 {
    let name = raw.trim();
    if name == "@me" {
        return super::auth::extract_user_id(headers, &state.jwt_secret).unwrap_or(-1);
    }
    match rg_db::ops::user_ops::find_by_username(&state.db, name).await {
        Ok(Some(user)) => user.id,
        _ => -1,
    }
}

// ── PR handlers ─────────────────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("query" = Option<String>, Query, description = "Repository-scoped advanced search query. Cannot be combined with q or search"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_prs(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
    Query(params): Query<ListQuery>,
    RawQuery(raw_query): RawQuery,
) -> impl IntoResponse {
    if let Err(e) = require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }

    // Repeated `label=` parameters cannot be deserialized by the query
    // extractor into a Vec; collect them from the raw query string so every
    // occurrence is kept.
    let labels: Vec<String> = raw_query
        .as_deref()
        .map(|raw| {
            raw.split('&')
                .filter_map(|pair| {
                    let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                    (percent_decode_component(key) == "label")
                        .then(|| percent_decode_component(value))
                })
                .collect()
        })
        .unwrap_or_default();
    let state_filter = params.state.as_deref();
    let pagination = params.pagination.clamp();
    if params.query.is_some() {
        let scope = super::list_query::Scope {
            state: &state,
            headers: &headers,
            owner: &owner,
            name: &repo,
            grant: None,
        };
        return super::list_query::within_budget(query_pulls(
            &scope,
            &params,
            &labels,
            &pagination,
        ))
        .await
        .into_response();
    }
    let mut filter = rg_db::ops::pull_request_ops::PullListFilter::default();
    let mut applied: Vec<&'static str> = Vec::new();
    if let Some(author) = params.author.as_deref() {
        if author.trim().is_empty() {
            return AppError::bad_request("author must not be empty").into_response();
        }
        filter.author_id = Some(filter_user_id(&state, &headers, author).await);
        applied.push("author");
    }
    if let Some(assignee) = params.assignee.as_deref() {
        if assignee.trim().is_empty() {
            return AppError::bad_request("assignee must not be empty").into_response();
        }
        filter.assignee_id = Some(filter_user_id(&state, &headers, assignee).await);
        applied.push("assignee");
    }
    if let Some(base) = params.base.as_deref() {
        if base.trim().is_empty() {
            return AppError::bad_request("base must not be empty").into_response();
        }
        filter.base = Some(base.trim().to_string());
        applied.push("base");
    }
    if let Some(head) = params.head.as_deref() {
        if head.trim().is_empty() {
            return AppError::bad_request("head must not be empty").into_response();
        }
        filter.head = Some(head.trim().to_string());
        applied.push("head");
    }
    if let Some(draft) = params.draft.as_deref() {
        match parse_filter_bool(draft, "draft") {
            Ok(value) => {
                filter.draft = Some(value);
                applied.push("draft");
            }
            Err(error) => return error.into_response(),
        }
    }
    if !labels.is_empty() {
        for label in &labels {
            if label.trim().is_empty() {
                return AppError::bad_request("label must not be empty").into_response();
            }
        }
        filter.labels = labels
            .iter()
            .map(|label| label.trim().to_string())
            .collect();
        applied.push("label");
    }
    let mut search_applied = false;
    if let Some(q) = params.q.as_deref() {
        if q.is_empty() {
            return AppError::bad_request("q must not be empty").into_response();
        }
        filter.search = Some(q.to_string());
        applied.push("q");
        search_applied = true;
    }
    if let Some(search) = params.search.as_deref() {
        if search.is_empty() {
            return AppError::bad_request("search must not be empty").into_response();
        }
        if search_applied {
            return AppError::bad_request("use either q or search, not both").into_response();
        }
        filter.search = Some(search.to_string());
        applied.push("search");
    }
    match rg_core::pull_request::list_prs_paginated_filtered(
        &state.db,
        &owner,
        &repo,
        state_filter,
        &filter,
        pagination.offset(),
        pagination.limit(),
    )
    .await
    {
        Ok((data, total)) => {
            let items = match list_items(&state, data).await {
                Ok(items) => items,
                Err(error) => return error.into_response(),
            };
            let mut body =
                serde_json::to_value(PaginatedResponse::new(items, &pagination, total as u64))
                    .unwrap_or_else(|_| serde_json::json!({"data": [], "pagination": {}}));
            if !applied.is_empty() {
                // Tells clients these filters ran on the server before
                // pagination; an older server ignores unknown query keys and
                // omits this marker.
                body["applied_filters"] = serde_json::json!(applied);
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

async fn query_pulls(
    scope: &super::list_query::Scope<'_>,
    params: &ListQuery,
    labels: &[String],
    pagination: &PaginationParams,
) -> Result<Json<serde_json::Value>, AppError> {
    use rg_core::search::filters::Kind;
    use rg_db::entities::pull_request;
    use sea_orm::{ColumnTrait, QueryFilter};

    if params.q.is_some() || params.search.is_some() {
        return Err(AppError::bad_request(
            "advanced pull request queries conflict with q and search",
        ));
    }
    let filters = super::list_query::filters(
        params.query.as_deref(),
        Kind::Pulls,
        [
            (
                "state",
                params.state.as_deref().filter(|state| *state != "all"),
            ),
            ("author", params.author.as_deref()),
            ("assignee", params.assignee.as_deref()),
            ("base", params.base.as_deref()),
            ("head", params.head.as_deref()),
            ("draft", params.draft.as_deref()),
        ],
        labels.iter().map(String::as_str),
    )?;
    let page = scope.search(Kind::Pulls, filters, pagination).await?;
    let rows = if page.ids.is_empty() {
        Vec::new()
    } else {
        pull_request::Entity::find()
            .filter(pull_request::Column::RepoId.eq(page.repository_id))
            .filter(pull_request::Column::Id.is_in(page.ids.iter().copied()))
            .all(&scope.state.db)
            .await?
    };
    let rows = super::list_query::in_search_order(rows, |pr| pr.id, &page)?;
    let items = list_items(scope.state, rows).await?;
    scope.respond(page, items, pagination).await
}

async fn list_items(
    state: &AppState,
    data: Vec<rg_db::entities::pull_request::Model>,
) -> Result<Vec<serde_json::Value>, AppError> {
    // One batch lookup for the whole page; `author_id` is unchanged.
    let data = super::actor_ref::annotate(state, data, "author_ref", |pr| pr.author_id).await;
    let mut items = Vec::with_capacity(data.len());
    for row in data {
        let head_repo_id = row.row.head_repo_id;
        let mut value = serde_json::to_value(&row).map_err(AppError::internal)?;
        if let Some(head_repo_id) = head_repo_id {
            if let Ok(Some((head_owner, head_name))) =
                rg_core::repo::service::repo_owner_and_name_by_id(&state.db, head_repo_id).await
            {
                value["head_repo_owner"] = serde_json::json!(head_owner);
                value["head_repo_name"] = serde_json::json!(head_name);
            }
        }
        items.push(value);
    }
    Ok(items)
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}",
    tag = "Pull Requests",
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
pub async fn get_pr(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let base = match require_read(&state, &headers, &owner, &repo).await {
        Ok(base) => base,
        Err(e) => return e.into_response(),
    };

    match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => {
            // Enrich fork PRs with the head repository's namespace/name so
            // clients can build the clone URL (the row only stores an id).
            let mut body = serde_json::json!(pr);
            // Without an explicit capability, a client must not send a
            // pinned request to a server that would ignore its SHA.
            body["supports_expected_head_binding"] = serde_json::json!(true);
            body["supports_merge_message"] = serde_json::json!(true);
            body["supports_update_branch_rebase"] = serde_json::json!(true);
            body["supports_fork_maintainer_edit"] = serde_json::json!(true);
            match super::fork_pr_edit::setting(&state, &pr, &base).await {
                Ok(setting) => {
                    body["maintainer_can_modify"] =
                        serde_json::json!(setting.maintainer_can_modify);
                    body["maintainer_edit_version"] =
                        serde_json::json!(setting.maintainer_edit_version);
                }
                Err(e) => return e.into_response(),
            }
            let locked = match rg_db::entities::pull_discussion_lock::Entity::find_by_id(pr.id)
                .one(&state.db)
                .await
            {
                Ok(value) => value,
                Err(error) => return AppError::from(error).into_response(),
            };
            body["discussion_locked"] = serde_json::json!(locked.is_some());
            body["lock_reason"] = serde_json::json!(locked.and_then(|row| row.lock_reason));
            body["supports_lock_reason"] = serde_json::json!(true);
            body["supports_reopen_with_comment"] = serde_json::json!(true);
            body["supports_discussion_lock"] = serde_json::json!(true);
            body["supports_close_with_comment"] = serde_json::json!(true);
            if let Some(head_repo_id) = pr.head_repo_id {
                match rg_core::repo::service::repo_owner_and_name_by_id(&state.db, head_repo_id)
                    .await
                {
                    Ok(Some((head_owner, head_name))) => {
                        body["head_repo_owner"] = serde_json::json!(head_owner);
                        body["head_repo_name"] = serde_json::json!(head_name);
                    }
                    Ok(None) => {
                        tracing::debug!(head_repo_id, "fork head repository no longer exists");
                    }
                    Err(e) => {
                        tracing::debug!(head_repo_id, error = %e, "could not resolve fork head repo");
                    }
                }
            }
            // T26: who opened it (person or agent, and for an agent its owner).
            // New key: `author` is already a string on the client's type.
            let actors = super::actor_ref::actor_map(&state, [pr.author_id]).await;
            body["author_ref"] = serde_json::json!(actors.get(&pr.author_id));
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls",
    tag = "Pull Requests",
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
pub async fn create_pr(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<CreatePrRequest>,
) -> impl IntoResponse {
    let (repo_model, user_id) =
        match require_authenticated_read(&state, &headers, &owner, &repo).await {
            Ok(access) => access,
            Err(e) => return e.into_response(),
        };
    let repo_id = repo_model.id;

    if req.head.trim().is_empty() || req.base.trim().is_empty() {
        return AppError::bad_request("head and base branches are required").into_response();
    };

    // Input validation
    let title = match super::validation::require_valid_text(
        &req.title,
        super::validation::MAX_TITLE_LEN,
        "PR title",
    ) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = super::validation::validate_optional_text(
        &req.body,
        super::validation::MAX_BODY_LEN,
        "PR body",
    ) {
        return e.into_response();
    }

    let recovery = match super::write_recovery::key(
        &headers,
        repo_id,
        user_id,
        rg_core::write_receipt::Operation::PrCreate,
        &req,
    ) {
        Ok(key) => key,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::resolve_head_ref(&state.db, repo_id, &req.head).await {
        Ok((head_branch, head_repo_id)) => {
            if crate::api::repo_content::dry_run_requested(&headers, req.dry_run) {
                return match rg_core::pull_request::plan_pr(
                    &state.db,
                    &state.repo_root,
                    repo_id,
                    &title,
                    &head_branch,
                    &req.base,
                    head_repo_id,
                    req.milestone_id,
                )
                .await
                {
                    Ok(plan) => (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "dry_run": true,
                            "would": [{
                                "effect": "pull_request_create",
                                "number": plan.number,
                                "head_branch": head_branch,
                                "head_repo_id": head_repo_id,
                                "head_sha": plan.head_sha,
                                "base_branch": req.base,
                                "base_sha": plan.base_sha,
                                "draft": req.draft,
                                "publishes_pull_ref": plan.head_sha.is_some(),
                            }],
                            "head_branch_found": plan.head_sha.is_some(),
                            "base_branch_found": plan.base_sha.is_some(),
                            "existing_open_pull_requests": plan.existing_open,
                            "not_evaluated": ["webhook", "notification", "codeowner_review_requests"],
                        })),
                    )
                        .into_response(),
                    Err(e) => AppError::from(e).into_response(),
                };
            }
            match rg_core::pull_request::create_pr_with_receipt(
                &state.db,
                &state.repo_root,
                repo_id,
                user_id,
                title,
                req.body,
                head_branch,
                req.base,
                head_repo_id,
                req.draft,
                req.milestone_id,
                recovery.as_ref(),
            )
            .await
            {
                Ok((pr, false)) => (StatusCode::CREATED, Json(pr)).into_response(),
                Ok((pr, true)) => {
                    crate::api::audit::record_write(
                        &state.db,
                        user_id,
                        "pull_request.create",
                        "pull_request",
                        Some(pr.id),
                        &format!("{owner}/{repo}#{}", pr.number),
                        &headers,
                        serde_json::json!({
                            "number": pr.number,
                            "head_branch": pr.head_branch,
                            "base_branch": pr.base_branch,
                            "head_sha": pr.head_sha,
                            "draft": pr.is_draft,
                        }),
                    )
                    .await;
                    // Publish refs/pull/<n>/head so checkout works without the head
                    // branch. For a fork pull request the fork's objects are copied
                    // into this repository first. A failure here is logged, not
                    // fatal: the pull request exists and the next push repeats it.
                    if let Some(head_sha) = pr.head_sha.as_deref() {
                        if let Err(error) = rg_core::pull_request::publish_head_ref(
                            &state.db,
                            &state.repo_root,
                            &pr,
                            head_sha,
                        )
                        .await
                        {
                            tracing::warn!(%error, number = pr.number, "could not publish pull-request head ref");
                        }
                    }
                    // CODEOWNERS is advisory: a malformed/missing file or an
                    // unavailable diff must not prevent PR creation.
                    match rg_core::pull_request::compute_diff(
                        &state.db,
                        &state.repo_root,
                        &owner,
                        &repo,
                        pr.number,
                    )
                    .await
                    {
                        Ok(diff) => {
                            let paths = diff
                                .files_changed
                                .into_iter()
                                .map(|file| file.path)
                                .collect::<Vec<_>>();
                            let repo_path = state.repo_root.join(format!("{owner}/{repo}.git"));
                            if let Err(error) = rg_core::review::codeowners::request_codeowners(
                                &state.db,
                                &repo_path,
                                &pr.base_branch,
                                &paths,
                                &repo_model,
                                pr.id,
                                pr.author_id,
                                user_id,
                            )
                            .await
                            {
                                tracing::warn!(pr_id = pr.id, %error, "CODEOWNERS reviewer request failed");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(pr_id = pr.id, %error, "CODEOWNERS diff unavailable");
                        }
                    }
                    (StatusCode::CREATED, Json(pr)).into_response()
                }
                Err(e) => AppError::from(e).into_response(),
            }
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/pulls/{number}",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body(content = UpdatePrRequest),
    responses(
        (status = 200, description = "Updated", body = UpdatedPrResponse),
        (status = 400, description = "Invalid input", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::error::ErrorResponse),
        (status = 404, description = "Not found", body = crate::error::ErrorResponse),
        (status = 409, description = "Conflict", body = crate::error::ErrorResponse),
        (status = 415, description = "Expected application/json content type"),
        (status = 422, description = "Malformed request fields"),
    ),
)]
pub async fn update_pr(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<UpdatePrRequest>,
) -> impl IntoResponse {
    let (repo_model, actor_id) =
        match require_authenticated_read(&state, &headers, &owner, &repo).await {
            Ok(access) => access,
            Err(e) => return e.into_response(),
        };
    let existing = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(e) => return AppError::from(e).into_response(),
    };
    let can_write = rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(actor_id))
        .await
        .unwrap_or(false);
    if existing.author_id != actor_id && !can_write {
        return AppError::forbidden("only the PR author or a repository writer may update this PR")
            .into_response();
    }
    if req.state.as_deref() == Some("merged") {
        return AppError::bad_request("use the merge endpoint to merge a pull request")
            .into_response();
    }

    match rg_core::pull_request::update_pr(
        &state.db,
        Some(&state.repo_root),
        &owner,
        &repo,
        number,
        req.title,
        req.body,
        req.state,
        req.draft,
        req.milestone_id,
        req.base_branch,
        actor_id,
    )
    .await
    {
        Ok(pr) => (StatusCode::OK, Json(UpdatedPrResponse::from(pr))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/diff",
    tag = "Pull Requests",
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
pub async fn get_diff(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }

    match rg_core::pull_request::compute_diff(&state.db, &state.repo_root, &owner, &repo, number)
        .await
    {
        Ok(diff) => (StatusCode::OK, Json(diff)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/merge",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body = MergePrRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn merge_pr(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<MergePrRequest>,
) -> impl IntoResponse {
    let (repo_model, actor_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(access) => access,
        Err(e) => return e.into_response(),
    };

    let (strategy, policy) = match select_merge_method(
        &state,
        repo_model.id,
        req.strategy.as_deref(),
        req.use_repository_default,
    )
    .await
    {
        Ok(selection) => selection,
        Err(error) => return error.into_response(),
    };

    let message = rg_core::pull_request::MergeMessage {
        subject: req.subject,
        body: req.body,
    };
    if let Err(error) = message.validate(strategy) {
        return AppError::from(error).into_response();
    }

    // Check branch protection before merging
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(e) => return AppError::from(e).into_response(),
    };
    if let Some(refusal) = rg_core::branch_protection::merge_gates::draft_gate(&pr).state_refusal()
    {
        return AppError::from(refusal).into_response();
    }
    // Read the branch tip once: it is both what `expected_head_sha` is checked
    // against and what the `HEAD_SHA_STALE` gate compares the stored head with.
    let head_now =
        match rg_core::pull_request::live_head_sha(&state.db, &state.repo_root, &owner, &repo, &pr)
            .await
        {
            Ok(sha) => sha,
            Err(e) => return AppError::from(e).into_response(),
        };
    if let Err(e) = rg_core::branch_protection::service::check_merge_allowed(
        &state.db,
        repo_model.id,
        &pr.base_branch,
        pr.id,
        head_now.as_deref(),
    )
    .await
    {
        return AppError::from(e).into_response();
    }

    let dry_run = req.dry_run.unwrap_or(false)
        || headers
            .get("x-dry-run")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| matches!(v.trim(), "1" | "true"));
    if let Some(expected) = req.expected_head_sha.as_deref() {
        if head_now.as_deref() != Some(expected) {
            return AppError::conflict_because(
                "REF_ADVANCED",
                true,
                "the pull request's head branch moved; it is no longer at the expected commit",
                serde_json::json!({ "current_sha": head_now, "expected_sha": expected }),
                "re-read the pull request, review the new commits, and retry with expected_head_sha set to current_sha",
            )
            .into_response();
        }
    }
    if let Some(refusal) = rg_core::branch_protection::merge_gates::state_gate(&pr).state_refusal()
    {
        return AppError::from(refusal).into_response();
    }
    if dry_run {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "dry_run": true,
                "would": [{
                    "effect": "merge",
                    "strategy": strategy.as_str(),
                    "delete_branch_on_merge": policy.delete_branch_on_merge,
                    "base": pr.base_branch,
                    "head": pr.head_branch,
                    "head_sha": head_now,
                }],
                // Draft, state and branch protection were checked above; whether
                // the branches merge cleanly is only found out by merging.
                "not_evaluated": ["conflicts", "webhook", "ci_trigger", "notification"],
            })),
        )
            .into_response();
    }

    // The check above is only a quick answer: a push can land after it. The merge
    // itself is pinned to the same commit, so it merges exactly what was reviewed
    // or does not happen.
    match rg_core::pull_request::merge_pr_with_message_as(
        &state.db,
        &state.repo_root,
        &owner,
        &repo,
        number,
        strategy,
        req.expected_head_sha.as_deref().or(head_now.as_deref()),
        &message,
        Some(actor_id),
    )
    .await
    {
        Ok(result) => {
            crate::api::audit::record_write(
                &state.db,
                actor_id,
                "pull_request.merge",
                "pull_request",
                None,
                &format!("{owner}/{repo}#{number}"),
                &headers,
                serde_json::json!({
                    "number": number,
                    "strategy": result.strategy,
                    "merge_commit_sha": result.merge_commit_sha,
                }),
            )
            .await;
            (StatusCode::OK, Json(result)).into_response()
        }
        Err(rg_core::pull_request::MergeError::HeadMoved { current, expected }) => {
            AppError::conflict_because(
                "REF_ADVANCED",
                true,
                "the pull request's head branch moved; it is no longer at the expected commit",
                serde_json::json!({ "current_sha": current, "expected_sha": expected }),
                "re-read the pull request, review the new commits, and retry with expected_head_sha set to current_sha",
            )
            .into_response()
        }
        Err(rg_core::pull_request::MergeError::Core(e)) => AppError::from(e).into_response(),
    }
}

async fn select_merge_method(
    state: &AppState,
    repo_id: i64,
    strategy: Option<&str>,
    use_repository_default: bool,
) -> Result<
    (
        rg_core::pull_request::MergeStrategy,
        rg_core::repo::merge_policy::MergePolicy,
    ),
    AppError,
> {
    use rg_core::repo::merge_policy;
    let policy = merge_policy::get(&state.db, repo_id).await?;
    let strategy = merge_policy::select(policy, strategy, use_repository_default)?;
    policy.require(strategy)?;
    Ok((strategy, policy))
}

#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/pulls/{number}/auto-merge",
    tag = "Pull Requests",
    request_body(content = serde_json::Value),
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
    ),
    responses((status = 200, body = serde_json::Value), (status = 403, body = serde_json::Value))
)]
pub async fn enable_auto_merge(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<EnableAutoMergeRequest>,
) -> impl IntoResponse {
    let (repo_model, actor_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    if req.subject.is_some() || req.body.is_some() {
        return AppError::bad_request(
            "custom commit messages are supported only by immediate merge or squash",
        )
        .into_response();
    }
    let strategy = match select_merge_method(
        &state,
        repo_model.id,
        req.strategy.as_deref(),
        req.use_repository_default,
    )
    .await
    {
        Ok((strategy, _)) => strategy,
        Err(error) => return error.into_response(),
    };
    let expected = match req.expected_head_sha.as_deref() {
        Some(raw) => match rg_core::pull_request::normalize_expected_head(raw) {
            Ok(sha) => Some(sha),
            Err(error) => return AppError::from(error).into_response(),
        },
        None => None,
    };
    if let Some(expected) = expected.as_deref() {
        let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
            Ok(pr) => pr,
            Err(error) => return AppError::from(error).into_response(),
        };
        let live = match rg_core::pull_request::live_head_sha(
            &state.db,
            &state.repo_root,
            &owner,
            &repo,
            &pr,
        )
        .await
        {
            Ok(live) => live,
            Err(error) => return AppError::from(error).into_response(),
        };
        if live.as_deref() != Some(expected) {
            return AppError::conflict_because(
                "REF_ADVANCED",
                true,
                "the pull request's head branch moved; it is no longer at the expected commit",
                serde_json::json!({ "current_sha": live, "expected_sha": expected }),
                "re-read the pull request, review the new commits, and retry with expected_head_sha set to current_sha",
            )
            .into_response();
        }
    }
    if let Err(error) = rg_core::pull_request::enable_auto_merge_with_expected_head(
        &state.db,
        Some(&state.repo_root),
        &owner,
        &repo,
        number,
        strategy,
        actor_id,
        expected.as_deref(),
    )
    .await
    {
        return AppError::from(error).into_response();
    }
    match rg_core::pull_request::try_auto_merge(&state.db, &state.repo_root, &owner, &repo, number)
        .await
    {
        Ok(outcome) => {
            let mut value = serde_json::json!(outcome);
            value["strategy"] = serde_json::json!(strategy);
            (StatusCode::OK, Json(value)).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pulls/{number}/auto-merge",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
    ),
    responses((status = 200, body = serde_json::Value), (status = 403, body = serde_json::Value))
)]
pub async fn disable_auto_merge(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let (_, actor_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::disable_auto_merge(&state.db, &owner, &repo, number, actor_id)
        .await
    {
        Ok(pr) => (StatusCode::OK, Json(pr)).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/merge-queue",
    tag = "Pull Requests",
    params(("owner" = String, Path), ("name" = String, Path)),
    responses((status = 200, body = serde_json::Value))
)]
pub async fn list_merge_queue(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let repository = match require_read(&state, &headers, &owner, &repo).await {
        Ok(repository) => repository,
        Err(error) => return error.into_response(),
    };
    let entries = match rg_db::ops::merge_queue_ops::list_by_repo(&state.db, repository.id).await {
        Ok(entries) => entries,
        Err(error) => return AppError::from(error).into_response(),
    };
    let mut response = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        let pr = match rg_db::entities::pull_request::Entity::find_by_id(entry.pr_id)
            .one(&state.db)
            .await
        {
            Ok(Some(pr)) if pr.repo_id == repository.id => pr,
            Ok(_) => continue,
            Err(error) => return AppError::from(error).into_response(),
        };
        response.push(MergeQueueEntryResponse {
            id: entry.id,
            position: index + 1,
            pr_id: entry.pr_id,
            pr_number: pr.number,
            title: pr.title,
            strategy: entry.strategy,
            status: entry.status,
            expected_head_sha: entry.expected_head_sha,
            enqueued_by_id: entry.enqueued_by_id,
            created_at: entry.created_at,
        });
    }
    (StatusCode::OK, Json(response)).into_response()
}

#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/pulls/{number}/merge-queue",
    tag = "Pull Requests",
    request_body(content = serde_json::Value),
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, body = serde_json::Value), (status = 403, body = serde_json::Value))
)]
pub async fn enqueue_merge_queue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<EnableAutoMergeRequest>,
) -> impl IntoResponse {
    let (repository, actor_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(error) => return AppError::from(error).into_response(),
    };
    if req.subject.is_some() || req.body.is_some() {
        return AppError::bad_request(
            "custom commit messages are supported only by immediate merge or squash",
        )
        .into_response();
    }
    let strategy = match select_merge_method(
        &state,
        repository.id,
        req.strategy.as_deref(),
        req.use_repository_default,
    )
    .await
    {
        Ok((strategy, _)) => strategy,
        Err(error) => return error.into_response(),
    };
    let expected = match req.expected_head_sha.as_deref() {
        Some(raw) => match rg_core::pull_request::normalize_expected_head(raw) {
            Ok(sha) => Some(sha),
            Err(error) => return AppError::from(error).into_response(),
        },
        None => None,
    };
    if let Some(expected) = expected.as_deref() {
        let live = match rg_core::pull_request::live_head_sha(
            &state.db,
            &state.repo_root,
            &owner,
            &repo,
            &pr,
        )
        .await
        {
            Ok(live) => live,
            Err(error) => return AppError::from(error).into_response(),
        };
        if live.as_deref() != Some(expected) {
            return AppError::conflict_because(
                "REF_ADVANCED",
                true,
                "the pull request's head branch moved; it is no longer at the expected commit",
                serde_json::json!({ "current_sha": live, "expected_sha": expected }),
                "re-read the pull request, review the new commits, and retry with expected_head_sha set to current_sha",
            )
            .into_response();
        }
    }
    let entry = match rg_core::pull_request::merge_queue::enqueue_with_expected_head(
        &state.db,
        &state.repo_root,
        &repository,
        &pr,
        actor_id,
        strategy,
        expected.as_deref(),
    )
    .await
    {
        Ok(entry) => entry,
        Err(error) => return AppError::from(error).into_response(),
    };
    let ci = rg_core::pull_request::merge_queue::MergeQueueCi {
        trigger: &*state.ci_engine,
        docker_enabled: state.docker_enabled,
        external_runners: state.external_runners,
        allow_host_execution: state.allow_host_execution,
        jwt_secret: Some(&state.jwt_secret),
        external_url: state.external_url.as_deref(),
    };
    let process = match rg_core::pull_request::merge_queue::process_repository_with_ci(
        &state.db,
        &state.repo_root,
        &repository,
        &ci,
    )
    .await
    {
        Ok(process) => process,
        Err(error) => return AppError::from(error).into_response(),
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({"entry": entry, "process": process})),
    )
        .into_response()
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pulls/{number}/merge-queue",
    tag = "Pull Requests",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 204), (status = 404, body = serde_json::Value))
)]
pub async fn cancel_merge_queue(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let (repository, actor_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(access) => access,
        Err(error) => return error.into_response(),
    };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(error) => return AppError::from(error).into_response(),
    };
    match rg_core::pull_request::merge_queue::cancel(
        &state.db,
        &state.repo_root,
        &repository,
        &pr,
        actor_id,
    )
    .await
    {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => AppError::not_found("pull request is not queued").into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(put, path = "/repos/{owner}/{name}/pulls/{number}/lock", tag = "Pull Requests",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = Option<super::write_recovery::LockRequest>,
    responses((status = 200, description = "Discussion locked", body = serde_json::Value), (status = 403, description = "Write permission required")))]
pub async fn lock_discussion(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    request: Option<Json<super::write_recovery::LockRequest>>,
) -> impl IntoResponse {
    set_discussion_lock(
        state,
        owner,
        repo,
        number,
        headers,
        true,
        request.and_then(|Json(req)| req.reason),
    )
    .await
}

#[utoipa::path(delete, path = "/repos/{owner}/{name}/pulls/{number}/lock", tag = "Pull Requests",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    responses((status = 200, description = "Discussion unlocked", body = serde_json::Value), (status = 403, description = "Write permission required")))]
pub async fn unlock_discussion(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    set_discussion_lock(state, owner, repo, number, headers, false, None).await
}

async fn set_discussion_lock(
    state: AppState,
    owner: String,
    repo: String,
    number: i64,
    headers: axum::http::HeaderMap,
    locked: bool,
    reason: Option<rg_core::discussion::LockReason>,
) -> axum::response::Response {
    let (repository, actor_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(value) => value,
        Err(error) => return AppError::from(error).into_response(),
    };
    match rg_core::pull_request::discussion::set_discussion_lock_reason(
        &state.db,
        repository.id,
        pr.id,
        actor_id,
        locked,
        reason,
    )
    .await
    {
        Ok((changed, reason)) => {
            if changed {
                crate::api::audit::record_write(
                    &state.db,
                    actor_id,
                    if locked {
                        "pull_request.lock"
                    } else {
                        "pull_request.unlock"
                    },
                    "pull_request",
                    Some(pr.id),
                    &format!("{owner}/{repo}#{number}"),
                    &headers,
                    serde_json::json!({"locked": locked, "lock_reason": reason}),
                )
                .await;
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({"discussion_locked": locked, "changed": changed, "lock_reason": reason})),
            )
                .into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ClosePrWithCommentRequest {
    pub expected_updated_at: String,
    #[schema(value_type = Object)]
    pub expected_snapshot: serde_json::Value,
    pub comment: String,
}

#[utoipa::path(post, path = "/repos/{owner}/{name}/pulls/{number}/close", tag = "Pull Requests",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = ClosePrWithCommentRequest,
    responses((status = 200, description = "Pull request closed with comment", body = UpdatedPrResponse), (status = 409, description = "Version or state conflict")))]
pub async fn close_with_comment(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<ClosePrWithCommentRequest>,
) -> impl IntoResponse {
    let (repository, actor) =
        match require_authenticated_read(&state, &headers, &owner, &repo).await {
            Ok(value) => value,
            Err(error) => return error.into_response(),
        };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(value) => value,
        Err(error) => return AppError::from(error).into_response(),
    };
    let writer =
        match rg_core::repo::service::can_write_repo(&state.db, &repository, Some(actor)).await {
            Ok(value) => value,
            Err(error) => return AppError::from(error).into_response(),
        };
    if repository.archived {
        return AppError::forbidden("repository is archived").into_response();
    }
    if pr.author_id != actor && !writer {
        return AppError::forbidden("only the PR author or a repository writer may close this PR")
            .into_response();
    }
    if let Err(error) = super::validation::require_valid_text(
        &req.comment,
        super::validation::MAX_BODY_LEN,
        "comment body",
    ) {
        return error.into_response();
    }
    match rg_core::pull_request::close_comment::close_with_comment(
        &state.db,
        pr.id,
        actor,
        &req.expected_updated_at,
        &req.expected_snapshot,
        &req.comment,
    )
    .await
    {
        Ok((value, changed)) => {
            if changed {
                crate::api::audit::record_write(
                    &state.db,
                    actor,
                    "pull_request.close",
                    "pull_request",
                    Some(value.id),
                    &format!("{owner}/{repo}#{number}"),
                    &headers,
                    serde_json::json!({}),
                )
                .await;
            }
            (StatusCode::OK, Json(UpdatedPrResponse::from(value))).into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(post, path = "/repos/{owner}/{name}/pulls/{number}/reopen", tag = "Pull Requests",
    params(("owner" = String, Path), ("name" = String, Path), ("number" = i64, Path)),
    request_body = super::write_recovery::ReopenRequest,
    responses((status = 200, description = "Pull request reopened atomically", body = serde_json::Value), (status = 409, description = "Version or state conflict")))]
pub async fn reopen_with_comment(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<super::write_recovery::ReopenRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (repo, actor) = require_authenticated_read(&state, &headers, &owner, &repo).await?;
    let comment = super::validation::require_valid_text(
        &req.comment,
        super::validation::MAX_BODY_LEN,
        "comment body",
    )?;
    let (pr, changed) = rg_core::pull_request::reopen::reopen(
        &state.db,
        &state.repo_root,
        repo.id,
        number,
        actor,
        req.expected_object_id,
        req.expected_updated_at,
        &req.expected_snapshot,
        &comment,
    )
    .await?;
    let mut result =
        serde_json::to_value(UpdatedPrResponse::from(pr)).map_err(AppError::internal)?;
    result["reopened"] = serde_json::json!(changed);
    Ok(Json(result))
}
