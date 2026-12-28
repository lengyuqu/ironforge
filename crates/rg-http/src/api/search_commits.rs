//! Commit search inside one repository (`GET /repos/{owner}/{name}/search/commits`).
//!
//! Commit search is repository-scoped on purpose: there is no cross-repository
//! commit index, and building one by walking every private repository is
//! exactly the shape the platform forbids. A caller names one repository, one
//! ref, and gets that ref's history filtered by the same qualifiers the other
//! search types take (`author:`, `created:`, `sort:`, `order:`, `path:`).
//!
//! The walk is bounded: it reads at most [`MAX_WALK`] commits and returns at
//! most [`MAX_LIMIT`] rows, reporting `truncated` when the bound cut the
//! history short. A silently short answer would look like "no more matches".

use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::api::repo_access;
use crate::api::repo_content::existing_repo_path;
use crate::error::AppError;
use crate::AppState;

use rg_core::search::commit_search::CommitQuery;
use rg_core::search::filters::{Order, SearchFilters};

/// Most commits one request will walk before giving up.
pub const MAX_WALK: usize = 2_000;
/// Most commits one page may return.
pub const MAX_LIMIT: u64 = 100;
/// Rows returned when `limit` is not given.
pub const DEFAULT_LIMIT: u64 = 20;

#[derive(Debug, Deserialize)]
pub struct CommitSearchQuery {
    /// Free text plus qualifiers; the text matches the commit subject.
    #[serde(default)]
    pub q: Option<String>,
    /// Branch, tag or commit SHA (default: the repository's default branch).
    #[serde(default)]
    pub r#ref: Option<String>,
    /// Only commits touching this repository-relative path.
    #[serde(default)]
    pub path: Option<String>,
    /// Max rows (default 20, max 100).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Rows to skip (default 0).
    #[serde(default)]
    pub offset: Option<u64>,
    /// Author filter: name or email substring (same as `author:`).
    #[serde(default)]
    pub author: Option<String>,
    /// Sort key: created or updated (both are the author date here).
    #[serde(default)]
    pub sort: Option<String>,
    /// Sort direction: asc or desc (default desc, newest first).
    #[serde(default)]
    pub order: Option<String>,
    /// Bound path-history traversal for cross-repository searches.
    #[serde(default)]
    pub bounded: Option<bool>,
    pub allow_empty: Option<bool>,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub tree: Option<String>,
    #[serde(default)]
    pub author_name: Option<String>,
    #[serde(default)]
    pub committer_name: Option<String>,
    #[serde(default)]
    pub committer_email: Option<String>,
    #[serde(default)]
    pub author_email: Option<String>,
    #[serde(default)]
    pub committer: Option<String>,
    #[serde(default)]
    pub author_date: Option<String>,
    #[serde(default)]
    pub committer_date: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub merge: Option<String>,
}

/// One matching commit.
#[derive(Debug, Serialize, ToSchema)]
pub struct CommitSearchHit {
    pub sha: String,
    /// First line of the commit message.
    pub message: String,
    pub author: String,
    pub author_email: String,
    /// Author date, RFC 3339.
    pub date: String,
    pub parents: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committer_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committer_date: Option<String>,
}

/// The commit search answer.
#[derive(Debug, Serialize, ToSchema)]
pub struct CommitSearchPage {
    /// The ref the walk started from, as it was resolved.
    pub r#ref: String,
    /// The commit that ref points at, or the empty string for an accepted unborn repository.
    pub commit_sha: String,
    /// Confirmed unborn repository with no refs, when requested by the client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty_repository: Option<bool>,
    pub commits: Vec<CommitSearchHit>,
    /// Matches across the whole walk, not just this page.
    pub total: u64,
    pub limit: u64,
    pub offset: u64,
    /// The walk hit [`MAX_WALK`] before the history ended, so `total` is a
    /// lower bound.
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_bounded: Option<bool>,
    /// Stable repository identity for opt-in bounded scans.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<i64>,
    /// Repository identity and read access were guarded and rechecked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_guarded: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub applied_filters: Vec<&'static str>,
}

