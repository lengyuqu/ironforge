//! Global search API handler.
//!
//! One endpoint covers repositories, issues, pull requests, wiki pages and
//! code. `q` carries free text plus qualifiers (`repo:`, `state:`, `label:`, …);
//! the explicit query parameters spell the same filters, and an explicit
//! parameter wins over the qualifier so a wrapper script can always pin one.

use axum::{
    extract::{RawQuery, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;

use crate::error::AppError;
use crate::pagination::PaginationParams;
use crate::AppState;

use rg_core::search::filters::{Kind, SearchFilters, SortKey};

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
    #[serde(default = "default_search_type")]
    pub r#type: String,
    pub include_prs: bool,
    // L-4: Use standard PaginationParams defaults instead of duplicate functions.
    #[serde(default = "crate::pagination::default_page")]
    pub page: u64,
    #[serde(default = "crate::pagination::default_per_page")]
    pub per_page: u64,
    /// Repository filter, `owner/name` (same as `repo:` in `q`).
    #[serde(default)]
    pub repo: Option<String>,
    /// Author filter, a username or `@me` (same as `author:`).
    #[serde(default)]
    pub author: Option<String>,
    /// Issue or PR assignee filter, a username or `@me` (same as `assignee:`).
    #[serde(default)]
    pub assignee: Option<String>,
    /// Issues or PRs without any assignee.
    #[serde(default)]
    pub no_assignee: Option<bool>,
    /// Issues/PRs: milestone title, `none` or `*`.
    #[serde(default)]
    pub milestone: Option<String>,
    /// Issues/PRs: user mentioned as `@username`, or `@me`.
    #[serde(default)]
    pub mentions: Option<String>,
    /// Issues/PRs: participant username, or `@me`.
    #[serde(default)]
    pub participant: Option<String>,
    /// Repository namespace scope (user or organization); repeat for several.
    #[serde(default)]
    pub owner: Vec<String>,
    /// Issues/PRs: match items without any label.
    #[serde(default)]
    pub no_label: Option<bool>,
    /// Pull requests only: a user or `@me` with a pending review request.
    #[serde(default)]
    pub review_requested: Option<String>,
    #[serde(default)]
    pub reviewed_by: Option<String>,
    #[serde(default)]
    pub review_status: Option<String>,
    /// Pull requests only: combined CI check state (pending/success/failure).
    #[serde(default)]
    pub checks: Option<String>,
    /// Issue/PR state filter: open, closed or merged (same as `state:`).
    #[serde(default)]
    pub state: Option<String>,
    pub issue_type: Option<String>,
    /// Label filter; repeat the parameter for several labels.
    #[serde(default)]
    pub label: Vec<String>,
    /// Sort key (created, updated, stars, forks, name, path).
    #[serde(default)]
    pub sort: Option<String>,
    /// Sort direction: asc or desc.
    #[serde(default)]
    pub order: Option<String>,
    /// Created-date filter: `YYYY-MM-DD`, `>=DATE`, `<DATE` or `A..B`.
    #[serde(default)]
    pub created: Option<String>,
    /// Updated-date filter, same syntax as `created`.
    #[serde(default)]
    pub updated: Option<String>,
    /// Pull requests only: merged-date filter, same syntax as `created`.
    #[serde(default)]
    pub merged: Option<String>,
    /// Pull requests only: draft state (true/false).
    #[serde(default)]
    pub draft: Option<String>,
    /// Pull requests only: base branch.
    #[serde(default)]
    pub base: Option<String>,
    /// Pull requests only: head branch.
    #[serde(default)]
    pub head: Option<String>,
    /// Repository, issue and PR searches: visibility (public/private).
    #[serde(default)]
    pub visibility: Option<String>,
    /// Repositories only: archived state (true/false).
    #[serde(default)]
    pub archived: Option<String>,
    /// Code search only: repository-relative path prefix.
    #[serde(default)]
    pub path: Option<String>,
    /// Code language, or an indexed language of the repository containing a result.
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub stars: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    /// Code search only: file name filter.
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(skip)]
    refinements: Vec<(String, String)>,
}

