//! Deterministic release-notes generation for `release create
//! --generate-notes`.
//!
//! The range is `previous..target`: all commits reachable from the target that
//! are not reachable from the start point. The start point is the explicit
//! `--notes-start-tag` when given, otherwise the most recent published
//! (non-draft) release of the repository whose tag still resolves to a commit.
//! With no previous release (first version) every commit reachable from the
//! target is listed.
//!
//! Output is stable for a given repository state: commits are sorted by author
//! timestamp descending, then by full commit id ascending, and the header names
//! the start tag. No release, tag or branch is written here.

use std::collections::HashSet;
use std::path::Path;

use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};

use crate::error::{CoreContext, CoreError, CoreResult};
use rg_db::entities::release;

const MAX_LISTED_COMMITS: usize = 500;

/// Input for one notes-generation request.
#[derive(Debug, Clone)]
pub struct GenerateNotesRequest<'a> {
    pub repo_id: i64,
    pub repo_path: &'a Path,
    pub tag_name: &'a str,
    pub target_commitish: Option<&'a str>,
    pub default_branch: &'a str,
    pub previous_tag_name: Option<&'a str>,
}

/// Generated release notes plus the resolved start tag.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GeneratedNotes {
    pub tag_name: String,
    pub name: String,
    pub body: String,
    pub previous_tag_name: Option<String>,
    pub commit_count: usize,
}

#[derive(Debug)]
struct CommitRow {
    sha: String,
    summary: String,
    author: String,
    timestamp: i64,
}

/// Generate release notes. Reads the database for the previous release and the
/// repository for tags and history; never writes.
pub async fn generate_notes(
    db: &DatabaseConnection,
    request: GenerateNotesRequest<'_>,
) -> CoreResult<GeneratedNotes> {
    if request.tag_name.trim().is_empty() {
        return Err(CoreError::invalid_input("tag_name cannot be empty"));
    }
    if request.tag_name.chars().any(char::is_control) {
        return Err(CoreError::invalid_input(
            "tag_name contains control characters",
        ));
    }

    let previous_tag = match request.previous_tag_name {
        Some(explicit) => {
            if explicit.trim().is_empty() {
                return Err(CoreError::invalid_input("notes start tag cannot be empty"));
            }
            Some(explicit.to_string())
        }
        None => latest_published_release_tag(db, request.repo_id, request.tag_name).await?,
    };

    // Repository writes are blocking (gix object reads); keep them off the
    // async workers.
    let repo_path = request.repo_path.to_path_buf();
    let tag_name = request.tag_name.to_string();
    let default_branch = request.default_branch.to_string();
    let target = request
        .target_commitish
        .unwrap_or(request.default_branch)
        .to_string();
    let previous_for_git = previous_tag.clone();

    let (body, commit_count, resolved_previous) = tokio::task::spawn_blocking(move || {
        generate_in_repo(
            &repo_path,
            &target,
            &default_branch,
            previous_for_git.as_deref(),
        )
    })
    .await
    .map_err(|error| CoreError::internal(format!("release notes task failed: {error}")))??;

    let resolved_previous = if request.previous_tag_name.is_some() {
        resolved_previous
    } else {
        previous_tag.filter(|_| resolved_previous.is_some())
    };

    Ok(GeneratedNotes {
        tag_name: tag_name.clone(),
        name: tag_name,
        body,
        previous_tag_name: resolved_previous,
        commit_count,
    })
}

async fn latest_published_release_tag(
    db: &DatabaseConnection,
    repo_id: i64,
    new_tag: &str,
) -> CoreResult<Option<String>> {
    let releases = release::Entity::find()
        .filter(release::Column::RepoId.eq(repo_id))
        .filter(release::Column::IsDraft.eq(false))
        .order_by_desc(release::Column::CreatedAt)
        .order_by_desc(release::Column::Id)
        .all(db)
        .await
        .context("db: list releases for notes")?;
    Ok(releases
        .into_iter()
        .map(|row| row.tag_name)
        .find(|tag| tag != new_tag))
}

