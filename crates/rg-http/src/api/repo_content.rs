//! REST API handlers for repository content browsing (tree, blob, history).

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono;
use rg_core::error::{CoreContext, CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;

use crate::api::auth::{extract_ci_job_claims, extract_claims, extract_user_id};
use crate::error::AppError;
use crate::AppState;

// ── Request / Response types ──────────────────────────────────────────

#[derive(Deserialize)]
pub struct TreeQuery {
    /// Git ref (branch, tag, commit SHA). Defaults to the configured branch, then HEAD.
    #[serde(default)]
    pub r#ref: Option<String>,
    /// Sub-path within the tree. Default: root
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Deserialize)]
pub struct BlobQuery {
    #[serde(default)]
    pub r#ref: Option<String>,
}

#[derive(Deserialize)]
pub struct LogQuery {
    #[serde(default)]
    pub r#ref: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<usize>,
}

#[derive(Serialize)]
pub struct BlameCommitInfo {
    pub sha: String,
    pub author: String,
    pub email: String,
    pub date: String,
    pub message: String,
}

#[derive(Serialize)]
pub struct BlameHunkEntry {
    /// 1-based first line of the hunk in the blamed revision.
    pub start_line: u32,
    /// 1-based first line of the hunk in the introducing commit's version.
    pub original_start_line: u32,
    /// Present when the file had a different name in the introducing commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_path: Option<String>,
    pub commit: BlameCommitInfo,
    pub lines: Vec<String>,
}

#[derive(Serialize)]
pub struct BlameResponse {
    pub path: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// SHA the ref resolved to.
    pub commit_sha: String,
    pub total_lines: u32,
    pub hunks: Vec<BlameHunkEntry>,
}

impl BlameResponse {
    fn from_blame(path: String, git_ref: String, blame: rg_git::blame::Blame) -> Self {
        Self {
            path,
            git_ref,
            commit_sha: blame.commit_sha,
            total_lines: blame.total_lines,
            hunks: blame
                .hunks
                .into_iter()
                .map(|h| BlameHunkEntry {
                    start_line: h.start_line,
                    original_start_line: h.original_start_line,
                    original_path: h.original_path,
                    commit: BlameCommitInfo {
                        sha: h.commit.sha,
                        author: h.commit.author_name,
                        email: h.commit.author_email,
                        date: chrono::DateTime::<chrono::Utc>::from_timestamp(
                            h.commit.author_time,
                            0,
                        )
                        .map(|dt| dt.to_rfc3339())
                        .unwrap_or_default(),
                        message: h.commit.summary,
                    },
                    lines: h.lines,
                })
                .collect(),
        }
    }
}

/// Request body for creating/updating a file.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateOrUpdateFileRequest {
    /// Branch name (default: repo's default branch)
    #[serde(default)]
    pub branch: Option<String>,
    /// File content (UTF-8 string, not base64)
    pub content: String,
    /// Commit message
    pub message: String,
    /// Blob SHA of the file being updated (required for updates, omit for creates)
    #[serde(default)]
    pub sha: Option<String>,
    /// The commit the branch must be at. If the branch has moved, nothing is
    /// written and the answer is 409 with `reason: "REF_ADVANCED"`.
    #[serde(default)]
    pub expected_sha: Option<String>,
    /// Check everything and report what would happen without writing. The
    /// `X-Dry-Run: 1` header means the same.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// Query parameters for deleting a file.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct DeleteFileQuery {
    /// Branch name (default: repo's default branch)
    #[serde(default)]
    pub branch: Option<String>,
    /// Commit message
    pub message: String,
    /// Blob SHA of the file (required to prevent accidental deletes)
    pub sha: String,
    /// The commit the branch must be at; see [`CreateOrUpdateFileRequest`].
    #[serde(default)]
    pub expected_sha: Option<String>,
    /// Report what would happen without deleting. `X-Dry-Run: 1` means the same.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// Response for file creation/update/deletion.
#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub struct FileOperationResponse {
    pub success: bool,
    pub file_path: String,
    pub commit_sha: String,
    pub message: String,
}

#[derive(Serialize)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    pub kind: String, // "tree" | "blob"
    pub size: Option<i64>,
    pub sha: Option<String>,
}

#[derive(Serialize)]
pub struct BlobContent {
    pub path: String,
    pub sha: String,
    /// The commit whose tree supplied this blob, when browsing a commitish.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub size: i64,
    pub content: String,
    pub encoding: String, // "utf-8" | "base64"
    pub is_binary: bool,
    /// False when `content` is the complete blob. Clients must reject a
    /// response that sets this or whose decoded length disagrees with `size`.
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct CommitEntry {
    pub sha: String,
    pub parents: Vec<String>,
    #[serde(rename = "author")]
    pub author_name: String,
    #[serde(skip_serializing)]
    pub author_email: String,
    #[serde(rename = "date")]
    pub author_date: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpg_signature: Option<GpgSignature>,
}

#[derive(Default, Serialize)]
struct CommitLog {
    commits: Vec<CommitEntry>,
    commit_sha: Option<String>,
    has_more: bool,
}

/// GPG signature information for a commit.
#[derive(Serialize)]
pub struct GpgSignature {
    pub verified: bool,
    pub signer_key: Option<String>,
    pub signer_name: Option<String>,
    pub signer_email: Option<String>,
    pub status: String,
}

// ── Handlers ──────────────────────────────────────────────────────────

/// H-02: validate owner/repo before they are used to build a repository path.
pub(crate) fn validate_owner_repo(owner: &str, repo: &str) -> Result<(), AppError> {
    rg_core::platform::validate_repo_path(owner)
        .and_then(|()| rg_core::platform::validate_repo_path(repo))
        .map_err(|e| AppError::bad_request(e.to_string()))
}

/// Locate the bare repository on disk for a repo the database already knows.
///
/// If the database row exists but the directory is gone, that is a storage
/// inconsistency on the server, not a missing resource for the caller: answer
/// with a sanitised 500 and keep the filesystem path in the server log only.
pub(crate) fn existing_repo_path(
    state: &AppState,
    owner: &str,
    repo: &str,
) -> Result<std::path::PathBuf, AppError> {
    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, repo));
    if !repo_path.exists() {
        return Err(AppError::from(CoreError::internal(format!(
            "repository storage missing on disk: {}",
            repo_path.display()
        ))));
    }
    Ok(repo_path)
}

