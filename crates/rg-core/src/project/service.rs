//! Project service: ownership, lifecycle, item writes and source visibility.
//!
//! Every read that returns items, counts or status statistics goes through
//! [`collect_visible_items`]. Visibility is evaluated on each request from the
//! current state — never cached at add time — and requires all of:
//!
//! 1. the source repository row still exists and is not soft-deleted;
//! 2. `repo::service::can_read_repo` allows the acting account to read it;
//! 3. a repository-limited PAT (passed in as `allow_repos`) lists the
//!    repository's *current* `owner/name`;
//! 4. the issue/PR still exists, belongs to the recorded `source_repo_id`, and
//!    (for issues) is not soft-deleted.
//!
//! Repository rename/transfer changes only the reported path; deletion, path
//! reuse (a new repository row with the same name), and revoked access hide
//! the item, its title and its contribution to every count.

use sea_orm::{ConnectionTrait, DatabaseBackend, QuerySelect};
use std::collections::HashMap;

use chrono::Utc;
use rg_db::entities::project::{ActiveModel as ProjectAM, Model as Project};
use rg_db::entities::project_item::ActiveModel as ItemAM;
use rg_db::entities::{issue, pull_request};
use rg_db::ops::{issue_ops, org_ops, project_ops, pull_request_ops, repo_ops, user_ops};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, TransactionTrait,
};

use super::{
    ItemFilter, ItemPage, ProjectError, ProjectResult, RepoRef, StatusCounts, VisibleItem,
    OBJECT_TYPES, PROJECT_CLOSED, PROJECT_OPEN, STATUSES,
};

const MAX_NAME_CHARS: usize = 200;
const MAX_DESCRIPTION_CHARS: usize = 5_000;
const MAX_NOTE_CHARS: usize = 10_000;