fn generate_in_repo(
    repo_path: &Path,
    target: &str,
    default_branch: &str,
    previous_tag: Option<&str>,
) -> CoreResult<(String, usize, Option<String>)> {
    let repo = gix::open(repo_path)
        .map_err(|error| CoreError::internal(format!("failed to open repository: {error}")))?;

    let target_id = resolve_target_commit(&repo, target, default_branch).ok_or_else(|| {
        CoreError::invalid_input(format!(
            "target commitish '{target}' does not resolve to a commit"
        ))
    })?;

    let previous_id =
        match previous_tag {
            Some(tag) => Some(resolve_tag_commit(&repo, tag).ok_or_else(|| {
                CoreError::NotFound(format!("tag '{tag}' not found in repository"))
            })?),
            None => None,
        };

    let mut walk = repo.rev_walk([target_id]);
    if let Some(hidden) = previous_id {
        walk = walk.with_hidden([hidden]);
    }
    let infos = walk
        .all()
        .map_err(|error| CoreError::internal(format!("failed to walk commits: {error}")))?;

    let mut commits = Vec::new();
    for info in infos {
        let info =
            info.map_err(|error| CoreError::internal(format!("failed to read commit: {error}")))?;
        let Ok(object) = repo.find_object(info.id) else {
            continue;
        };
        let Ok(commit) = object.try_into_commit() else {
            continue;
        };
        let sha = commit.id.to_string();
        let message = commit.message_raw().unwrap_or_default().to_string();
        let summary = message
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        let author = commit.author().unwrap_or_default();
        let author_name = String::from_utf8_lossy(author.name).trim().to_string();
        let timestamp = author
            .time
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        commits.push(CommitRow {
            sha,
            summary: if summary.is_empty() {
                "(no message)".to_string()
            } else {
                summary
            },
            author: author_name,
            timestamp,
        });
    }

    // Stable, reproducible order independent of walk implementation details.
    commits.sort_by(|left, right| {
        right
            .timestamp
            .cmp(&left.timestamp)
            .then_with(|| left.sha.cmp(&right.sha))
    });
    let mut seen = HashSet::new();
    commits.retain(|commit| seen.insert(commit.sha.clone()));

    let total = commits.len();
    let truncated = total > MAX_LISTED_COMMITS;
    let listed = if truncated {
        &commits[..MAX_LISTED_COMMITS]
    } else {
        &commits[..]
    };

    let previous_name = previous_tag.map(str::to_string);
    let mut body = String::new();
    match &previous_name {
        Some(tag) => {
            body.push_str(&format!("## Changes since {tag}\n\n"));
        }
        None => {
            body.push_str("## Changes\n\n");
        }
    }
    if listed.is_empty() {
        match &previous_name {
            Some(tag) => body.push_str(&format!("No changes since {tag}.")),
            None => body.push_str("No commits."),
        }
        return Ok((body, 0, previous_name));
    }
    for commit in listed {
        let short = &commit.sha[..commit.sha.len().min(7)];
        if commit.author.is_empty() {
            body.push_str(&format!("- {short} {}\n", commit.summary));
        } else {
            body.push_str(&format!(
                "- {short} {} ({})\n",
                commit.summary, commit.author
            ));
        }
    }
    if truncated {
        body.push_str(&format!(
            "- ... and {} more commits\n",
            total - MAX_LISTED_COMMITS
        ));
    }
    Ok((body.trim_end().to_string(), total, previous_name))
}

fn resolve_target_commit(
    repo: &gix::Repository,
    target: &str,
    default_branch: &str,
) -> Option<gix::ObjectId> {
    let target = target.trim();
    if target.is_empty() {
        return resolve_commit(repo, &format!("refs/heads/{default_branch}"));
    }
    if target.len() == 40 && target.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return resolve_commit(repo, &format!("{target}^{{commit}}"));
    }
    if target.starts_with("refs/") {
        return resolve_commit(repo, &format!("{target}^{{commit}}"));
    }
    resolve_commit(repo, &format!("refs/heads/{target}"))
        .or_else(|| resolve_commit(repo, &format!("refs/tags/{target}")))
        .or_else(|| resolve_commit(repo, &format!("{target}^{{commit}}")))
}

fn resolve_tag_commit(repo: &gix::Repository, tag: &str) -> Option<gix::ObjectId> {
    let full = format!("refs/tags/{tag}");
    resolve_commit(repo, &format!("{full}^{{commit}}"))
}

fn resolve_commit(repo: &gix::Repository, spec: &str) -> Option<gix::ObjectId> {
    repo.rev_parse_single(spec).ok().map(|id| id.detach())
}