/// GET /api/v1/repos/{owner}/{name}/search/commits
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/search/commits",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("q" = Option<String>, Query, description = "Text matched against the commit subject, plus qualifiers (author:, created:, sort:, order:)"),
        ("ref" = Option<String>, Query, description = "Branch, tag or commit SHA (default: the default branch)"),
        ("path" = Option<String>, Query, description = "Only commits touching this repository-relative path"),
        ("limit" = Option<u64>, Query, description = "Max rows (default 20, max 100)"),
        ("offset" = Option<u64>, Query, description = "Rows to skip (default 0)"),
        ("bounded" = Option<bool>, Query, description = "Guard repository identity, recheck read access, and bound examined path-history commits to 2000"),
        ("allow_empty" = Option<bool>, Query, description = "With bounded=true and no explicit ref, return zero hits from an unborn repository without refs"),
        ("hash" = Option<String>, Query, description = "Full commit object ID"),
        ("tree" = Option<String>, Query, description = "Full root tree object ID"),
        ("author_name" = Option<String>, Query, description = "Exact author name, case-insensitive"),
        ("committer_name" = Option<String>, Query, description = "Exact committer name, case-insensitive"),
        ("committer_email" = Option<String>, Query, description = "Exact committer email, case-insensitive"),
        ("author_email" = Option<String>, Query, description = "Exact author email, case-insensitive"),
        ("committer" = Option<String>, Query, description = "Committer name or email substring"),
        ("author_date" = Option<String>, Query, description = "UTC author date or range"),
        ("committer_date" = Option<String>, Query, description = "UTC committer date or range"),
        ("parent" = Option<String>, Query, description = "Full direct parent commit SHA"),
        ("merge" = Option<String>, Query, description = "Merge commit with at least two direct parents"),
    ),
    responses(
        (status = 200, description = "Matching commits, newest first unless sort says otherwise", body = CommitSearchPage),
        (status = 400, description = "Invalid qualifier or path", body = serde_json::Value),
        (status = 401, description = "Authentication required", body = serde_json::Value),
        (status = 404, description = "Repository or ref not found", body = serde_json::Value),
        (status = 409, description = "Guarded commit history could not be read completely", body = serde_json::Value),
    ),
)]
pub async fn search_commits(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Query(params): Query<CommitSearchQuery>,
) -> Result<Json<CommitSearchPage>, AppError> {
    let allow_empty = params.allow_empty == Some(true);
    if allow_empty && (params.bounded != Some(true) || params.r#ref.is_some()) {
        return Err(AppError::bad_request(
            "allow_empty requires bounded commit search without an explicit ref",
        ));
    }
    let mut filters = SearchFilters::parse(
        params.q.as_deref().unwrap_or_default(),
        rg_core::search::filters::Kind::Commits,
    )
    .map_err(|error| AppError::bad_request(error.0))?;
    for (name, value) in [
        ("hash", params.hash.as_deref()),
        ("tree", params.tree.as_deref()),
        ("author_name", params.author_name.as_deref()),
        ("committer_name", params.committer_name.as_deref()),
        ("committer_email", params.committer_email.as_deref()),
        ("author_email", params.author_email.as_deref()),
        ("committer", params.committer.as_deref()),
        ("author_date", params.author_date.as_deref()),
        ("committer_date", params.committer_date.as_deref()),
        ("parent", params.parent.as_deref()),
        ("merge", params.merge.as_deref()),
    ] {
        if let Some(value) = value {
            filters
                .refinements
                .apply(rg_core::search::filters::Kind::Commits, name, value)
                .map_err(|error| AppError::bad_request(error.0))?;
        }
    }
    let advanced = !filters.refinements.applied().is_empty();
    if params.bounded == Some(true) || advanced {
        return tokio::time::timeout(std::time::Duration::from_secs(30), async move {
            let _guard = rg_core::repo::service::lock_repository_lifecycle().await;
            search_commits_inner(state, (owner, name), headers, params, filters, true).await
        })
        .await
        .map_err(|_| {
            AppError::coded(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "SCOPED_SEARCH_TIMEOUT",
                "scoped search exceeded its server time budget",
            )
        })?;
    }
    search_commits_inner(state, (owner, name), headers, params, filters, false).await
}

