//! Commit search inside one repository.
//!
//! A repository's history is walked newest-first from one ref, each commit's
//! subject is matched against the query text, and the surviving commits are
//! filtered by author and date before paging. The walk is bounded by
//! [`MAX_WALK`]; when the bound cuts the history short the answer says so
//! instead of pretending the history ended.

use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, Utc};

use crate::error::{CoreError, CoreResult};
use crate::search::filters::{DateRange, Order, SortKey};
use crate::search::refinements::Refinements;

/// Most commits one request will walk before giving up.
pub const MAX_WALK: usize = 2_000;

/// One matching commit.
#[derive(Debug, Clone)]
pub struct CommitHit {
    pub sha: String,
    pub message: String,
    pub author: String,
    pub author_email: String,
    pub date: String,
    pub parents: Vec<String>,
    pub committer: Option<String>,
    pub committer_email: Option<String>,
    pub committer_date: Option<String>,
}

/// A commit search request, already validated by the caller.
#[derive(Debug, Clone)]
pub struct CommitQuery {
    /// Ref to walk from (a branch, tag or SHA).
    pub git_ref: String,
    /// Only commits that changed this path.
    pub path: Option<String>,
    /// Text matched against the commit subject, case-insensitively.
    pub text: String,
    /// Author username or name.
    pub author: Option<String>,
    /// Author-date range.
    pub created: Option<DateRange>,
    pub refinements: Refinements,
    /// Sort key: created (author date) or updated (also author date; commit
    /// history has no other monotonic timestamp).
    pub sort: Option<SortKey>,
    pub order: Order,
    pub limit: u64,
    pub offset: u64,
    /// Bound path-history traversal as well as the number of matches.
    pub max_examined: Option<usize>,
}

/// One page of the answer.
#[derive(Debug, Clone)]
pub struct CommitPage {
    pub git_ref: String,
    pub commit_sha: String,
    pub commits: Vec<CommitHit>,
    pub total: u64,
    pub truncated: bool,
}