/// Resolve a repo by owner/name and enforce read access.
/// Returns the repo model. Public repos are always accessible;
/// private repos require a valid JWT and the user must have read permission.
async fn resolve_and_check_access(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo: &str,
) -> Result<rg_db::entities::repository::Model, AppError> {
    let repo_model = rg_core::repo::service::find_repo_by_owner_name(&state.db, owner, repo)
        .await?
        .ok_or_else(|| AppError::not_found("repository not found"))?;

    let actor_id = extract_user_id(headers, &state.jwt_secret);
    match rg_core::repo::service::can_read_repo(&state.db, &repo_model, actor_id).await {
        Ok(true) => {}
        Ok(false)
            if actor_id.is_none()
                && extract_ci_job_claims(
                    headers,
                    &state.jwt_secret,
                    repo_model.id,
                    "repo:read",
                )
                .is_some() => {}
        Ok(false) if repo_model.is_private && actor_id.is_none() => {
            return Err(AppError::unauthorized("authentication required"));
        }
        Ok(false) => {
            return Err(AppError::forbidden("access denied"));
        }
        Err(e) => return Err(AppError::from(e)),
    }

    Ok(repo_model)
}

// ── Individual handlers ─────────────────────────────────────────────────

fn browsing_ref(
    repo_path: &std::path::Path,
    requested: Option<String>,
    default_branch: &str,
) -> CoreResult<String> {
    if let Some(requested) = requested {
        return Ok(requested);
    }
    let branch = format!("refs/heads/{default_branch}");
    // Older repositories could have an unborn HEAD pointing at the template
    // branch even after a push to their configured default branch.
    if rg_git::ops::try_rev_parse(repo_path, &branch)?.is_some() {
        Ok(branch)
    } else {
        Ok("HEAD".to_owned())
    }
}

