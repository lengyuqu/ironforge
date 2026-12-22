//! Global search API handler.
//!
//! One endpoint covers repositories, issues, pull requests, wiki pages and
//! code. `q` carries free text plus qualifiers (`repo:`, `state:`, `label:`, …);
//! the explicit query parameters spell the same filters, and an explicit
//! parameter wins over the qualifier so a wrapper script can always pin one.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;

use crate::error::AppError;
use crate::pagination::PaginationParams;
use crate::AppState;

use rg_core::search::filters::{Kind, SearchFilters};

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
    #[serde(default = "default_search_type")]
    pub r#type: String,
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
    /// Issue assignee filter, a username or `@me` (same as `assignee:`).
    #[serde(default)]
    pub assignee: Option<String>,
    /// Issues only: match issues without any assignee.
    #[serde(default)]
    pub no_assignee: Option<bool>,
    /// Issues/PRs: match items without any label.
    #[serde(default)]
    pub no_label: Option<bool>,
    /// Pull requests only: a user or `@me` with a pending review request.
    #[serde(default)]
    pub review_requested: Option<String>,
    /// Pull requests only: combined CI check state (pending/success/failure).
    #[serde(default)]
    pub checks: Option<String>,
    /// Issue/PR state filter: open, closed or merged (same as `state:`).
    #[serde(default)]
    pub state: Option<String>,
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
    /// Repositories only: visibility (public/private).
    #[serde(default)]
    pub visibility: Option<String>,
    /// Repositories only: archived state (true/false).
    #[serde(default)]
    pub archived: Option<String>,
    /// Code search only: repository-relative path prefix.
    #[serde(default)]
    pub path: Option<String>,
    /// Code search only: language label.
    #[serde(default)]
    pub language: Option<String>,
    /// Code search only: file name filter.
    #[serde(default)]
    pub filename: Option<String>,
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
        ("state" = Option<String>, Query, description = "Issue/PR state: open, closed or merged"),
        ("label" = Option<Vec<String>>, Query, description = "Label filter; repeat for several"),
        ("review_requested" = Option<String>, Query, description = "Pull requests only: reviewer username or @me with a pending review request"),
        ("checks" = Option<String>, Query, description = "Pull requests only: combined head-commit CI state: pending, success or failure"),
        ("no_assignee" = Option<bool>, Query, description = "Issues only: match issues without any assignee"),
        ("no_label" = Option<bool>, Query, description = "Issues/PRs: match items without any label"),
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
    Query(params): Query<SearchQuery>,
) -> impl IntoResponse {
    let pagination = PaginationParams::new(params.page, params.per_page);
    // Search is reachable anonymously; the actor scopes results to what they may
    // read. Without it, private repositories would leak through search.
    let actor_id = crate::api::auth::extract_user_id(&headers, &state.jwt_secret);

    let Some(kinds) = kinds_for(&params.r#type) else {
        return AppError::bad_request(
            "invalid type, must be one of: all, repo/repos, issue/issues, pr/prs, wiki, code",
        )
        .into_response();
    };

    let filters = match build_filters(&params, &kinds, actor_id, &state).await {
        Ok(filters) => filters,
        Err(error) => return AppError::bad_request(error).into_response(),
    };

    if !filters.has_filters() && !filters.has_text() {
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

    match rg_core::search::service::search(
        &state.db,
        &filters,
        &kinds,
        actor_id,
        pagination.page,
        pagination.per_page,
    )
    .await
    {
        Ok((results, total)) => {
            let mut response = serde_json::json!({
                "results": results, "total": total, "page": pagination.page,
                "per_page": pagination.per_page,
            });
            // Older servers ignore unknown query keys. Acknowledge only
            // conditions the search service actually parsed and applied.
            let applied: Vec<_> = [
                ("no_assignee", filters.no_assignee),
                ("no_label", filters.no_label),
                ("review_requested", filters.review_requested.is_some()),
                ("checks", filters.checks.is_some()),
            ]
            .into_iter()
            .filter_map(|(key, enabled)| enabled.then_some(key))
            .collect();
            if !applied.is_empty() {
                response["applied_filters"] = serde_json::json!(applied);
            }
            (StatusCode::OK, Json(response)).into_response()
        }
        Err(e) => AppError::internal(e.to_string()).into_response(),
    }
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
        match SearchFilters::parse(&params.q, *kind) {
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
            params
                .no_assignee
                .filter(|v| *v)
                .map(|_| "true".to_string()),
        ),
        (
            "no-label",
            params.no_label.filter(|v| *v).map(|_| "true".to_string()),
        ),
        ("review-requested", params.review_requested.clone()),
        ("checks", params.checks.clone()),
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
        ("filename", params.filename.clone()),
    ] {
        if let Some(value) = value {
            explicit.push((name, value));
        }
    }
    for label in &params.label {
        explicit.push(("label", label.clone()));
    }
    for (name, value) in explicit {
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
        } else {
            kind
        };
        let parsed =
            SearchFilters::parse(&format!("{name}:{value}"), owner).map_err(|error| error.0)?;
        merge_parameter(&mut filters, &parsed, name)?;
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
    if parsed.no_assignee {
        filters.no_assignee = true;
    }
    if parsed.no_label {
        filters.no_label = true;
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
async fn resolve_me(
    filters: &mut SearchFilters,
    actor_id: Option<i64>,
    state: &AppState,
) -> Result<(), String> {
    let needs_me = filters.author.as_deref() == Some("@me")
        || filters.assignee.as_deref() == Some("@me")
        || filters.review_requested.as_deref() == Some("@me");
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
        filters.review_requested = Some(user.username);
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