/// Walk `query.git_ref` and return one page of matching commits.
pub fn search_commits(repo_path: &Path, query: &CommitQuery) -> CoreResult<CommitPage> {
    let repo = gix::open(repo_path).map_err(|error| {
        CoreError::internal(format!("failed to open repository {repo_path:?}: {error}"))
    })?;
    let commit_spec = format!("{}^{{commit}}", query.git_ref);
    let tip = repo
        .rev_parse_single(commit_spec.as_str())
        .map_err(|error| CoreError::not_found(format!("unknown ref '{}': {error}", query.git_ref)))?
        .detach();
    // The branch or tag can move while a path-filtered walk starts. Resolve
    // once and pass the immutable commit to the separate history helper.
    let tip_sha = tip.to_string();

    // A path filter walks history with git's simplification rules; the whole
    // walk stays in gix so it matches `git log -- <path>`.
    let (candidates, path_truncated): (Vec<gix::ObjectId>, bool) = match &query.path {
        Some(path) if !path.is_empty() => {
            if let Some(max_examined) = query.max_examined {
                rg_git::history::commits_touching_path_bounded(
                    repo_path,
                    &tip_sha,
                    path,
                    MAX_WALK,
                    max_examined,
                )
                .map_err(|error| CoreError::internal(error.to_string()))?
            } else {
                (
                    rg_git::history::commits_touching_path(repo_path, &tip_sha, path, MAX_WALK)
                        .map_err(|error| CoreError::internal(error.to_string()))?,
                    false,
                )
            }
        }
        _ => {
            let walk = repo
                .rev_walk([tip])
                .all()
                .map_err(|error| CoreError::internal(format!("failed to walk history: {error}")))?;
            (
                walk.take(MAX_WALK)
                    .filter_map(|info| info.ok().map(|info| info.id))
                    .collect(),
                false,
            )
        }
    };
    let truncated = path_truncated || candidates.len() >= MAX_WALK;

    let needle = query.text.trim().to_lowercase();
    let mut matches: Vec<(i64, CommitHit)> = Vec::new();
    for id in candidates {
        let Ok(object) = repo.find_object(id) else {
            continue;
        };
        let Ok(commit) = object.try_into_commit() else {
            continue;
        };
        let message = commit.message_raw().unwrap_or_default().to_string();
        let subject = message.lines().next().unwrap_or_default().to_string();
        if !needle.is_empty() && !subject.to_lowercase().contains(&needle) {
            continue;
        }

        let author = commit.author().ok();
        let author_name = author
            .as_ref()
            .map(|s| String::from_utf8_lossy(s.name).into_owned())
            .unwrap_or_default();
        let author_email = author
            .as_ref()
            .map(|s| String::from_utf8_lossy(s.email).into_owned())
            .unwrap_or_default();
        let author_time = author.and_then(|s| parse_time(s.time));
        let timestamp = author_time.map_or(0, |time| time.timestamp());
        let date = author_time
            .map(|time| time.to_rfc3339())
            .unwrap_or_default();
        let extra = &query.refinements;
        if extra
            .author_email
            .as_ref()
            .is_some_and(|email| !author_email.eq_ignore_ascii_case(email))
            || extra.author_date.as_ref().is_some_and(|range| {
                !author_time.is_some_and(|time| range.contains(time.date_naive()))
            })
        {
            continue;
        }
        let committer = commit.committer().ok();
        let committer_name = committer
            .as_ref()
            .map(|s| String::from_utf8_lossy(s.name).into_owned());
        let committer_email = committer
            .as_ref()
            .map(|s| String::from_utf8_lossy(s.email).into_owned());
        let committer_time = committer.and_then(|s| parse_time(s.time));
        if let Some(wanted) = &extra.committer {
            let wanted = wanted.to_lowercase();
            if !committer_name
                .iter()
                .chain(&committer_email)
                .any(|value| value.to_lowercase().contains(&wanted))
            {
                continue;
            }
        }
        if extra.committer_date.as_ref().is_some_and(|range| {
            !committer_time.is_some_and(|time| range.contains(time.date_naive()))
        }) {
            continue;
        }
        let parents: Vec<_> = commit
            .parent_ids()
            .map(|id| id.detach().to_string())
            .collect();
        if extra
            .parent
            .as_ref()
            .is_some_and(|parent| !parents.contains(parent))
            || extra
                .merge
                .is_some_and(|merge| merge != (parents.len() >= 2))
        {
            continue;
        }
        if let Some(author_filter) = &query.author {
            let wanted = author_filter.to_lowercase();
            let matches_author = author_name.to_lowercase().contains(&wanted)
                || author_email.to_lowercase().contains(&wanted);
            if !matches_author {
                continue;
            }
        }
        if let Some(range) = &query.created {
            let stamp = DateTime::<Utc>::from_timestamp(timestamp, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default();
            if let Some(from) = &range.from {
                if stamp < *from {
                    continue;
                }
            }
            if let Some(to) = &range.to {
                if stamp > *to {
                    continue;
                }
            }
        }

        matches.push((
            timestamp,
            CommitHit {
                sha: commit.id.to_string(),
                message: subject,
                author: author_name,
                author_email,
                date,
                parents,
                committer: committer_name,
                committer_email,
                committer_date: committer_time.map(|time| time.to_rfc3339()),
            },
        ));
    }

    // Bounded searches must select the same prefix as the cross-repository
    // merge. Git traversal order can differ from author time, and the SHA
    // tie-breaker stays ascending in both directions.
    let ascending = query.order == Order::Asc;
    let sort_by_date = matches!(query.sort, Some(SortKey::Created) | Some(SortKey::Updated));
    if query.max_examined.is_some() {
        matches.sort_by(|a, b| {
            let by_date = if ascending {
                a.0.cmp(&b.0)
            } else {
                b.0.cmp(&a.0)
            };
            by_date.then_with(|| a.1.sha.cmp(&b.1.sha))
        });
    } else if sort_by_date || ascending {
        matches.sort_by(|a, b| {
            let order = a.0.cmp(&b.0).then_with(|| a.1.sha.cmp(&b.1.sha));
            if ascending {
                order
            } else {
                order.reverse()
            }
        });
    }

    let total = matches.len() as u64;
    let commits = matches
        .into_iter()
        .skip(query.offset as usize)
        .take(query.limit as usize)
        .map(|(_, hit)| hit)
        .collect();

    Ok(CommitPage {
        git_ref: query.git_ref.clone(),
        commit_sha: tip.to_string(),
        commits,
        total,
        truncated,
    })
}

/// Resolve a ref to the commit it points at, for callers that need the SHA
/// before walking.
pub fn resolve_ref(repo_path: &Path, git_ref: &str) -> CoreResult<String> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {}", repo_path.display()))
        .map_err(|error| CoreError::internal(error.to_string()))?;
    repo.rev_parse_single(git_ref)
        .map(|id| id.detach().to_string())
        .map_err(|error| CoreError::not_found(format!("unknown ref '{git_ref}': {error}")))
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(raw.split_whitespace().next()?.parse().ok()?, 0)
}