/// Canonicalize a status (or alias) to `todo`, `in_progress` or `done`.
pub fn normalize_status(value: &str) -> Option<String> {
    let key: String = value
        .trim()
        .chars()
        .map(|c| {
            if c == '-' || c == ' ' {
                '_'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    match key.as_str() {
        "todo" | "to_do" => Some("todo".into()),
        "in_progress" | "inprogress" => Some("in_progress".into()),
        "done" => Some("done".into()),
        _ => None,
    }
}

/// Canonicalize an object type (`issue` or `pr`).
pub fn normalize_object_type(value: &str) -> Option<String> {
    let key: String = value
        .trim()
        .chars()
        .map(|c| {
            if c == '-' || c == ' ' {
                '_'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    match key.as_str() {
        "issue" | "issues" => Some("issue".into()),
        "pr" | "prs" | "pull" | "pulls" | "pull_request" | "pull_requests" => Some("pr".into()),
        _ => None,
    }
}

/// Parse a project list `state` filter: `open`, `closed` or `all` (also the
/// omitted value).
pub fn parse_project_state_filter(value: Option<&str>) -> ProjectResult<Option<&'static str>> {
    match value.map(str::trim) {
        None | Some("") | Some("all") => Ok(None),
        Some("open") => Ok(Some(PROJECT_OPEN)),
        Some("closed") => Ok(Some(PROJECT_CLOSED)),
        Some(other) => Err(ProjectError::InvalidInput(format!(
            "invalid project state '{other}'; expected open, closed or all"
        ))),
    }
}

fn validate_name(name: &str) -> ProjectResult<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ProjectError::InvalidInput(
            "project name cannot be empty".into(),
        ));
    }
    if trimmed.chars().count() > MAX_NAME_CHARS {
        return Err(ProjectError::InvalidInput(format!(
            "project name must be at most {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_description(description: Option<&str>) -> ProjectResult<Option<String>> {
    match description {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(None),
        Some(text) => {
            if text.chars().count() > MAX_DESCRIPTION_CHARS {
                return Err(ProjectError::InvalidInput(format!(
                    "project description must be at most {MAX_DESCRIPTION_CHARS} characters"
                )));
            }
            Ok(Some(text.to_string()))
        }
    }
}

fn validate_note(note: Option<&str>) -> ProjectResult<Option<String>> {
    match note {
        None => Ok(None),
        Some(text) => {
            if text.chars().count() > MAX_NOTE_CHARS {
                return Err(ProjectError::InvalidInput(format!(
                    "item note must be at most {MAX_NOTE_CHARS} characters"
                )));
            }
            Ok(Some(text.to_string()))
        }
    }
}

// The preliminary read may be stale after resolving the source and checking
// visibility. Serialize the final state check and item write with close/reopen.
async fn begin_item_write(
    db: &DatabaseConnection,
    project: &Project,
) -> ProjectResult<DatabaseTransaction> {
    let tx = db.begin().await?;
    let current = project_ops::lock_project_for_item_write(&tx, project.id)
        .await?
        .filter(|row| row.owner_id == project.owner_id)
        .ok_or_else(|| ProjectError::NotFound("project not found".into()))?;
    if current.state != PROJECT_OPEN {
        return Err(ProjectError::ProjectClosed);
    }
    Ok(tx)
}

async fn require_owned_project(
    db: &DatabaseConnection,
    actor_id: i64,
    project_id: i64,
) -> ProjectResult<Project> {
    let project = project_ops::find_project_by_id(db, project_id)
        .await?
        .ok_or_else(|| ProjectError::NotFound("project not found".into()))?;
    if project.owner_id != actor_id {
        return Err(ProjectError::Forbidden("project access denied".into()));
    }
    Ok(project)
}

fn token_allows_repo(allow: Option<&[String]>, owner: &str, name: &str) -> bool {
    match allow {
        None => true,
        Some(list) => crate::auth::pat_scope::repo_in_allowlist(owner, name, list),
    }
}

/// Current `owner/name` of a repository, or `None` when its namespace row is
/// gone.
async fn repo_ref(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
) -> Option<RepoRef> {
    let owner = if let Some(org_id) = repo.org_id {
        org_ops::get_org(db, org_id).await.ok()??.name
    } else {
        user_ops::find_by_id(db, repo.owner_id)
            .await
            .ok()??
            .username
    };
    Some(RepoRef {
        id: repo.id,
        owner,
        name: repo.name.clone(),
    })
}

/// Resolve a source repository to its current path if `actor_id` may read it
/// right now (and the token's repository allow-list, when present, includes
/// that current path).
async fn visible_repo(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    repo_id: i64,
) -> ProjectResult<Option<RepoRef>> {
    let Some(repo) = repo_ops::find_by_id(db, repo_id).await? else {
        return Ok(None);
    };
    let Some(reference) = repo_ref(db, &repo).await else {
        return Ok(None);
    };
    if !token_allows_repo(allow, &reference.owner, &reference.name) {
        return Ok(None);
    }
    if !crate::repo::service::can_read_repo(db, &repo, Some(actor_id)).await? {
        return Ok(None);
    }
    Ok(Some(reference))
}

/// Load the live source objects for a set of items, keeping only items whose
/// repository is visible and whose object still exists in that repository.
async fn collect_visible_items(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    project_id: i64,
) -> ProjectResult<Vec<VisibleItem>> {
    let items = project_ops::list_items_by_project(db, project_id).await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let mut repos: HashMap<i64, Option<RepoRef>> = HashMap::new();
    for item in &items {
        if let std::collections::hash_map::Entry::Vacant(slot) = repos.entry(item.source_repo_id) {
            let resolved = visible_repo(db, actor_id, allow, item.source_repo_id).await?;
            slot.insert(resolved);
        }
    }

    let mut issue_ids: Vec<i64> = Vec::new();
    let mut pr_ids: Vec<i64> = Vec::new();
    for item in &items {
        if repos
            .get(&item.source_repo_id)
            .and_then(Option::as_ref)
            .is_none()
        {
            continue;
        }
        match item.object_type.as_str() {
            "issue" => issue_ids.push(item.object_id),
            "pr" => pr_ids.push(item.object_id),
            _ => {}
        }
    }
    issue_ids.sort_unstable();
    issue_ids.dedup();
    pr_ids.sort_unstable();
    pr_ids.dedup();

    let issues: HashMap<i64, issue::Model> = if issue_ids.is_empty() {
        HashMap::new()
    } else {
        issue::Entity::find()
            .filter(issue::Column::Id.is_in(issue_ids.iter().copied()))
            .all(db)
            .await?
            .into_iter()
            .map(|row| (row.id, row))
            .collect()
    };
    let pulls: HashMap<i64, pull_request::Model> = if pr_ids.is_empty() {
        HashMap::new()
    } else {
        pull_request::Entity::find()
            .filter(pull_request::Column::Id.is_in(pr_ids.iter().copied()))
            .all(db)
            .await?
            .into_iter()
            .map(|row| (row.id, row))
            .collect()
    };

    let mut visible = Vec::new();
    for item in items {
        let Some(Some(repo)) = repos.get(&item.source_repo_id) else {
            continue;
        };
        let (object_number, object_title, object_state) = match item.object_type.as_str() {
            "issue" => match issues.get(&item.object_id) {
                Some(issue)
                    if issue.repo_id == item.source_repo_id && issue.deleted_at.is_none() =>
                {
                    (issue.number, issue.title.clone(), issue.state.clone())
                }
                _ => continue,
            },
            "pr" => match pulls.get(&item.object_id) {
                Some(pull) if pull.repo_id == item.source_repo_id => {
                    (pull.number, pull.title.clone(), pull.state.clone())
                }
                _ => continue,
            },
            _ => continue,
        };
        visible.push(VisibleItem {
            item,
            repo: repo.clone(),
            object_number,
            object_title,
            object_state,
        });
    }
    Ok(visible)
}

fn count_statuses(items: &[VisibleItem]) -> StatusCounts {
    let mut counts = StatusCounts::default();
    for entry in items {
        match entry.item.status.as_str() {
            "todo" => counts.todo += 1,
            "in_progress" => counts.in_progress += 1,
            "done" => counts.done += 1,
            _ => {}
        }
    }
    counts
}

// ── Projects ─────────────────────────────────────────────────────────────

pub async fn create_project(
    db: &DatabaseConnection,
    owner_id: i64,
    name: &str,
    description: Option<&str>,
) -> ProjectResult<Project> {
    let name = validate_name(name)?;
    let description = validate_description(description)?;
    let now = Utc::now();
    let model = ProjectAM {
        owner_id: Set(owner_id),
        name: Set(name),
        description: Set(description),
        state: Set(PROJECT_OPEN.to_string()),
        version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    Ok(project_ops::create_project(db, model).await?)
}

pub async fn get_project(
    db: &DatabaseConnection,
    actor_id: i64,
    project_id: i64,
) -> ProjectResult<Project> {
    require_owned_project(db, actor_id, project_id).await
}

/// List the acting account's projects, newest first, with pagination applied
/// after the owner filter.
pub async fn list_projects(
    db: &DatabaseConnection,
    actor_id: i64,
    state: Option<&str>,
    offset: u64,
    limit: u64,
) -> ProjectResult<(Vec<Project>, u64)> {
    let all = project_ops::list_projects_by_owner(db, actor_id, state).await?;
    let total = all.len() as u64;
    let start = offset.min(total) as usize;
    let end = start.saturating_add(limit as usize).min(all.len());
    Ok((all[start..end].to_vec(), total))
}

/// Update a project's name and/or description under an optimistic version
/// check. Returns `VersionConflict { current_version }` when stale.
pub async fn update_project(
    db: &DatabaseConnection,
    actor_id: i64,
    project_id: i64,
    name: Option<&str>,
    description: Option<Option<&str>>,
    expected_version: i64,
) -> ProjectResult<Project> {
    let _ = require_owned_project(db, actor_id, project_id).await?;
    if name.is_none() && description.is_none() {
        return Err(ProjectError::InvalidInput(
            "specify a new name or description".into(),
        ));
    }
    let name = name.map(validate_name).transpose()?;
    let description = match description {
        Some(value) => Some(validate_description(value)?),
        None => None,
    };
    match project_ops::update_project_if_version(
        db,
        project_id,
        expected_version,
        name,
        description,
        None,
        Utc::now(),
    )
    .await?
    {
        Some(project) => Ok(project),
        None => version_conflict_project(db, project_id).await,
    }
}

/// Close (`close = true`) or reopen a project under an optimistic version check.
pub async fn set_project_state(
    db: &DatabaseConnection,
    actor_id: i64,
    project_id: i64,
    close: bool,
    expected_version: i64,
) -> ProjectResult<Project> {
    let _ = require_owned_project(db, actor_id, project_id).await?;
    let state = if close { PROJECT_CLOSED } else { PROJECT_OPEN };
    match project_ops::update_project_if_version(
        db,
        project_id,
        expected_version,
        None,
        None,
        Some(state.to_string()),
        Utc::now(),
    )
    .await?
    {
        Some(project) => Ok(project),
        None => version_conflict_project(db, project_id).await,
    }
}

async fn version_conflict_project<T>(db: &DatabaseConnection, project_id: i64) -> ProjectResult<T> {
    match project_ops::find_project_by_id(db, project_id).await? {
        Some(current) => Err(ProjectError::VersionConflict {
            current_version: current.version,
        }),
        None => Err(ProjectError::NotFound("project not found".into())),
    }
}

/// Visible item count and per-status counts for a project.
pub async fn project_stats(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    project_id: i64,
) -> ProjectResult<(u64, StatusCounts)> {
    let visible = collect_visible_items(db, actor_id, allow, project_id).await?;
    let counts = count_statuses(&visible);
    Ok((counts.total(), counts))
}

// ── Items ────────────────────────────────────────────────────────────────

/// List visible items of a project with filtering, pagination and status
/// statistics — all computed after source visibility filtering.
pub async fn list_items(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    project_id: i64,
    filter: &ItemFilter,
    offset: u64,
    limit: u64,
) -> ProjectResult<ItemPage> {
    let _ = require_owned_project(db, actor_id, project_id).await?;
    let visible = collect_visible_items(db, actor_id, allow, project_id).await?;
    let legacy_counts = count_statuses(&visible);
    let basic: Vec<VisibleItem> = visible
        .into_iter()
        .filter(|entry| {
            filter
                .status
                .as_deref()
                .is_none_or(|status| entry.item.status == status)
        })
        .filter(|entry| {
            filter
                .object_type
                .as_deref()
                .is_none_or(|kind| entry.item.object_type == kind)
        })
        .filter(|entry| match &filter.repo {
            None => true,
            Some((owner, name)) => entry.repo.owner == *owner && entry.repo.name == *name,
        })
        .collect();
    let advanced = filter.assignee.is_some()
        || filter.label.is_some()
        || filter.object_state.is_some()
        || filter.archived.is_some();
    let assignee = match filter.assignee.as_deref() {
        None => None,
        Some("@me") => Some(actor_id),
        Some(name) => match user_ops::find_by_username(db, name)
            .await
            .map_err(ProjectError::Internal)?
        {
            Some(user) => Some(user.id),
            None => {
                return Ok(ItemPage {
                    items: Vec::new(),
                    total: 0,
                    status_counts: StatusCounts::default(),
                })
            }
        },
    };
    let mut filtered = Vec::new();
    for entry in basic {
        if filter.archived.is_some_and(|v| entry.item.archived != v)
            || filter
                .object_state
                .as_ref()
                .is_some_and(|v| entry.object_state != *v)
        {
            continue;
        }
        if (assignee.is_some() || filter.label.is_some())
            && !super::filters::matches_source(db, &entry, assignee, filter.label.as_deref())
                .await?
        {
            continue;
        }
        filtered.push(entry);
    }
    let status_counts = if advanced {
        count_statuses(&filtered)
    } else {
        legacy_counts
    };
    let total = filtered.len() as u64;
    let start = offset.min(total) as usize;
    let end = start.saturating_add(limit as usize).min(filtered.len());
    Ok(ItemPage {
        items: filtered[start..end].to_vec(),
        total,
        status_counts,
    })
}

pub async fn get_item(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    project_id: i64,
    item_id: i64,
) -> ProjectResult<VisibleItem> {
    let _ = require_owned_project(db, actor_id, project_id).await?;
    let visible = collect_visible_items(db, actor_id, allow, project_id).await?;
    visible
        .into_iter()
        .find(|entry| entry.item.id == item_id)
        .ok_or_else(|| ProjectError::NotFound("project item not found".into()))
}

/// Add an issue or PR of `repo_owner/repo_name` to the project. The repository
/// and the source object must be visible to `actor_id` right now; a
/// repository-limited PAT must list the repository's current path.
#[allow(clippy::too_many_arguments)]
pub async fn add_item(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    project_id: i64,
    repo_owner: &str,
    repo_name: &str,
    object_type: &str,
    number: i64,
    expected_object_id: Option<i64>,
    status: Option<&str>,
    note: Option<&str>,
) -> ProjectResult<VisibleItem> {
    let project = require_owned_project(db, actor_id, project_id).await?;
    if project.state == PROJECT_CLOSED {
        return Err(ProjectError::ProjectClosed);
    }
    let object_type = normalize_object_type(object_type).ok_or_else(|| {
        ProjectError::InvalidInput(format!(
            "invalid item type '{object_type}'; expected one of: {}",
            OBJECT_TYPES.join(", ")
        ))
    })?;
    let status = match status {
        Some(raw) => normalize_status(raw).ok_or_else(|| {
            ProjectError::InvalidInput(format!(
                "invalid status '{raw}'; expected one of: {}",
                STATUSES.join(", ")
            ))
        })?,
        None => "todo".to_string(),
    };
    if number <= 0 {
        return Err(ProjectError::InvalidInput(
            "issue/PR number must be positive".into(),
        ));
    }
    let note = validate_note(note)?;

    let repo = crate::repo::service::find_repo_by_owner_name(db, repo_owner, repo_name)
        .await
        .map_err(|error| ProjectError::Internal(anyhow::anyhow!(error)))?
        .ok_or_else(|| ProjectError::NotFound("repository not found".into()))?;
    if !token_allows_repo(allow, repo_owner, repo_name)
        || !crate::repo::service::can_read_repo(db, &repo, Some(actor_id)).await?
    {
        return Err(ProjectError::Forbidden("access denied".into()));
    }
    let reference = RepoRef {
        id: repo.id,
        owner: repo_owner.to_string(),
        name: repo_name.to_string(),
    };

    let (object_id, object_number, object_title, object_state) = match object_type.as_str() {
        "issue" => {
            let issue = issue_ops::find_by_repo_and_number(db, repo.id, number)
                .await
                .map_err(crate::error::CoreError::from)?
                .filter(|issue| issue.deleted_at.is_none())
                .ok_or_else(|| {
                    ProjectError::NotFound(format!(
                        "issue #{number} not found in {repo_owner}/{repo_name}"
                    ))
                })?;
            (issue.id, issue.number, issue.title, issue.state)
        }
        "pr" => {
            let pull = pull_request_ops::find_by_repo_and_number(db, repo.id, number)
                .await?
                .ok_or_else(|| {
                    ProjectError::NotFound(format!(
                        "pull request #{number} not found in {repo_owner}/{repo_name}"
                    ))
                })?;
            (pull.id, pull.number, pull.title, pull.state)
        }
        _ => unreachable!("object type was validated"),
    };
    if expected_object_id.is_some_and(|expected| expected != object_id) {
        return Err(ProjectError::Conflict(
            "source object identity changed; no project item was added".into(),
        ));
    }

    let now = Utc::now();
    let model = ItemAM {
        project_id: Set(project_id),
        source_repo_id: Set(repo.id),
        object_type: Set(object_type.clone()),
        object_id: Set(object_id),
        status: Set(status.clone()),
        note: Set(note.clone()),
        archived: Set(false),
        version: Set(1),
        created_by: Set(actor_id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    let tx = begin_item_write(db, &project).await?;
    if object_type == "issue" {
        // A transfer can commit between the initial lookup and this write.
        // Lock its row until commit, or use the writer lock already held on SQLite.
        let mut query = issue::Entity::find_by_id(object_id)
            .filter(issue::Column::RepoId.eq(repo.id))
            .filter(issue::Column::Number.eq(number))
            .filter(issue::Column::DeletedAt.is_null());
        if tx.get_database_backend() != DatabaseBackend::Sqlite {
            query = query.lock_shared();
        }
        if query.one(&tx).await?.is_none() {
            return Err(ProjectError::NotFound(
                "issue moved or no longer visible".into(),
            ));
        }
    }
    let item = match project_ops::create_item(&tx, model).await {
        Ok(item) => item,
        Err(error) => {
            tx.rollback().await?;
            // The unique index is the arbiter under concurrency: a losing
            // insert finds the winner's row and reports the duplicate.
            if project_ops::find_item_by_source(db, project_id, repo.id, &object_type, object_id)
                .await?
                .is_some()
            {
                return Err(ProjectError::ItemAlreadyExists);
            }
            return Err(ProjectError::Internal(error));
        }
    };

    tx.commit().await?;
    Ok(VisibleItem {
        item,
        repo: reference,
        object_number,
        object_title,
        object_state,
    })
}

/// Edit an item's status and/or note under an optimistic version check.
#[allow(clippy::too_many_arguments)]
pub async fn update_item(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    project_id: i64,
    item_id: i64,
    status: Option<&str>,
    note: Option<Option<&str>>,
    archived: Option<bool>,
    expected_version: i64,
) -> ProjectResult<VisibleItem> {
    let project = require_owned_project(db, actor_id, project_id).await?;
    if project.state == PROJECT_CLOSED {
        return Err(ProjectError::ProjectClosed);
    }
    if status.is_none() && note.is_none() && archived.is_none() {
        return Err(ProjectError::InvalidInput(
            "specify status, note or archived".into(),
        ));
    }
    let status = match status {
        Some(raw) => Some(normalize_status(raw).ok_or_else(|| {
            ProjectError::InvalidInput(format!(
                "invalid status '{raw}'; expected one of: {}",
                STATUSES.join(", ")
            ))
        })?),
        None => None,
    };
    let note = match note {
        Some(value) => Some(validate_note(value)?),
        None => None,
    };

    // The item must belong to the project and its source must be visible now.
    let visible = collect_visible_items(db, actor_id, allow, project_id).await?;
    if !visible.iter().any(|entry| entry.item.id == item_id) {
        return Err(ProjectError::NotFound("project item not found".into()));
    }

    let tx = begin_item_write(db, &project).await?;
    match project_ops::update_item_if_version(
        &tx,
        item_id,
        expected_version,
        status,
        note,
        archived,
        Utc::now(),
    )
    .await?
    {
        Some(updated) => {
            tx.commit().await?;
            let entry = visible
                .into_iter()
                .find(|entry| entry.item.id == item_id)
                .expect("item was visible above");
            Ok(VisibleItem {
                item: updated,
                ..entry
            })
        }
        None => match project_ops::find_item_by_id(&tx, item_id).await? {
            Some(current) if current.project_id == project_id => {
                Err(ProjectError::VersionConflict {
                    current_version: current.version,
                })
            }
            _ => Err(ProjectError::NotFound("project item not found".into())),
        },
    }
}

/// Remove an item under an optimistic version check.
pub async fn remove_item(
    db: &DatabaseConnection,
    actor_id: i64,
    allow: Option<&[String]>,
    project_id: i64,
    item_id: i64,
    expected_version: i64,
) -> ProjectResult<()> {
    let project = require_owned_project(db, actor_id, project_id).await?;
    if project.state == PROJECT_CLOSED {
        return Err(ProjectError::ProjectClosed);
    }
    let visible = collect_visible_items(db, actor_id, allow, project_id).await?;
    if !visible.iter().any(|entry| entry.item.id == item_id) {
        return Err(ProjectError::NotFound("project item not found".into()));
    }
    let tx = begin_item_write(db, &project).await?;
    let removed = project_ops::delete_item_if_version(&tx, item_id, expected_version).await?;
    if removed > 0 {
        tx.commit().await?;
        return Ok(());
    }
    match project_ops::find_item_by_id(&tx, item_id).await? {
        Some(current) if current.project_id == project_id => Err(ProjectError::VersionConflict {
            current_version: current.version,
        }),
        _ => Err(ProjectError::NotFound("project item not found".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database};

    #[tokio::test]
    async fn an_item_write_that_observed_open_before_close_rechecks_under_lock() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared("CREATE TABLE projects (id INTEGER PRIMARY KEY, owner_id INTEGER, name TEXT, description TEXT, state TEXT, version INTEGER, created_at TEXT, updated_at TEXT)").await.unwrap();
        let now = Utc::now();
        let stale = project_ops::create_project(
            &db,
            ProjectAM {
                id: Set(1),
                owner_id: Set(7),
                name: Set("test".into()),
                state: Set(PROJECT_OPEN.into()),
                version: Set(1),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        db.execute_unprepared("UPDATE projects SET state='closed', version=2 WHERE id=1")
            .await
            .unwrap();
        assert!(matches!(
            begin_item_write(&db, &stale).await,
            Err(ProjectError::ProjectClosed)
        ));
        db.execute_unprepared("UPDATE projects SET state='open', version=3 WHERE id=1")
            .await
            .unwrap();
        begin_item_write(&db, &stale)
            .await
            .unwrap()
            .commit()
            .await
            .unwrap();
    }
}