/// List tree entries (directory listing) for a repo.
/// GET /api/v1/repos/:owner/:name/tree
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/tree",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_tree(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    Query(params): Query<TreeQuery>,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // H-01: Auth check for private repos
    let repo_model = match resolve_and_check_access(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let repo_path = match existing_repo_path(&state, &owner, &repo) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };

    let sub_path = params.path.unwrap_or_default();

    let result = run_blocking(move || {
        let git_ref = browsing_ref(&repo_path, params.r#ref, &repo_model.default_branch)?;
        list_tree_or_empty(&repo_path, &git_ref, &sub_path)
    })
    .await;

    match result {
        Ok(entries) => (
            StatusCode::OK,
            Json(serde_json::json!({ "entries": entries })),
        )
            .into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// List a tree, treating a repository without commits as an empty listing.
fn list_tree_or_empty(
    repo_path: &std::path::Path,
    git_ref: &str,
    sub_path: &str,
) -> CoreResult<Vec<TreeEntry>> {
    match list_tree_entries(repo_path, git_ref, sub_path) {
        // A freshly-created repo with no commits has an unborn HEAD, which
        // can't be resolved to a tree. That's not an error — return an
        // empty tree so the UI can render the empty-repo state.
        Err(_) if is_empty_repo(repo_path) => Ok(Vec::new()),
        other => other,
    }
}

/// Returns true if the repository has no commits yet (unborn HEAD), e.g. a
/// repo that was just created but never pushed to.
pub(crate) fn is_empty_repo(repo_path: &std::path::Path) -> bool {
    match gix::open(repo_path) {
        Ok(repo) => match repo.head() {
            // `Head::id()` is None when HEAD points at a branch that doesn't
            // exist yet (no commits).
            Ok(head) => head.id().is_none(),
            Err(_) => true,
        },
        Err(_) => false,
    }
}

/// Get blob (file) content.
/// GET /api/v1/repos/:owner/:name/blob/:path
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/blob/{*path}",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_blob(
    State(state): State<AppState>,
    Path((owner, repo, path)): Path<(String, String, String)>,
    headers: HeaderMap,
    Query(params): Query<BlobQuery>,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // H-01: Auth check for private repos
    let repo_model = match resolve_and_check_access(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let repo_path = match existing_repo_path(&state, &owner, &repo) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };

    match run_blocking(move || {
        let git_ref = browsing_ref(&repo_path, params.r#ref, &repo_model.default_branch)?;
        get_blob_content(&repo_path, &git_ref, &path)
    })
    .await
    {
        Ok(blob) => (StatusCode::OK, Json(blob)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Get commit log for a repo or a specific file.
/// GET /api/v1/repos/:owner/:name/log
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/log",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("ref" = Option<String>, Query, description = "Git ref (branch/tag/sha); defaults to the configured branch, then HEAD"),
        ("path" = Option<String>, Query, description = "Only commits that changed this file or directory (like `git log -- <path>`); renames are not followed"),
        ("limit" = Option<i64>, Query, description = "Max number of commits"),
        ("offset" = Option<usize>, Query, description = "Skip this many matching commits. Pass the returned commit_sha as ref to keep pagination stable."),
    ),
    responses(
        (status = 200, description = "Commits, resolved tip commit_sha and has_more", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_log(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    Query(params): Query<LogQuery>,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // H-01: Auth check for private repos
    let repo_model = match resolve_and_check_access(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let repo_path = match existing_repo_path(&state, &owner, &repo) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };

    let limit = params.limit.unwrap_or(50).clamp(0, 100) as usize;
    let offset = params.offset.unwrap_or(0);
    let file_path = params.path.unwrap_or_default();
    let file_path = file_path.trim_matches('/');
    if file_path
        .split('/')
        .any(|c| c == "." || c == ".." || (c.is_empty() && !file_path.is_empty()))
    {
        return AppError::bad_request("invalid path").into_response();
    }
    let file_path = file_path.to_string();

    // A path-filtered log walks and diffs history, so it must not run on the async workers.
    match run_blocking(move || {
        let git_ref = browsing_ref(&repo_path, params.r#ref, &repo_model.default_branch)?;
        get_commit_log(&repo_path, &git_ref, &file_path, offset, limit)
    })
    .await
    {
        Ok(log) => Json(log).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
pub struct CommitDiffQuery {
    parent: Option<usize>,
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/commits/{sha}/diff",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("sha" = String, Path, description = "Commit ID or unambiguous abbreviation"),
        ("parent" = Option<usize>, Query, description = "1-based parent number; defaults to the first parent, or the empty tree for an initial commit"),
    ),
    responses(
        (status = 200, description = "Bounded file diff for a commit", body = serde_json::Value),
        (status = 400, description = "Invalid commit ID or parent number"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Commit or repository not found"),
    ),
)]
pub async fn get_commit_diff(
    State(state): State<AppState>,
    Path((owner, name, sha)): Path<(String, String, String)>,
    headers: HeaderMap,
    Query(query): Query<CommitDiffQuery>,
) -> Result<Json<rg_core::pull_request::CommitDiff>, AppError> {
    validate_owner_repo(&owner, &name)?;
    let repo = super::repo_access::require_read(&state, &headers, &owner, &name).await?;
    let namespace = rg_core::repo::service::repo_namespace(&state.db, &repo).await?;
    let repo_path = existing_repo_path(&state, &namespace, &repo.name)?;
    let diff =
        run_blocking(move || rg_core::pull_request::diff_commit(&repo_path, &sha, query.parent))
            .await?;
    Ok(Json(diff))
}

/// Per-line authorship for a file (`git blame`).
/// GET /api/v1/repos/:owner/:name/blame/*path
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/blame/{path}",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("path" = String, Path, description = "File path"),
        ("ref" = Option<String>, Query, description = "Git ref (branch/tag/sha); defaults to the configured branch, then HEAD"),
    ),
    responses(
        (status = 200, description = "Hunks of consecutive lines attributed to the commit that introduced them", body = serde_json::Value),
        (status = 400, description = "Binary or oversized file", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 404, description = "Repository, ref or path not found", body = serde_json::Value),
    ),
)]
pub async fn get_blame(
    State(state): State<AppState>,
    Path((owner, repo, path)): Path<(String, String, String)>,
    headers: HeaderMap,
    Query(params): Query<BlobQuery>,
) -> impl IntoResponse {
    if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
        return AppError::bad_request(e.to_string()).into_response();
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&repo) {
        return AppError::bad_request(e.to_string()).into_response();
    }

    let repo_model = match resolve_and_check_access(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, repo));
    if !repo_path.exists() {
        return AppError::not_found("repository not found").into_response();
    }

    let path = path.trim_matches('/').to_string();
    if path.is_empty()
        || path
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return AppError::bad_request("invalid file path").into_response();
    }
    // Blame walks history and diffs on every ancestor — keep it off the async workers.
    let result = run_blocking({
        let path = path.clone();
        move || {
            let git_ref = browsing_ref(&repo_path, params.r#ref, &repo_model.default_branch)?;
            let blame = rg_git::blame::blame_file(&repo_path, &git_ref, &path);
            Ok::<_, CoreError>((git_ref, blame))
        }
    })
    .await;
    let (git_ref, result) = match result {
        Ok(result) => result,
        Err(e) => return AppError::from(e).into_response(),
    };

    match result {
        Ok(blame) => (
            StatusCode::OK,
            Json(BlameResponse::from_blame(path, git_ref, blame)),
        )
            .into_response(),
        Err(rg_git::blame::BlameError::NotFound(p)) => {
            AppError::not_found(format!("path '{p}' not found at ref '{git_ref}'")).into_response()
        }
        Err(
            e @ (rg_git::blame::BlameError::NotAFile(_)
            | rg_git::blame::BlameError::Binary
            | rg_git::blame::BlameError::TooLarge { .. }),
        ) => AppError::bad_request(e).into_response(),
        // Unresolvable refs surface as `Other`; treat them like get_blob does.
        Err(rg_git::blame::BlameError::Other(e)) => {
            tracing::warn!(error = %e, %git_ref, "blame failed");
            AppError::not_found(format!("cannot blame '{path}' at ref '{git_ref}'")).into_response()
        }
    }
}

/// List branches.
/// GET /api/v1/repos/:owner/:name/branches
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/branches",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_branches(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // H-01: Auth check for private repos
    let _repo = match resolve_and_check_access(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let repo_path = match existing_repo_path(&state, &owner, &repo) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };

    match run_blocking(move || list_branch_names(&repo_path)).await {
        Ok(branches) => (StatusCode::OK, Json(branches)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Query of `DELETE /repos/:owner/:name/branches/*branch`.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
pub struct DeleteBranchQuery {
    /// Delete only while the branch is still at this commit (409 `REF_ADVANCED`
    /// otherwise), so a stale "this is merged" decision cannot discard new work.
    #[serde(default)]
    pub expected_sha: Option<String>,
    /// Run every check and report what would be deleted. `X-Dry-Run: 1` means the same.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// Turn a refused branch delete into the REST error, with a stable `reason`.
pub(crate) fn delete_branch_error(error: rg_core::repo::branch::DeleteBranchError) -> AppError {
    use rg_core::repo::branch::DeleteBranchError as E;
    match error {
        E::InvalidName(message) => AppError::bad_request(message),
        E::NotFound => AppError::not_found("branch not found"),
        E::Archived => AppError::forbidden("repository is archived"),
        E::DefaultBranch => AppError::conflict_because(
            "DEFAULT_BRANCH",
            false,
            "the default branch cannot be deleted",
            serde_json::json!({}),
            "change the repository's default branch first",
        ),
        E::Protected(pattern) => AppError::conflict_because(
            "BRANCH_PROTECTED",
            false,
            "a branch protection rule covers this branch",
            serde_json::json!({ "rule": pattern }),
            "remove or relax the branch protection rule first",
        ),
        E::OpenPullRequests(prs) => AppError::conflict_because(
            "OPEN_PULL_REQUESTS",
            false,
            "open pull requests still use this branch",
            serde_json::json!({
                "pull_requests": prs
                    .iter()
                    .map(|(repo_id, number)| serde_json::json!({ "repo_id": repo_id, "number": number }))
                    .collect::<Vec<_>>(),
            }),
            "merge or close those pull requests, then delete the branch",
        ),
        E::RefAdvanced { current, expected } => AppError::conflict_because(
            "REF_ADVANCED",
            true,
            "the branch moved; it is no longer at the expected commit",
            serde_json::json!({ "current_sha": current, "expected_sha": expected }),
            "re-read the branch, check the new commits, and retry with expected_sha set to current_sha",
        ),
        E::Other(error) => AppError::from(rg_core::error::CoreError::from(error)),
    }
}

/// Delete a branch.
/// DELETE /api/v1/repos/:owner/:name/branches/*branch
///
/// Refuses the default branch, a branch covered by a protection rule, and a
/// branch an open pull request uses. Merged and closed pull requests keep
/// `refs/pull/<n>/head`, so they survive the branch. A token limited to some
/// branches may delete only branches inside its limit.
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/branches/{branch}",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("branch" = String, Path, description = "branch name (may contain slashes)"),
        DeleteBranchQuery,
    ),
    responses(
        (status = 200, description = "Deleted (or, with dry_run, what would be deleted)", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "No such branch", body = serde_json::Value),
        (status = 409, description = "Refused: default or protected branch, open pull requests, or the branch moved", body = serde_json::Value),
    ),
)]
pub async fn delete_branch(
    State(state): State<AppState>,
    Path((owner, repo, branch)): Path<(String, String, String)>,
    headers: HeaderMap,
    Query(params): Query<DeleteBranchQuery>,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }
    let (repo_model, user) =
        match resolve_and_check_write_access(&state, &headers, &owner, &repo).await {
            Ok(r) => r,
            Err(e) => return e.into_response(),
        };
    // The same branch limit as a file commit: a token limited to some branches
    // may only delete branches inside its limit.
    if let Some(claims) = extract_claims(&headers, &state.jwt_secret) {
        if let Err(e) =
            crate::api::auth::ensure_token_may_write_branch(&state.db, &claims, &branch).await
        {
            return e.into_response();
        }
    }
    let repo_path = match existing_repo_path(&state, &owner, &repo) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let dry_run = dry_run_requested(&headers, params.dry_run);

    let report = match rg_core::repo::branch::delete_branch(
        &state.db,
        &repo_model,
        &repo_path,
        &branch,
        params.expected_sha.as_deref(),
        dry_run,
    )
    .await
    {
        Ok(report) => report,
        Err(e) => return delete_branch_error(e).into_response(),
    };

    if report.dry_run {
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "dry_run": true,
                "would_delete": { "branch": report.branch, "sha": report.sha },
            })),
        )
            .into_response();
    }

    crate::api::audit::record_write(
        &state.db,
        user.id,
        "repo.branch_delete",
        "repo",
        Some(repo_model.id),
        &format!("{owner}/{repo}"),
        &headers,
        serde_json::json!({ "branch": report.branch, "sha": report.sha }),
    )
    .await;
    if let Err(error) =
        rg_core::webhook::service::trigger_branch_deleted(&state.db, repo_model.id, &report.branch)
            .await
    {
        tracing::warn!(%error, "branch.deleted webhook failed");
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "deleted": true,
            "branch": report.branch,
            "sha": report.sha,
        })),
    )
        .into_response()
}