/// Split a raw query string into decoded `(name, value)` pairs, preserving
/// repeated names in order. A bare `name` without `=` has an empty value.
fn parse_query_pairs(raw: &str) -> Result<Vec<(String, String)>, String> {
    fn decode(text: &str) -> Result<String, String> {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'+' => {
                    out.push(b' ');
                    index += 1;
                }
                b'%' => {
                    if index + 2 >= bytes.len() {
                        return Err("invalid percent escape in query string".to_string());
                    }
                    let high = (bytes[index + 1] as char)
                        .to_digit(16)
                        .ok_or_else(|| "invalid percent escape in query string".to_string())?;
                    let low = (bytes[index + 2] as char)
                        .to_digit(16)
                        .ok_or_else(|| "invalid percent escape in query string".to_string())?;
                    out.push((high * 16 + low) as u8);
                    index += 3;
                }
                byte => {
                    out.push(byte);
                    index += 1;
                }
            }
        }
        String::from_utf8(out).map_err(|_| "query string is not valid UTF-8".to_string())
    }
    let mut pairs = Vec::new();
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        pairs.push((decode(key)?, decode(value)?));
    }
    Ok(pairs)
}

impl SearchQuery {
    /// Parse the raw query string manually so repeated parameters (`owner`,
    /// `label`) accumulate. Axum's `Query` uses `serde_urlencoded` without
    /// multi-value support, which rejected `?owner=a&owner=b` and even a single
    /// `owner=` value for a `Vec` field.
    fn from_raw(raw: &str) -> Result<Self, String> {
        let mut params = SearchQuery {
            q: String::new(),
            r#type: default_search_type(),
            include_prs: false,
            page: crate::pagination::default_page(),
            per_page: crate::pagination::default_per_page(),
            repo: None,
            author: None,
            assignee: None,
            no_assignee: None,
            milestone: None,
            mentions: None,
            participant: None,
            owner: Vec::new(),
            no_label: None,
            review_requested: None,
            reviewed_by: None,
            review_status: None,
            checks: None,
            state: None,
            issue_type: None,
            label: Vec::new(),
            sort: None,
            order: None,
            created: None,
            updated: None,
            merged: None,
            draft: None,
            base: None,
            head: None,
            visibility: None,
            archived: None,
            path: None,
            language: None,
            stars: None,
            topic: None,
            filename: None,
            refinements: Vec::new(),
        };
        if raw.trim().is_empty() {
            return Ok(params);
        }
        let pairs = parse_query_pairs(raw)?;
        for (key, value) in pairs {
            match key.as_str() {
                "q" => params.q = value,
                "type" => params.r#type = value,
                "include_prs" => {
                    params.include_prs = value
                        .parse()
                        .map_err(|_| "include_prs must be true or false")?;
                }
                "page" => {
                    params.page = value
                        .parse()
                        .map_err(|_| format!("invalid page '{value}'"))?;
                }
                "per_page" => {
                    params.per_page = value
                        .parse()
                        .map_err(|_| format!("invalid per_page '{value}'"))?;
                }
                "repo" => params.repo = Some(value),
                "author" => params.author = Some(value),
                "assignee" => params.assignee = Some(value),
                "no_assignee" => {
                    params.no_assignee = Some(
                        value
                            .parse()
                            .map_err(|_| format!("invalid no_assignee '{value}'"))?,
                    );
                }
                "milestone" => params.milestone = Some(value),
                "mentions" => params.mentions = Some(value),
                "participant" => params.participant = Some(value),
                "owner" => params.owner.push(value),
                "no_label" => {
                    params.no_label = Some(
                        value
                            .parse()
                            .map_err(|_| format!("invalid no_label '{value}'"))?,
                    );
                }
                "review_requested" => params.review_requested = Some(value),
                "reviewed_by" => params.reviewed_by = Some(value),
                "review_status" => params.review_status = Some(value),
                "checks" => params.checks = Some(value),
                "state" => params.state = Some(value),
                "issue_type" => params.issue_type = Some(value),
                "label" => params.label.push(value),
                "sort" => params.sort = Some(value),
                "order" => params.order = Some(value),
                "created" => params.created = Some(value),
                "updated" => params.updated = Some(value),
                "merged" => params.merged = Some(value),
                "draft" => params.draft = Some(value),
                "base" => params.base = Some(value),
                "head" => params.head = Some(value),
                "visibility" => params.visibility = Some(value),
                "archived" => params.archived = Some(value),
                "path" => params.path = Some(value),
                "language" => params.language = Some(value),
                "stars" => params.stars = Some(value),
                "topic" => params.topic = Some(value),
                "filename" => params.filename = Some(value),
                "project" | "no_project" | "locked" | "commenter" | "comments" | "closed"
                | "match" | "license" | "forks" | "topics" | "size" | "team_mentions"
                | "interactions" | "reactions" => {
                    params.refinements.push((key, value));
                }

                // Unknown keys are ignored, like a serde struct without
                // `deny_unknown_fields`.
                _ => {}
            }
        }
        Ok(params)
    }
}