async fn search_commits_inner(
    state: AppState,
    (owner, name): (String, String),
    headers: HeaderMap,
    params: CommitSearchQuery,
    mut filters: SearchFilters,
    scoped: bool,
) -> Result<Json<CommitSearchPage>, AppError> {
    let repo = if scoped {
        repo_access::require_scoped_read(&state, &headers, &owner, &name).await?
    } else {
        repo_access::require_read(&state, &headers, &owner, &name).await?
    };
    let repo_path = existing_repo_path(&state, &owner, &name)?;

    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = params.offset.unwrap_or(0);
    if scoped && (filters.repo.is_some() || !filters.owners.is_empty()) {
        return Err(AppError::bad_request(
            "use --scope-repo instead of repository or owner qualifiers for scoped commit search",
        ));
    }
    // `path:` is a qualifier in `q` as well as a parameter; the parameter is
    // the explicit form and wins when the qualifier is absent.
    if filters.path.is_none() {
        filters.path = params.path.clone();
    } else if params.path.is_some() && filters.path != params.path {
        return Err(AppError::bad_request(
            "the path parameter conflicts with the path: qualifier",
        ));
    }
    if let Some(path) = &filters.path {
        if path.trim().is_empty() {
            return Err(AppError::bad_request("path filter cannot be empty"));
        }
        if path.split('/').any(|part| part == ".." || part == ".") {
            return Err(AppError::bad_request("invalid path"));
        }
    }
    // The explicit parameters spell the same filters as the qualifiers; a
    // disagreement is reported rather than silently resolved.
    if let Some(author) = &params.author {
        if author.trim().is_empty() {
            return Err(AppError::bad_request("author filter cannot be empty"));
        }
        match &filters.author {
            Some(existing) if existing != author => {
                return Err(AppError::bad_request(
                    "the author parameter conflicts with the author: qualifier",
                ))
            }
            _ => filters.author = Some(author.clone()),
        }
    }
    if let Some(sort) = &params.sort {
        if sort.trim().is_empty() {
            return Err(AppError::bad_request("sort filter cannot be empty"));
        }
        let requested = parse_sort(sort)?;
        if filters.sort.is_some() && filters.sort != requested {
            return Err(AppError::bad_request(
                "the sort parameter conflicts with the sort: qualifier",
            ));
        }
        filters.sort = requested;
    }
    if let Some(order) = &params.order {
        if order.trim().is_empty() {
            return Err(AppError::bad_request("order filter cannot be empty"));
        }
        let requested = parse_order(order)?;
        if filters.order.is_some() && filters.order != Some(requested) {
            return Err(AppError::bad_request(
                "the order parameter conflicts with the order: qualifier",
            ));
        }
        filters.order = Some(requested);
    }

    let requested_ref = params
        .r#ref
        .clone()
        .unwrap_or_else(|| format!("refs/heads/{}", repo.default_branch));
    let applied_filters = filters.refinements.applied();
    let show_signatures = !applied_filters.is_empty();
    let query = CommitQuery {
        git_ref: requested_ref,
        path: filters.path.clone(),
        text: filters.query.clone(),
        author: filters.author.clone(),
        created: filters.created.clone(),
        refinements: filters.refinements,
        sort: filters.sort,
        order: filters.order.unwrap_or(Order::Desc),
        limit,
        offset,
        max_examined: scoped.then_some(MAX_WALK),
    };

    // The walk is git work over potentially many commits: keep it off the
    // async workers.
    let allow_empty = params.allow_empty == Some(true);
    let empty_ref = allow_empty.then(|| query.git_ref.clone());
    let result = crate::api::repo_content::run_blocking(move || {
        let result = rg_core::search::commit_search::search_commits(&repo_path, &query);
        crate::api::repo_content::allow_empty_search(result, &repo_path, allow_empty)
    })
    .await;

    if scoped {
        let current = repo_access::require_scoped_read(&state, &headers, &owner, &name).await?;
        if current.id != repo.id {
            return Err(AppError::not_found("repository no longer available"));
        }
    }

    let (git_ref, commit_sha, commits, total, truncated, empty_repository) = match result? {
        Some(page) => (
            page.git_ref,
            page.commit_sha,
            page.commits,
            page.total,
            page.truncated,
            None,
        ),
        None => (
            empty_ref.unwrap_or_default(),
            String::new(),
            Vec::new(),
            0,
            false,
            Some(true),
        ),
    };

    Ok(Json(CommitSearchPage {
        r#ref: git_ref,
        commit_sha,
        empty_repository,
        commits: commits
            .into_iter()
            .map(|hit| CommitSearchHit {
                sha: hit.sha,
                message: hit.message,
                author: hit.author,
                author_email: hit.author_email,
                date: hit.date,
                parents: hit.parents,
                committer: show_signatures.then_some(hit.committer).flatten(),
                committer_email: show_signatures.then_some(hit.committer_email).flatten(),
                committer_date: show_signatures.then_some(hit.committer_date).flatten(),
            })
            .collect(),
        total,
        limit,
        offset,
        truncated,
        scan_bounded: params.bounded.filter(|value| *value),
        repository_id: params.bounded.filter(|value| *value).map(|_| repo.id),
        scope_guarded: params.bounded.filter(|value| *value),
        applied_filters,
    }))
}

/// Parse a sort key through the qualifier parser, so the accepted values
/// cannot drift from `sort:`.
fn parse_sort(raw: &str) -> Result<Option<rg_core::search::filters::SortKey>, AppError> {
    SearchFilters::parse(
        &format!("sort:{raw}"),
        rg_core::search::filters::Kind::Commits,
    )
    .map(|filters| filters.sort)
    .map_err(|error| AppError::bad_request(error.0))
}

/// Parse a sort direction through the qualifier parser.
fn parse_order(raw: &str) -> Result<Order, AppError> {
    SearchFilters::parse(
        &format!("order:{raw}"),
        rg_core::search::filters::Kind::Commits,
    )
    .map(|filters| filters.order.unwrap_or(Order::Desc))
    .map_err(|error| AppError::bad_request(error.0))
}

#[cfg(test)]
mod tests {
    use super::{MAX_LIMIT, MAX_WALK};

    #[test]
    fn bounds_are_documented_and_sane() {
        assert_eq!(MAX_LIMIT, 100);
        assert!(MAX_WALK as u64 > MAX_LIMIT);
    }
}