/// List tags.
/// GET /api/v1/repos/:owner/:name/tags
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/tags",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_tags(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // H-01: Auth check for private repos
    let _repo = match resolve_and_check_access(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let repo_path = match existing_repo_path(&state, &owner, &repo) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };

    match run_blocking(move || list_tag_names(&repo_path)).await {
        Ok(tags) => (StatusCode::OK, Json(tags)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── Git CLI helpers ───────────────────────────────────────────────────

/// Caps how many repository reads run on the blocking pool at once. The pool
/// itself allows hundreds of threads, so without this bound a burst of
/// anonymous log or blame requests on a public repo could run that many
/// history walks in parallel. Excess requests wait here, off the workers.
fn git_read_permits() -> &'static Arc<Semaphore> {
    static PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    PERMITS.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
        Arc::new(Semaphore::new(cpus * 2))
    })
}

/// Run a synchronous gix helper on the blocking pool. Object reads, history
/// walks and the GPG subprocess behind signature checks would otherwise stall
/// a tokio worker, and with it every request scheduled on that worker.
///
/// The permit moves into the task: if the client disconnects, the handler
/// future is dropped but the work keeps running, and it must keep its slot.
async fn run_git_read<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> CoreResult<T> {
    let permit = git_read_permits()
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| CoreError::internal(format!("git read limiter closed: {e}")))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(|e| CoreError::internal(format!("blocking git task failed: {e}")))
}

/// [`run_git_read`] for helpers that already return a `CoreResult`.
pub(crate) async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> CoreResult<T> + Send + 'static,
) -> CoreResult<T> {
    run_git_read(f).await?
}

/// Open the bare repository; failure here is a server-side storage fault.
pub(crate) fn open_repo(repo_path: &std::path::Path) -> CoreResult<gix::Repository> {
    gix::open(repo_path)
        .map_err(|e| CoreError::internal(format!("failed to open repository {repo_path:?}: {e}")))
}

/// Resolve a caller-supplied ref to the commit it names.
///
/// `refs/...` is looked up verbatim, a full 40/64-hex object ID exactly, and a
/// plain name as a branch first, then a tag. A name that exists as both a
/// branch and a tag pointing at different commits is refused instead of
/// silently picking one; clients disambiguate with `refs/heads/...` or
/// `refs/tags/...`. Anything else (HEAD, expressions, short ids) falls back to
/// Git revision parsing, so existing callers keep working.
fn resolve_browse_ref_commit(repo: &gix::Repository, requested: &str) -> CoreResult<gix::ObjectId> {
    let raw = requested.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(CoreError::not_found("ref not found"));
    }
    if raw.starts_with("refs/") {
        return find_ref_commit(repo, raw)?
            .ok_or_else(|| CoreError::not_found(format!("ref '{raw}' not found")));
    }
    if (raw.len() == 40 || raw.len() == 64) && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        if let Ok(id) = gix::ObjectId::from_hex(raw.as_bytes()) {
            if let Ok(commit) = repo.find_commit(id) {
                return Ok(commit.id);
            }
            return Err(CoreError::not_found(format!("commit '{raw}' not found")));
        }
    }
    let branch = find_ref_commit(repo, &format!("refs/heads/{raw}"))?;
    let tag = find_ref_commit(repo, &format!("refs/tags/{raw}"))?;
    match (branch, tag) {
        (Some(branch), Some(tag)) if branch != tag => Err(CoreError::invalid_input(format!(
            "ref '{raw}' is ambiguous: both a branch and a tag exist; \
             pass refs/heads/{raw} or refs/tags/{raw}"
        ))),
        (Some(id), _) | (None, Some(id)) => Ok(id),
        (None, None) => {
            let revision = format!("{raw}^{{commit}}");
            repo.rev_parse_single(revision.as_str())
                .map(|id| id.detach())
                .map_err(|error| {
                    tracing::debug!(error = %error, git_ref = raw, "ref did not resolve");
                    CoreError::not_found(format!("ref '{raw}' not found"))
                })
        }
    }
}