fn default_search_type() -> String {
    "all".to_string()
}

/// Which types a `type` parameter names, in the order they are searched.
///
/// `all` keeps the original scope — repositories, issues and wiki pages. Pull
/// requests and code are opt-in: a pull request shares its numbers with an
/// issue, and code search is repository-scoped, so neither belongs in a
/// default that existing callers already rely on.
fn kinds_for(raw: &str) -> Option<Vec<Kind>> {
    let kinds = match raw {
        "all" => vec![Kind::Repos, Kind::Issues, Kind::Wiki],
        "repo" | "repos" => vec![Kind::Repos],
        "issue" | "issues" => vec![Kind::Issues],
        "pr" | "prs" | "pull" | "pulls" => vec![Kind::Pulls],
        "wiki" => vec![Kind::Wiki],
        "code" => vec![Kind::Code],
        _ => return None,
    };
    Some(kinds)
}

/// GET /api/v1/search?q=keyword&type=all|repos|issues|prs|wiki|code&page=1&per_page=20
///
/// `q` accepts GitHub-style qualifiers: `repo:owner/name`, `author:name`
/// (`@me` for the caller), `state:open|closed|merged`, `label:name`,
/// `created:`/`updated:`/`merged:` date ranges, `sort:`/`order:`, and for code
/// `language:`, `filename:` and `path:`.
#[utoipa::path(
    get,
    path = "/search",
    tag = "Search",
    params(
        ("q" = Option<String>, Query, description = "Free text plus qualifiers such as repo:owner/name, state:open, label:bug; optional when another filter is present"),
        ("type" = Option<String>, Query, description = "all, repos, issues, prs, wiki or code (default all: repos, issues, wiki)"),
        ("page" = Option<u64>, Query, description = "Page number, 1-based (default 1)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (default 20, max 100)"),
        ("repo" = Option<String>, Query, description = "Repository filter, owner/name"),
        ("author" = Option<String>, Query, description = "Author filter: a username, or @me for the caller"),
        ("stars" = Option<String>, Query, description = "Repository star count or inclusive range"),
        ("project" = Option<i64>, Query, description = "Stable project ID for issues and pull requests"),
        ("no_project" = Option<bool>, Query, description = "Issues and pull requests without a visible project link"),
        ("locked" = Option<bool>, Query, description = "Issue or pull request discussion lock state"),
        ("commenter" = Option<String>, Query, description = "Author of an actual issue or pull request comment, or @me"),
        ("comments" = Option<String>, Query, description = "Issue or pull request comment count or range"),
        ("include_prs" = Option<bool>, Query, description = "Include pull requests in issue search, ordered together across all eligible repositories"),
        ("team_mentions" = Option<String>, Query, description = "Exact visible text mention of @org/team"),
        ("reactions" = Option<String>, Query, description = "Count or range of issue reactions on the issue or surviving comments"),
        ("interactions" = Option<String>, Query, description = "Count or range of issue comments plus reactions; pull request reaction data is unavailable"),
        ("closed" = Option<String>, Query, description = "UTC close date of a currently closed and unmerged object"),
        ("match" = Option<String>, Query, description = "Comma-separated title, body and comments match fields"),
        ("license" = Option<String>, Query, description = "Repository license identifier"),
        ("forks" = Option<String>, Query, description = "Repository fork count or range"),
        ("topics" = Option<String>, Query, description = "Repository topic count or range"),
        ("size" = Option<String>, Query, description = "Observed default-branch file size in bytes or range"),
        ("topic" = Option<String>, Query, description = "Repository topic"),
        ("visibility" = Option<String>, Query, description = "Repository visibility for repositories, issues and PRs: public or private"),
        ("language" = Option<String>, Query, description = "Repository language in the code index"),
        ("assignee" = Option<String>, Query, description = "Issue or pull request assignee username or @me"),
        ("state" = Option<String>, Query, description = "Issue/PR state: open, closed or merged"),
        ("issue_type" = Option<String>, Query, description = "Issue search only: bug, feature, task, or none"),
        ("label" = Option<Vec<String>>, Query, description = "Label filter; repeat for several"),
        ("review_requested" = Option<String>, Query, description = "Pull requests only: reviewer username or @me with a pending review request"),
        ("reviewed_by" = Option<String>, Query, description = "Pull requests previously reviewed by this user, including subsequently dismissed reviews"),
        ("review_status" = Option<String>, Query, description = "Current human review status: approved, changes_requested or review_required"),
        ("checks" = Option<String>, Query, description = "Pull requests only: combined head-commit CI state: pending, success or failure"),
        ("no_assignee" = Option<bool>, Query, description = "Issues or pull requests without an assignee"),
        ("no_label" = Option<bool>, Query, description = "Issues/PRs: match items without any label"),
        ("milestone" = Option<String>, Query, description = "Issues/PRs: milestone title, none or *"),
        ("mentions" = Option<String>, Query, description = "Issues/PRs: username (or @me) mentioned in the title, body or comments"),
        ("participant" = Option<String>, Query, description = "Issues/PRs: username (or @me) who authored, was assigned/reviewer or commented"),
        ("owner" = Option<Vec<String>>, Query, description = "Repository namespace scope (user or organization); repeat for several"),
        ("archived" = Option<String>, Query, description = "Repository archived state (true/false) applied to repositories, issues and pull requests"),
        ("sort" = Option<String>, Query, description = "Sort key: created, updated, stars, forks, name or path"),
        ("order" = Option<String>, Query, description = "Sort direction: asc or desc"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 400, description = "Invalid query or qualifier", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn search(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    RawQuery(raw): RawQuery,
) -> impl IntoResponse {
    let params = match SearchQuery::from_raw(raw.as_deref().unwrap_or("")) {
        Ok(params) => params,
        Err(message) => return AppError::bad_request(message).into_response(),
    };
    let pagination = PaginationParams::new(params.page, params.per_page);
    // Search is reachable anonymously; the actor scopes results to what they may
    // read. Without it, private repositories would leak through search.
    let actor_id = crate::api::auth::extract_user_id(&headers, &state.jwt_secret);

    let Some(mut kinds) = kinds_for(&params.r#type) else {
        return AppError::bad_request(
            "invalid type, must be one of: all, repo/repos, issue/issues, pr/prs, wiki, code",
        )
        .into_response();
    };

    if params.include_prs && kinds != [Kind::Issues] {
        return AppError::bad_request("include_prs requires issue search").into_response();
    }
    let mut filters = match build_filters(&params, &kinds, actor_id, &state).await {
        Ok(filters) => filters,
        Err(error) => return AppError::bad_request(error).into_response(),
    };

    if params.include_prs {
        // Both types must apply every requested condition.
        if let Err(error) = build_filters(&params, &[Kind::Pulls], actor_id, &state).await {
            return AppError::bad_request(error).into_response();
        }
        filters.mixed_items = true;
        filters.sort = filters.sort.or(Some(SortKey::Created));
        kinds.push(Kind::Pulls);
    }

    let items = kinds.iter().all(|kind| kind.has_state());
    if kinds != [Kind::Repos]
        && (filters.topic.is_some()
            || filters.stars.is_some()
            || (filters.language.is_some() && kinds != [Kind::Code] && !items))
    {
        return AppError::bad_request(
            "topic and stars require repository search, language requires repository, code, issue or PR search",
        )
        .into_response();
    }

    if !params.include_prs && !filters.has_filters() && !filters.has_text() {
        return AppError::bad_request("search query 'q' parameter is required").into_response();
    }

    // Code search is repository-scoped: there is no global index to walk, and
    // walking every private repository to build one is exactly what the
    // service must not do.
    if kinds == [Kind::Code] {
        return AppError::bad_request(
            "code search needs a repository: use /ai/repos/{owner}/{name}/search/code",
        )
        .into_response();
    }

    let execute = || {
        rg_core::search::service::search(
            &state.db,
            &filters,
            &kinds,
            actor_id,
            pagination.page,
            pagination.per_page,
        )
    };
    let advanced = filters.refinements.applied();
    let verify_scope = filters.mixed_items
        || (items && (filters.language.is_some() || filters.visibility.is_some()))
        || filters.refinements.project.is_some()
        || filters.refinements.size.is_some()
        || filters.refinements.team_mentions.is_some()
        || filters.refinements.interactions.is_some()
        || filters.refinements.reactions.is_some();
    let result = if advanced.is_empty() && !verify_scope {
        execute()
            .await
            .map_err(|error| AppError::internal(error.to_string()))
    } else {
        let guarded = async {
            check_search_credentials(&state, &headers, actor_id).await?;
            let page = execute()
                .await
                .map_err(|error| AppError::internal(error.to_string()))?;
            if verify_scope {
                // Recompute counts and rows against current source grants and
                // project memberships before releasing any result.
                let current = execute()
                    .await
                    .map_err(|error| AppError::internal(error.to_string()))?;
                if current != page {
                    return Err(AppError::coded(
                        StatusCode::CONFLICT,
                        "SEARCH_SCOPE_CHANGED",
                        "advanced search changed during recheck; retry the whole search",
                    ));
                }
            }
            check_search_credentials(&state, &headers, actor_id).await?;
            Ok(page)
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), guarded)
            .await
            .unwrap_or_else(|_| {
                Err(AppError::coded(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "SEARCH_TIMEOUT",
                    "advanced search exceeded its server time budget",
                ))
            })
    };
    match result {
        Ok((results, total)) => {
            let mut response = serde_json::json!({
                "results": results, "total": total, "page": pagination.page,
                "per_page": pagination.per_page,
            });
            // Older servers ignore unknown query keys. Acknowledge only
            // conditions the search service actually parsed and applied.
            let mut applied: Vec<_> = [
                ("visibility", items && filters.visibility.is_some()),
                ("include_prs", params.include_prs),
                ("stars", filters.stars.is_some()),
                ("topic", filters.topic.is_some()),
                (
                    "repo_language",
                    (kinds == [Kind::Repos] || items) && filters.language.is_some(),
                ),
                ("no_qualifier", filters.no_qualifier),
                ("no_assignee", filters.no_assignee),
                (
                    "pr_assignee",
                    kinds == [Kind::Pulls] && filters.assignee.is_some(),
                ),
                ("no_label", filters.no_label),
                ("review_requested", filters.review_requested.is_some()),
                ("reviewed_by", filters.reviewed_by.is_some()),
                ("review_status", filters.review_status.is_some()),
                ("checks", filters.checks.is_some()),
                ("milestone", filters.milestone.is_some()),
                ("mentions", filters.mentions.is_some()),
                ("participant", filters.participant.is_some()),
                (
                    "archived",
                    params.archived.is_some() && filters.archived.is_some(),
                ),
                ("owner", !filters.owners.is_empty()),
                ("issue_type", filters.issue_type.is_some()),
            ]
            .into_iter()
            .filter_map(|(key, enabled)| enabled.then_some(key))
            .collect();
            applied.extend(advanced);
            if !applied.is_empty() {
                response["applied_filters"] = serde_json::json!(applied);
            }
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(e) => e.into_response(),
    }
}

// Enforce the existing global-search PAT boundary after the request has
// started, including for a session JWT carrying a PAT identity.
async fn check_search_credentials(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    actor_id: Option<i64>,
) -> Result<(), AppError> {
    use crate::api::auth;
    let bearer = auth::extract_bearer_claims(headers, &state.jwt_secret);
    if headers.contains_key(crate::api::audit::ACCESS_TOKEN_ID_HEADER) && bearer.is_none() {
        return Err(AppError::forbidden("access token is no longer valid"));
    }
    for claims in [auth::extract_claims(headers, &state.jwt_secret), bearer]
        .into_iter()
        .flatten()
    {
        if auth::validate_session(&state.db, &claims).await.is_none() {
            return Err(AppError::forbidden("session is no longer valid"));
        }
        if let Some(token) = auth::session_access_token(&state.db, &claims).await? {
            if token.repo_allowlist.is_some()
                || !rg_core::auth::pat_scope::has_scope(&token.scopes, "repo:read")
            {
                return Err(AppError::forbidden(
                    "access token scope denied for global search",
                ));
            }
        }
    }
    if let Some(id) = actor_id {
        if rg_core::agent::owner_cap(&state.db, id).await? == rg_core::agent::OwnerCap::Denied {
            return Err(AppError::forbidden("account access denied"));
        }
    }
    Ok(())
}

/// Combine the qualifiers in `q` with the explicit query parameters.
///
/// A qualifier and its parameter may both be given as long as they agree;
/// disagreeing is a 400, because the caller contradicted itself and picking
/// one silently would answer a different question.
async fn build_filters(
    params: &SearchQuery,
    kinds: &[Kind],
    actor_id: Option<i64>,
    state: &AppState,
) -> Result<SearchFilters, String> {
    // Parse per kind and keep the first that accepts the qualifiers: `all`
    // spans kinds with different qualifier sets, so a `state:` in a combined
    // search must be accepted by the issue half rather than rejected outright.
    let mut last_error = None;
    let mut parsed = None;
    for kind in kinds {
        let parsed_query = if params.include_prs {
            SearchFilters::parse_advanced(&params.q, *kind)
        } else {
            SearchFilters::parse(&params.q, *kind)
        };
        match parsed_query {
            Ok(filters) => {
                parsed = Some(filters);
                break;
            }
            Err(error) => last_error = Some(error.0),
        }
    }
    let Some(mut filters) = parsed else {
        return Err(last_error.unwrap_or_else(|| "invalid search query".to_string()));
    };

    // Every parameter is the explicit spelling of one qualifier, so it goes
    // through the same parser: the accepted values cannot drift, and a
    // contradiction is reported instead of silently overriding one side.
    let kind = kinds
        .iter()
        .copied()
        .find(|kind| *kind != Kind::Code)
        .or_else(|| kinds.first().copied())
        .unwrap_or(Kind::Repos);
    let mut explicit: Vec<(&str, String)> = Vec::new();
    for (name, value) in [
        ("repo", params.repo.clone()),
        ("author", params.author.clone()),
        ("assignee", params.assignee.clone()),
        (
            "no-assignee",
            params.no_assignee.map(|value| value.to_string()),
        ),
        ("no-label", params.no_label.map(|value| value.to_string())),
        ("review-requested", params.review_requested.clone()),
        ("reviewed-by", params.reviewed_by.clone()),
        ("review-status", params.review_status.clone()),
        ("checks", params.checks.clone()),
        ("milestone", params.milestone.clone()),
        ("mentions", params.mentions.clone()),
        ("participant", params.participant.clone()),
        ("state", params.state.clone()),
        ("sort", params.sort.clone()),
        ("order", params.order.clone()),
        ("created", params.created.clone()),
        ("updated", params.updated.clone()),
        ("merged", params.merged.clone()),
        ("draft", params.draft.clone()),
        ("base", params.base.clone()),
        ("head", params.head.clone()),
        ("visibility", params.visibility.clone()),
        ("archived", params.archived.clone()),
        ("path", params.path.clone()),
        ("language", params.language.clone()),
        ("stars", params.stars.clone()),
        ("topic", params.topic.clone()),
        ("filename", params.filename.clone()),
    ] {
        if let Some(value) = value {
            explicit.push((name, value));
        }
    }
    for label in &params.label {
        explicit.push(("label", label.clone()));
    }
    for owner_name in &params.owner {
        explicit.push(("owner", owner_name.clone()));
    }
    for (name, value) in explicit {
        if value.trim().is_empty() {
            return Err(format!("{name} filter cannot be empty"));
        }
        // A qualifier kind that does not own this filter must not reject a
        // combined search: `state:` belongs to the issue half of `all`.
        let owner = if name == "state" || name == "label" {
            kinds
                .iter()
                .copied()
                .find(|kind| kind.has_state())
                .ok_or_else(|| {
                    format!("a {name} filter does not apply to {} search", params.r#type)
                })?
        } else if matches!(name, "milestone" | "mentions" | "participant") {
            kinds
                .iter()
                .copied()
                .find(|kind| kind.has_state())
                .ok_or_else(|| {
                    format!("a {name} filter does not apply to {} search", params.r#type)
                })?
        } else {
            kind
        };
        let mut parsed = SearchFilters::default();
        parsed
            .apply_explicit(name, &value, owner)
            .map_err(|error| error.0)?;
        merge_parameter(&mut filters, &parsed, name)?;
    }
    for (name, value) in &params.refinements {
        filters
            .refinements
            .apply(kind, name, value)
            .map_err(|error| error.0)?;
    }
    if kinds.len() != 1 && !filters.refinements.applied().is_empty() {
        return Err("advanced filters require a single search type".to_string());
    }
    if filters.refinements.match_fields.is_some() && !filters.has_text() {
        return Err("match requires search text".to_string());
    }
    if let Some(value) = params.issue_type.as_deref() {
        if kinds != [Kind::Issues] {
            return Err("issue_type requires issue search".into());
        }
        rg_core::issue::lifecycle::validate_issue_type(value, true)
            .map_err(|error| error.to_string())?;
        filters.issue_type = Some(value.to_owned());
    }
    filters.validate(kind).map_err(|error| error.0)?;

    resolve_me(&mut filters, actor_id, state).await?;
    Ok(filters)
}

/// Copy one parsed parameter into `filters`, refusing a contradiction.
///
/// The parser fills exactly one field per token, so the merge is "adopt unless
/// the qualifier already set a different value".
fn merge_parameter(
    filters: &mut SearchFilters,
    parsed: &SearchFilters,
    name: &str,
) -> Result<(), String> {
    let conflict =
        |field: &str| format!("the {field} parameter conflicts with the {field}: qualifier");
    if parsed.repo.is_some() {
        if filters.repo.is_some() && filters.repo != parsed.repo {
            return Err(conflict(name));
        }
        filters.repo = parsed.repo.clone();
    }
    if parsed.author.is_some() {
        if filters.author.is_some() && filters.author != parsed.author {
            return Err(conflict(name));
        }
        filters.author = parsed.author.clone();
    }
    if parsed.assignee.is_some() {
        if filters.assignee.is_some() && filters.assignee != parsed.assignee {
            return Err(conflict(name));
        }
        filters.assignee = parsed.assignee.clone();
    }
    if name == "no-assignee" {
        filters
            .set_no_assignee(parsed.no_assignee)
            .map_err(|error| error.0)?;
    }
    if name == "no-label" {
        filters
            .set_no_label(parsed.no_label)
            .map_err(|error| error.0)?;
    }
    if parsed.milestone.is_some() {
        if filters.milestone.is_some() && filters.milestone != parsed.milestone {
            return Err(conflict(name));
        }
        filters.milestone = parsed.milestone.clone();
    }
    if parsed.mentions.is_some() {
        if filters.mentions.is_some() && filters.mentions != parsed.mentions {
            return Err(conflict(name));
        }
        filters.mentions = parsed.mentions.clone();
    }
    if parsed.participant.is_some() {
        if filters.participant.is_some() && filters.participant != parsed.participant {
            return Err(conflict(name));
        }
        filters.participant = parsed.participant.clone();
    }
    for owner in &parsed.owners {
        if !filters.owners.iter().any(|existing| existing == owner) {
            filters.owners.push(owner.clone());
        }
    }
    if parsed.review_status.is_some() {
        if filters.review_status.is_some() && filters.review_status != parsed.review_status {
            return Err(conflict(name));
        }
        filters.review_status = parsed.review_status.clone();
    }
    if parsed.reviewed_by.is_some() {
        if filters.reviewed_by.is_some() && filters.reviewed_by != parsed.reviewed_by {
            return Err(conflict(name));
        }
        filters.reviewed_by = parsed.reviewed_by.clone();
    }
    if parsed.review_requested.is_some() {
        if filters.review_requested.is_some() && filters.review_requested != parsed.review_requested
        {
            return Err(conflict(name));
        }
        filters.review_requested = parsed.review_requested.clone();
    }
    if parsed.checks.is_some() {
        if filters.checks.is_some() && filters.checks != parsed.checks {
            return Err(conflict(name));
        }
        filters.checks = parsed.checks;
    }
    if parsed.state.is_some() {
        if filters.state.is_some() && filters.state != parsed.state {
            return Err(conflict(name));
        }
        filters.state = parsed.state;
    }
    for label in &parsed.label {
        if !filters.label.iter().any(|existing| existing == label) {
            filters.label.push(label.clone());
        }
    }
    if parsed.draft.is_some() {
        if filters.draft.is_some() && filters.draft != parsed.draft {
            return Err(conflict(name));
        }
        filters.draft = parsed.draft;
    }
    if parsed.base.is_some() {
        if filters.base.is_some() && filters.base != parsed.base {
            return Err(conflict(name));
        }
        filters.base = parsed.base.clone();
    }
    if parsed.head.is_some() {
        if filters.head.is_some() && filters.head != parsed.head {
            return Err(conflict(name));
        }
        filters.head = parsed.head.clone();
    }
    if parsed.visibility.is_some() {
        if filters.visibility.is_some() && filters.visibility != parsed.visibility {
            return Err(conflict(name));
        }
        filters.visibility = parsed.visibility;
    }
    if parsed.archived.is_some() {
        if filters.archived.is_some() && filters.archived != parsed.archived {
            return Err(conflict(name));
        }
        filters.archived = parsed.archived;
    }
    if parsed.created.is_some() {
        if filters.created.is_some() && filters.created != parsed.created {
            return Err(conflict(name));
        }
        filters.created = parsed.created.clone();
    }
    if parsed.updated.is_some() {
        if filters.updated.is_some() && filters.updated != parsed.updated {
            return Err(conflict(name));
        }
        filters.updated = parsed.updated.clone();
    }
    if parsed.merged.is_some() {
        if filters.merged.is_some() && filters.merged != parsed.merged {
            return Err(conflict(name));
        }
        filters.merged = parsed.merged.clone();
    }
    if parsed.language.is_some() {
        if filters.language.is_some() && filters.language != parsed.language {
            return Err(conflict(name));
        }
        filters.language = parsed.language.clone();
    }
    if parsed.topic.is_some() {
        if filters.topic.is_some() && filters.topic != parsed.topic {
            return Err(conflict(name));
        }
        filters.topic = parsed.topic.clone();
    }
    if parsed.stars.is_some() {
        if filters.stars.is_some() && filters.stars != parsed.stars {
            return Err(conflict(name));
        }
        filters.stars = parsed.stars.clone();
    }
    if parsed.filename.is_some() {
        if filters.filename.is_some() && filters.filename != parsed.filename {
            return Err(conflict(name));
        }
        filters.filename = parsed.filename.clone();
    }
    if parsed.path.is_some() {
        if filters.path.is_some() && filters.path != parsed.path {
            return Err(conflict(name));
        }
        filters.path = parsed.path.clone();
    }
    if parsed.sort.is_some() {
        if filters.sort.is_some() && filters.sort != parsed.sort {
            return Err(conflict(name));
        }
        filters.sort = parsed.sort;
    }
    if parsed.order.is_some() {
        if filters.order.is_some() && filters.order != parsed.order {
            return Err(conflict(name));
        }
        filters.order = parsed.order;
    }
    Ok(())
}

/// Replace `@me` with the caller's username.
///
/// Resolving here rather than in SQL keeps one definition of "me": the
/// authenticated actor. An anonymous caller asking for `@me` is a 400 — there
/// is no identity to expand, and answering "no rows" would look like an empty
/// result rather than a mistake.
pub(super) async fn resolve_me(
    filters: &mut SearchFilters,
    actor_id: Option<i64>,
    state: &AppState,
) -> Result<(), String> {
    let needs_me = filters.author.as_deref() == Some("@me")
        || filters.assignee.as_deref() == Some("@me")
        || filters.review_requested.as_deref() == Some("@me")
        || filters.reviewed_by.as_deref() == Some("@me")
        || filters.mentions.as_deref() == Some("@me")
        || filters.participant.as_deref() == Some("@me")
        || filters.refinements.commenter.as_deref() == Some("@me");
    if !needs_me {
        return Ok(());
    }
    let Some(actor_id) = actor_id else {
        return Err("@me needs an authenticated caller".to_string());
    };
    let user = rg_db::ops::user_ops::find_by_id(&state.db, actor_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "the acting account no longer exists".to_string())?;
    if filters.author.as_deref() == Some("@me") {
        filters.author = Some(user.username.clone());
    }
    if filters.assignee.as_deref() == Some("@me") {
        filters.assignee = Some(user.username.clone());
    }
    if filters.review_requested.as_deref() == Some("@me") {
        filters.review_requested = Some(user.username.clone());
    }
    if filters.reviewed_by.as_deref() == Some("@me") {
        filters.reviewed_by = Some(user.username.clone());
    }
    if filters.mentions.as_deref() == Some("@me") {
        filters.mentions = Some(user.username.clone());
    }
    if filters.participant.as_deref() == Some("@me") {
        filters.participant = Some(user.username.clone());
    }
    if filters.refinements.commenter.as_deref() == Some("@me") {
        filters.refinements.commenter = Some(user.username);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::kinds_for;
    use rg_core::search::filters::Kind;

    #[test]
    fn normalizes_search_type_aliases() {
        assert_eq!(
            kinds_for("all"),
            Some(vec![Kind::Repos, Kind::Issues, Kind::Wiki])
        );
        assert_eq!(kinds_for("repo"), Some(vec![Kind::Repos]));
        assert_eq!(kinds_for("repos"), Some(vec![Kind::Repos]));
        assert_eq!(kinds_for("issue"), Some(vec![Kind::Issues]));
        assert_eq!(kinds_for("issues"), Some(vec![Kind::Issues]));
        assert_eq!(kinds_for("pr"), Some(vec![Kind::Pulls]));
        assert_eq!(kinds_for("pulls"), Some(vec![Kind::Pulls]));
        assert_eq!(kinds_for("wiki"), Some(vec![Kind::Wiki]));
        assert_eq!(kinds_for("code"), Some(vec![Kind::Code]));
        assert_eq!(kinds_for("unknown"), None);
    }

    /// `all` must keep covering exactly what it covered before: adding pull
    /// requests or code to it would change every existing caller's result set.
    #[test]
    fn all_keeps_its_original_scope() {
        let kinds = kinds_for("all").unwrap();
        assert!(!kinds.contains(&Kind::Pulls));
        assert!(!kinds.contains(&Kind::Code));
    }
}