fn find_ref_commit(repo: &gix::Repository, full_name: &str) -> CoreResult<Option<gix::ObjectId>> {
    let Ok(name) = gix::refs::FullName::try_from(full_name) else {
        return Ok(None);
    };
    let Some(mut reference) = repo
        .try_find_reference(name.as_ref())
        .map_err(|error| CoreError::internal(format!("failed to read reference: {error}")))?
    else {
        return Ok(None);
    };
    let commit = reference.peel_to_commit().map_err(|_| {
        CoreError::invalid_input(format!("ref '{full_name}' does not point to a commit"))
    })?;
    Ok(Some(commit.id))
}

fn commit_tree_id(repo: &gix::Repository, commit_id: gix::ObjectId) -> CoreResult<gix::ObjectId> {
    let commit = repo
        .find_commit(commit_id)
        .map_err(|error| CoreError::internal(format!("failed to find commit: {error}")))?;
    let decoded = commit
        .decode()
        .map_err(|error| CoreError::internal(format!("failed to decode commit: {error}")))?;
    Ok(decoded.tree())
}

/// Walk `path` from the commit tree without letting Git revision syntax
/// interpret it, so names containing spaces, `:`, `^`, `~`, `{` or non-ASCII
/// characters resolve to the actual tree entry. Returns the object ID and
/// whether the final entry is a tree.
fn lookup_path(
    repo: &gix::Repository,
    commit_id: gix::ObjectId,
    path: &str,
) -> CoreResult<(gix::ObjectId, bool)> {
    if path.is_empty() {
        return Err(CoreError::not_found("path not found"));
    }
    let components: Vec<&str> = path.split('/').collect();
    if components
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return Err(CoreError::not_found(format!("path '{path}' not found")));
    }
    let mut current_tree = commit_tree_id(repo, commit_id)?;
    for (index, component) in components.iter().enumerate() {
        let tree = repo
            .find_tree(current_tree)
            .map_err(|error| CoreError::internal(format!("failed to get tree: {error}")))?;
        let entry = tree
            .iter()
            .filter_map(|entry| entry.ok())
            .find(|entry| entry.filename() == *component)
            .ok_or_else(|| CoreError::not_found(format!("path '{path}' not found")))?;
        let is_tree = entry.mode().is_tree();
        if index + 1 == components.len() {
            return Ok((entry.oid().to_owned(), is_tree));
        }
        if !is_tree {
            return Err(CoreError::not_found(format!("path '{path}' not found")));
        }
        current_tree = entry.oid().to_owned();
    }
    unreachable!("path has at least one component")
}

fn list_tree_entries(
    repo_path: &std::path::Path,
    git_ref: &str,
    sub_path: &str,
) -> CoreResult<Vec<TreeEntry>> {
    let repo = open_repo(repo_path)?;
    let commit_id = resolve_browse_ref_commit(&repo, git_ref)?;

    let tree_id = if sub_path.is_empty() {
        commit_tree_id(&repo, commit_id)?
    } else {
        let (entry_id, is_tree) = lookup_path(&repo, commit_id, sub_path)?;
        if !is_tree {
            return Err(CoreError::not_found(format!("path not found: {sub_path}")));
        }
        entry_id
    };
    let tree = repo
        .find_tree(tree_id)
        .map_err(|error| CoreError::internal(format!("failed to get tree: {error}")))?;

    let mut entries = Vec::new();
    for entry in tree.iter() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let oid = entry.oid();
        let name = entry.filename().to_string();
        let kind = if entry.mode().is_tree() {
            "tree".to_string()
        } else {
            "blob".to_string()
        };
        let size = if kind == "blob" {
            blob_size(&repo, oid.to_owned()).ok()
        } else {
            None
        };
        let full_path = if sub_path.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", sub_path, name)
        };
        entries.push(TreeEntry {
            name,
            path: full_path,
            kind,
            size,
            sha: Some(oid.to_string()),
        });
    }
    Ok(entries)
}

fn blob_size(repo: &gix::Repository, oid: gix::ObjectId) -> CoreResult<i64> {
    let object = repo
        .find_object(oid)
        .map_err(|error| CoreError::internal(format!("object not found: {error}")))?;
    let blob = object
        .try_into_blob()
        .map_err(|error| CoreError::internal(format!("not a blob: {error}")))?;
    Ok(blob.data.len() as i64)
}

fn base64_encode(data: &[u8]) -> String {
    use std::fmt::Write;
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len() * 4 / 3 + 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        let _ = write!(
            out,
            "{}",
            ALPHABET[((triple >> 18) & 0x3F) as usize] as char
        );
        let _ = write!(
            out,
            "{}",
            ALPHABET[((triple >> 12) & 0x3F) as usize] as char
        );
        if chunk.len() > 1 {
            let _ = write!(out, "{}", ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            let _ = write!(out, "{}", ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn get_blob_content(
    repo_path: &std::path::Path,
    git_ref: &str,
    path: &str,
) -> CoreResult<BlobContent> {
    let repo = open_repo(repo_path)?;
    let commit_id = resolve_browse_ref_commit(&repo, git_ref)?;
    let (object_id, is_tree) = lookup_path(&repo, commit_id, path)?;
    if is_tree {
        return Err(CoreError::not_found(format!("path '{path}' is not a file")));
    }

    let object = repo
        .find_object(object_id)
        .map_err(|error| CoreError::internal(format!("failed to find object: {error}")))?;
    let blob = object
        .try_into_blob()
        .map_err(|_| CoreError::not_found(format!("path '{path}' is not a file")))?;

    let data = blob.data.as_slice();
    let size = data.len() as i64;

    // Binary means NUL bytes or bytes that are not valid UTF-8: lossy UTF-8
    // would silently replace bytes and no longer match the Git blob.
    let is_binary = data.contains(&0) || std::str::from_utf8(data).is_err();
    let (content, encoding) = if is_binary {
        (base64_encode(data), "base64".to_string())
    } else {
        (
            String::from_utf8(data.to_vec())
                .map_err(|error| CoreError::internal(format!("invalid utf-8 blob: {error}")))?,
            "utf-8".to_string(),
        )
    };

    Ok(BlobContent {
        path: path.to_string(),
        sha: object_id.to_string(),
        commit_sha: Some(commit_id.to_string()),
        size,
        content,
        encoding,
        is_binary,
        truncated: false,
    })
}

fn resolve_commit_id(repo: &gix::Repository, git_ref: &str) -> Option<gix::ObjectId> {
    let revision = format!("{git_ref}^{{commit}}");
    repo.rev_parse_single(revision.as_str())
        .ok()
        .map(|id| id.detach())
}

fn get_commit_log(
    repo_path: &std::path::Path,
    git_ref: &str,
    path: &str,
    offset: usize,
    limit: usize,
) -> CoreResult<CommitLog> {
    let repo = open_repo(repo_path)?;
    let Some(head_id) = resolve_commit_id(&repo, git_ref) else {
        return Ok(CommitLog::default()); // Unborn branch or unknown revision
    };
    let mut log = CommitLog {
        commit_sha: Some(head_id.to_string()),
        ..CommitLog::default()
    };
    if limit == 0 {
        return Ok(log);
    }

    let path = path.trim_matches('/');

    // Read one extra matching commit so an exact page boundary doesn't link to an empty page.
    let ids: Vec<gix::ObjectId> = if path.is_empty() {
        let Ok(walk) = repo.rev_walk([head_id]).all() else {
            return Ok(log);
        };
        walk.filter_map(|info| info.ok().map(|i| i.id))
            .skip(offset)
            .take(limit + 1)
            .collect()
    } else {
        match rg_git::history::commits_touching_path_page(
            repo_path,
            log.commit_sha.as_deref().unwrap_or(git_ref),
            path,
            offset,
            limit + 1,
        ) {
            Ok(ids) => ids,
            Err(_) => return Ok(log),
        }
    };

    log.has_more = ids.len() > limit;
    for commit_id in ids.into_iter().take(limit) {
        let Ok(object) = repo.find_object(commit_id) else {
            continue;
        };
        let Ok(commit) = object.try_into_commit() else {
            continue;
        };

        log.commits.push(commit_entry(&commit));
    }

    Ok(log)
}

pub(super) fn commit_entry(commit: &gix::Commit<'_>) -> CommitEntry {
    let message = commit.message_raw().unwrap_or_default().to_string();
    let author = commit.author().unwrap_or_default();
    // Signature time is "timestamp offset", e.g. "1700000000 +0000".
    let timestamp = author
        .time
        .split_whitespace()
        .next()
        .unwrap_or("0")
        .parse::<i64>()
        .unwrap_or(0);
    let author_date = chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default();
    CommitEntry {
        sha: commit.id.to_string(),
        parents: commit
            .parent_ids()
            .map(|parent| parent.detach().to_string())
            .collect(),
        author_name: String::from_utf8_lossy(author.name).into_owned(),
        author_email: String::from_utf8_lossy(author.email).into_owned(),
        author_date,
        message: message.lines().next().unwrap_or_default().to_owned(),
        gpg_signature: None,
    }
}

fn list_branch_names(repo_path: &std::path::Path) -> CoreResult<Vec<String>> {
    let repo = open_repo(repo_path)?;

    let references = repo.references().context("failed to read references")?;
    let branches: Vec<String> = references
        .all()
        .context("failed to list references")?
        .filter_map(|r| r.ok())
        .filter_map(|r| {
            let name = r.name().as_bstr();
            // Filter to only local branches (refs/heads/)
            if name.starts_with(b"refs/heads/") {
                let stripped = &name["refs/heads/".len()..];
                Some(String::from_utf8_lossy(stripped).to_string())
            } else {
                None
            }
        })
        .collect();

    Ok(branches)
}

fn list_tag_names(repo_path: &std::path::Path) -> CoreResult<Vec<String>> {
    let repo = open_repo(repo_path)?;

    let references = repo.references().context("failed to read references")?;
    let tags: Vec<String> = references
        .all()
        .context("failed to list references")?
        .filter_map(|r| r.ok())
        .filter_map(|r| {
            let name = r.name().as_bstr();
            // Filter to only tags (refs/tags/)
            if name.starts_with(b"refs/tags/") {
                let stripped = &name["refs/tags/".len()..];
                Some(String::from_utf8_lossy(stripped).to_string())
            } else {
                None
            }
        })
        .collect();

    Ok(tags)
}

/// GET /api/v1/repos/:owner/:name/commits/:sha/signature
/// Get GPG signature verification status for a commit.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/commits/{sha}/signature",
    tag = "Repository Content",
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
pub async fn get_commit_signature(
    State(state): State<AppState>,
    Path((owner, repo, sha)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // H-01: Auth check for private repos
    let _repo = match resolve_and_check_access(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let repo_path = match existing_repo_path(&state, &owner, &repo) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };

    // Validate SHA format
    if sha.len() < 7 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return AppError::bad_request("invalid commit SHA format").into_response();
    }

    match run_blocking(move || verify_commit_signature(&repo_path, &sha)).await {
        Ok(sig) => (StatusCode::OK, Json(sig)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Verify a commit's GPG signature using `git log --show-signature`.
fn verify_commit_signature(repo_path: &std::path::Path, sha: &str) -> CoreResult<GpgSignature> {
    let repo = open_repo(repo_path)?;

    // Resolve the commit SHA using gix
    let commit_id = match repo.rev_parse_single(sha) {
        Ok(id) => id,
        Err(_) => return Err(CoreError::not_found(format!("commit {sha} not found"))),
    };

    let full_sha = commit_id.to_string();

    // Read commit object to check for gpgsig header via gix extra_headers()
    // A full-length hex SHA resolves without an existence check, so a missing
    // object surfaces here: that is "commit not found", not a server fault.
    let commit_object = match repo.find_object(commit_id) {
        Ok(object) => object,
        // gix 0.90 replaced the per-operation error enums
        // (`object::find::existing::Error::NotFound`) with the classified
        // `gix::Error`; "object missing" is now a class check.
        Err(e) if e.is_not_found() => {
            return Err(CoreError::not_found(format!("commit {sha} not found")));
        }
        Err(e) => return Err(CoreError::internal(format!("failed to read object: {e}"))),
    };
    let commit = commit_object
        .try_into_commit()
        .map_err(|_| CoreError::not_found(format!("{sha} is not a commit")))?;

    // Use gix decode() + extra_headers() to check for gpgsig (replaces git cat-file commit)
    let has_gpgsig = commit
        .decode()
        .map_err(|e| CoreError::internal(format!("failed to decode commit: {e}")))?
        .extra_headers()
        .find("gpgsig")
        .is_some();

    if !has_gpgsig {
        return Ok(GpgSignature {
            verified: false,
            signer_key: None,
            signer_name: None,
            signer_email: None,
            status: "no_signature".to_string(),
        });
    }

    // gix-native verification: shells out to the configured GPG program via
    // gix's `command` feature (same mechanism as `git log --show-signature`),
    // and returns the parsed status plus signer identity.
    let outcome = rg_git::ops::verify_commit_details_with_repo(&repo, &full_sha);
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::warn!(error = %e, sha = %full_sha, "signature verification failed");
            return Ok(GpgSignature {
                verified: false,
                signer_key: None,
                signer_name: None,
                signer_email: None,
                status: "verification_failed".to_string(),
            });
        }
    };
    let Some(outcome) = outcome else {
        return Ok(GpgSignature {
            verified: false,
            signer_key: None,
            signer_name: None,
            signer_email: None,
            status: "no_signature".to_string(),
        });
    };

    // Signer identity: the GPG user ID ("Name <email>") or SSH principal.
    let signer = outcome
        .signer
        .as_ref()
        .map(|signer| signer.to_string())
        .unwrap_or_default();
    let (signer_name, signer_email) = match (signer.find('<'), signer.rfind('>')) {
        (Some(start), Some(end)) if start < end => {
            let name = signer[..start].trim().to_string();
            let email = signer[start + 1..end].trim().to_string();
            (
                Some(name).filter(|s| !s.is_empty()),
                Some(email).filter(|s| !s.is_empty()),
            )
        }
        _ => (Some(signer.clone()).filter(|s| !s.is_empty()), None),
    };
    let signer_key = outcome
        .key
        .as_ref()
        .map(|key| key.to_string())
        .filter(|s| !s.is_empty());

    use gix::objs::signature::verify::Status;

    // Status mapping mirrors the previous `%G?` semantics (G/B/U/X/Y/R/E/N).
    let (verified, status): (bool, String) = match outcome.status {
        Status::Good => {
            if outcome.is_valid() {
                (true, "valid".to_string())
            } else {
                (false, "untrusted".to_string())
            }
        }
        Status::Bad => (false, "bad_signature".to_string()),
        Status::Error => (false, "expired".to_string()),
        Status::Expired => (false, "expired".to_string()),
        Status::ExpiredKey => (false, "expired_key".to_string()),
        Status::RevokedKey => (false, "revoked_key".to_string()),
        Status::Unknown => (false, "unknown".to_string()),
    };

    Ok(GpgSignature {
        verified,
        signer_key,
        signer_name,
        signer_email,
        status,
    })
}

// ── Write access helper ─────────────────────────────────────────────
/// Resolve a repo by owner/name and enforce write access.
/// Returns the repo model. User must have write permission (owner, collaborator with write/admin, or org member with write).
pub(crate) async fn resolve_and_check_write_access(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo: &str,
) -> Result<
    (
        rg_db::entities::repository::Model,
        rg_db::entities::user::Model,
    ),
    AppError,
> {
    let claims = extract_claims(headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;

    let user_id = claims
        .sub
        .parse::<i64>()
        .map_err(|_| AppError::unauthorized("invalid token subject".to_string()))?;

    if user_id <= 0 {
        return Err(AppError::unauthorized("invalid token"));
    }

    let repo_model = rg_core::repo::service::find_repo_by_owner_name(&state.db, owner, repo)
        .await?
        .ok_or_else(|| AppError::not_found("repository not found"))?;

    if !rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(user_id)).await? {
        return Err(AppError::forbidden("write access denied"));
    }

    let user = rg_db::ops::user_ops::find_by_id(&state.db, user_id)
        .await?
        .ok_or_else(|| AppError::unauthorized("invalid token"))?;

    Ok((repo_model, user))
}

// ── File creation/update/delete handlers ──────────────────────────

/// Whether the caller asked for a dry run: the `dry_run` field or the
/// `X-Dry-Run: 1` (or `true`) header.
pub(crate) fn dry_run_requested(headers: &HeaderMap, flag: Option<bool>) -> bool {
    flag.unwrap_or(false)
        || headers
            .get("x-dry-run")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| matches!(v.trim(), "1" | "true"))
}

/// Turn a file-commit failure into the REST error: a moved branch is a 409 with
/// `reason: REF_ADVANCED` and the current tip in `details`.
fn file_commit_error(error: rg_core::repo::service::FileCommitError) -> AppError {
    use rg_core::repo::service::FileCommitError as E;
    match error {
        E::RefAdvanced { current, expected } => AppError::conflict_because(
            "REF_ADVANCED",
            true,
            "the branch moved; it is no longer at the expected commit",
            serde_json::json!({ "current_sha": current, "expected_sha": expected }),
            "re-read the branch, check the new commits, and retry with expected_sha set to current_sha",
        ),
        E::Core(core) => AppError::from(core),
    }
}

/// A file commit made through the API moved `branch`; give it the same effects
/// as a push (pull-request heads, CI, webhooks, the event log). Skipped when the
/// new commit could not be resolved.
#[allow(clippy::too_many_arguments)]
pub(crate) fn announce_branch_move(
    ref_order: &mut rg_git::ref_updates::RefUpdateGuard,
    state: &AppState,
    owner: &str,
    repo: &str,
    repo_path: std::path::PathBuf,
    branch: &str,
    old_sha: Option<String>,
    new_sha: &str,
    pushed_by: i64,
) {
    if new_sha.is_empty() {
        return;
    }
    let update = rg_git::protocol::receive_pack::RefUpdate {
        old_sha: old_sha.unwrap_or_else(|| "0".repeat(40)),
        new_sha: new_sha.to_string(),
        refname: format!("refs/heads/{branch}"),
        status: "ok".to_string(),
        message: String::new(),
    };
    // The REST path audits secret scans itself (`scan_commit_content`), so no
    // push-side events are forwarded here.
    crate::spawn_post_push_hooks(
        ref_order,
        state,
        (owner, repo),
        repo_path,
        vec![update],
        Some(pushed_by),
        Vec::new(),
    );
}

/// The body of a dry-run answer: what the real call would do.
fn file_commit_dry_run_body(
    report: &rg_core::repo::service::FileCommitReport,
    operation: &str,
    path: &str,
) -> serde_json::Value {
    serde_json::json!({
        "dry_run": true,
        "would": [
            {
                "effect": "ref_update",
                "ref": format!("refs/heads/{}", report.branch),
                "old": report.tip_before,
                "creates_branch": report.tip_before.is_none(),
            },
            {
                "effect": "file",
                "operation": operation,
                "path": path,
                "blob_before": report.blob_before,
            },
        ],
        "not_evaluated": ["webhook", "ci_trigger", "notification"],
    })
}

/// Create or update a file in a repository.
/// POST /api/v1/repos/:owner/:name/contents/:path
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/contents/{*path}",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body = CreateOrUpdateFileRequest,
    responses(
        (status = 200, description = "Success", body = FileOperationResponse),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
        (status = 409, description = "Conflict (SHA mismatch)", body = serde_json::Value),
    ),
)]
pub async fn create_or_update_file(
    State(state): State<AppState>,
    Path((owner, repo, path)): Path<(String, String, String)>,
    headers: HeaderMap,
    Json(req): Json<CreateOrUpdateFileRequest>,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // Check write access
    let (repo_model, user) =
        match resolve_and_check_write_access(&state, &headers, &owner, &repo).await {
            Ok(r) => r,
            Err(e) => return e.into_response(),
        };

    let branch = req.branch.unwrap_or(repo_model.default_branch.clone());
    if let Some(claims) = extract_claims(&headers, &state.jwt_secret) {
        if let Err(e) =
            crate::api::auth::ensure_token_may_write_branch(&state.db, &claims, &branch).await
        {
            return e.into_response();
        }
    }

    let dry_run = dry_run_requested(&headers, req.dry_run);

    let (commit_name, commit_email) = rg_core::agent::commit_identity(&user);
    let repo_path = state.repo_root.join(format!("{owner}/{repo}.git"));
    let mut ref_order = rg_git::ref_updates::RefUpdateGuard::acquire(&repo_path).await;

    // Call business logic
    match rg_core::repo::service::create_or_update_file_with(
        &state.db,
        repo_model.id,
        &owner,
        &repo,
        &path,
        &req.content,
        &req.message,
        &branch,
        req.sha.as_deref(),
        &commit_name,
        &commit_email,
        &state.repo_root,
        Some(user.id),
        rg_core::repo::service::FileCommitOptions {
            expected_tip: req.expected_sha.as_deref(),
            dry_run,
        },
    )
    .await
    {
        Ok(report) if report.dry_run => (
            StatusCode::OK,
            Json(file_commit_dry_run_body(
                &report,
                if req.sha.is_some() {
                    "update"
                } else {
                    "create"
                },
                &path,
            )),
        )
            .into_response(),
        Ok(report) => {
            let new_sha = report.commit_sha.unwrap_or_default();
            announce_branch_move(
                &mut ref_order,
                &state,
                &owner,
                &repo,
                repo_path,
                &branch,
                report.tip_before.clone(),
                &new_sha,
                user.id,
            );
            drop(ref_order);
            crate::api::audit::record_write(
                &state.db,
                user.id,
                "repo.file_commit",
                "repo",
                Some(repo_model.id),
                &format!("{owner}/{repo}"),
                &headers,
                serde_json::json!({
                    "branch": branch,
                    "path": path,
                    "commit_sha": new_sha,
                    "before": report.tip_before,
                }),
            )
            .await;

            (
                StatusCode::OK,
                Json(FileOperationResponse {
                    success: true,
                    file_path: path,
                    commit_sha: new_sha,
                    message: "File created/updated successfully".to_string(),
                }),
            )
                .into_response()
        }
        Err(e) => {
            // Preserve semantic categories (Forbidden → 403, Conflict → 409,
            // NotFound → 404) instead of collapsing everything to 400, so
            // branch-protection rejections surface as 403.
            file_commit_error(e).into_response()
        }
    }
}

/// Delete a file from a repository.
/// DELETE /api/v1/repos/:owner/:name/contents/:path
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/contents/{*path}",
    tag = "Repository Content",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = FileOperationResponse),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Not found", body = serde_json::Value),
        (status = 409, description = "Conflict (SHA mismatch)", body = serde_json::Value),
    ),
)]
pub async fn delete_file(
    State(state): State<AppState>,
    Path((owner, repo, path)): Path<(String, String, String)>,
    headers: HeaderMap,
    Query(params): Query<DeleteFileQuery>,
) -> impl IntoResponse {
    if let Err(e) = validate_owner_repo(&owner, &repo) {
        return e.into_response();
    }

    // Check write access
    let (repo_model, user) =
        match resolve_and_check_write_access(&state, &headers, &owner, &repo).await {
            Ok(r) => r,
            Err(e) => return e.into_response(),
        };

    let branch = params.branch.unwrap_or(repo_model.default_branch.clone());
    if let Some(claims) = extract_claims(&headers, &state.jwt_secret) {
        if let Err(e) =
            crate::api::auth::ensure_token_may_write_branch(&state.db, &claims, &branch).await
        {
            return e.into_response();
        }
    }

    let dry_run = dry_run_requested(&headers, params.dry_run);

    let (commit_name, commit_email) = rg_core::agent::commit_identity(&user);
    let repo_path = state.repo_root.join(format!("{owner}/{repo}.git"));
    let mut ref_order = rg_git::ref_updates::RefUpdateGuard::acquire(&repo_path).await;

    // Call business logic
    match rg_core::repo::service::delete_file_with(
        &state.db,
        repo_model.id,
        &owner,
        &repo,
        &path,
        &params.message,
        &branch,
        &params.sha,
        &commit_name,
        &commit_email,
        &state.repo_root,
        Some(user.id),
        rg_core::repo::service::FileCommitOptions {
            expected_tip: params.expected_sha.as_deref(),
            dry_run,
        },
    )
    .await
    {
        Ok(report) if report.dry_run => (
            StatusCode::OK,
            Json(file_commit_dry_run_body(&report, "delete", &path)),
        )
            .into_response(),
        Ok(report) => {
            let new_sha = report.commit_sha.unwrap_or_default();
            announce_branch_move(
                &mut ref_order,
                &state,
                &owner,
                &repo,
                repo_path,
                &branch,
                report.tip_before.clone(),
                &new_sha,
                user.id,
            );
            drop(ref_order);
            crate::api::audit::record_write(
                &state.db,
                user.id,
                "repo.file_delete",
                "repo",
                Some(repo_model.id),
                &format!("{owner}/{repo}"),
                &headers,
                serde_json::json!({
                    "branch": branch,
                    "path": path,
                    "commit_sha": new_sha,
                    "before": report.tip_before,
                }),
            )
            .await;

            (
                StatusCode::OK,
                Json(FileOperationResponse {
                    success: true,
                    file_path: path,
                    commit_sha: new_sha,
                    message: "File deleted successfully".to_string(),
                }),
            )
                .into_response()
        }
        Err(e) => {
            // See `create_or_update_file`: keep the semantic status code so
            // branch-protection rejections are 403, not 400.
            file_commit_error(e).into_response()
        }
    }
}
