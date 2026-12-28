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

use sea_orm::{ConnectionTrait, DatabaseBackend, QuerySelect, QueryTrait};
use serde::Serialize;
use std::collections::HashMap;

use chrono::Utc;
use rg_db::entities::project::{ActiveModel as ProjectAM, Model as Project};
use rg_db::entities::project_item::ActiveModel as ItemAM;
use rg_db::entities::{issue, pull_request};
use rg_db::ops::{issue_ops, org_ops, project_ops, pull_request_ops, repo_ops, user_ops};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter,
};

use super::access::{self, Actor, Role};
use super::{
    ItemFilter, ItemPage, ProjectError, ProjectResult, RepoRef, StatusCounts, VisibleItem,
    OBJECT_TYPES, PROJECT_CLOSED, PROJECT_OPEN, STATUSES, VISIBILITY_ORGANIZATION,
    VISIBILITY_PRIVATE,
};

const MAX_NAME_CHARS: usize = 200;
const MAX_DESCRIPTION_CHARS: usize = 5_000;
const MAX_NOTE_CHARS: usize = 10_000;
const MAX_README_CHARS: usize = 16_000;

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

pub(super) fn validate_name(name: &str) -> ProjectResult<String> {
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

pub(super) fn validate_description(description: Option<&str>) -> ProjectResult<Option<String>> {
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

pub(super) fn validate_note(note: Option<&str>) -> ProjectResult<Option<String>> {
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

// Check access once before waiting, then authorize against the locked project.
pub(super) async fn begin_item_write(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<(DatabaseTransaction, Project)> {
    access::get(db, actor, project_id, Role::Editor).await?;
    let tx = access::begin(db).await?;
    let row = access::lock(&tx, actor, project_id, Role::Editor).await?;
    require_open(&row)?;
    Ok((tx, row))
}

pub(super) fn require_open(row: &Project) -> ProjectResult<()> {
    if row.state != PROJECT_OPEN {
        return Err(ProjectError::ProjectClosed);
    }
    Ok(())
}

pub(super) fn token_allows_repo(allow: Option<&[String]>, owner: &str, name: &str) -> bool {
    match allow {
        None => true,
        Some(list) => crate::auth::pat_scope::repo_in_allowlist(owner, name, list),
    }
}

/// Current `owner/name` of a repository, or `None` when its namespace row is
/// gone.
pub(super) async fn repo_ref<C: ConnectionTrait>(
    db: &C,
    repo: &rg_db::entities::repository::Model,
) -> Option<RepoRef> {
    let owner = if let Some(org_id) = repo.org_id {
        let org = org_ops::get_org(db, org_id).await.ok()??;
        if org.deleted_at.is_some() {
            return None;
        }
        org.name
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
async fn visible_repo<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    repo_id: i64,
) -> ProjectResult<Option<RepoRef>> {
    let Some(repo) = repo_ops::find_by_id(db, repo_id).await? else {
        return Ok(None);
    };
    let Some(reference) = repo_ref(db, &repo).await else {
        return Ok(None);
    };
    if !token_allows_repo(actor.allow_repos, &reference.owner, &reference.name) {
        return Ok(None);
    }
    if !crate::repo::service::project_repo_access(db, &repo, actor.id, false).await? {
        return Ok(None);
    }
    Ok(Some(reference))
}

/// Load the live source objects for a set of items, keeping only items whose
/// repository is visible and whose object still exists in that repository.
async fn collect_visible_items(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<Vec<VisibleItem>> {
    let items = project_ops::list_items_by_project(db, project_id).await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let mut repos: HashMap<i64, Option<RepoRef>> = HashMap::new();
    for item in &items {
        if let std::collections::hash_map::Entry::Vacant(slot) = repos.entry(item.source_repo_id) {
            let resolved = visible_repo(db, actor, item.source_repo_id).await?;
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
            .filter(
                issue::Column::RepoId.not_in_subquery(
                    rg_db::entities::repository_features::Entity::find()
                        .select_only()
                        .column(rg_db::entities::repository_features::Column::RepoId)
                        .filter(
                            rg_db::entities::repository_features::Column::IssuesEnabled.eq(false),
                        )
                        .into_query(),
                ),
            )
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

fn contains_folded(text: &str, lowercase_needle: &str) -> bool {
    text.to_lowercase().contains(lowercase_needle)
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
    actor: Actor<'_>,
    name: &str,
    description: Option<&str>,
) -> ProjectResult<Project> {
    let tx = access::begin(db).await?;
    let project = create_in_transaction(&tx, actor, name, description).await?;
    tx.commit().await?;
    Ok(project)
}

pub(super) async fn create_in_transaction(
    tx: &DatabaseTransaction,
    actor: Actor<'_>,
    name: &str,
    description: Option<&str>,
) -> ProjectResult<Project> {
    let name = validate_name(name)?;
    let description = validate_description(description)?;
    let owner_id = access::authorize_create(tx, actor).await?;
    let now = Utc::now();
    let model = ProjectAM {
        owner_id: Set(owner_id),
        organization_id: Set(actor.organization_id),
        name: Set(name),
        description: Set(description),
        state: Set(PROJECT_OPEN.to_string()),
        version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    Ok(project_ops::create_project(tx, model).await?)
}

pub async fn get_project(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<Project> {
    access::get(db, actor, project_id, Role::Viewer).await
}

/// List the acting account's projects, newest first, with pagination applied
/// after the owner filter.
pub async fn list_projects(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    state: Option<&str>,
    templates_only: bool,
    search: Option<&str>,
    offset: u64,
    limit: u64,
) -> ProjectResult<(Vec<Project>, u64)> {
    if let Some(id) = actor.organization_id {
        access::effective_org(db, id, actor).await?;
    }
    let candidates = project_ops::list_projects_by_owner(
        db,
        actor.id,
        actor.organization_id,
        state,
        templates_only,
    )
    .await?;
    let term = search.map(str::to_lowercase);
    let mut all = Vec::new();
    for project in candidates {
        if access::role_for(db, actor, &project).await?.is_some()
            && term.as_ref().is_none_or(|term| {
                contains_folded(&project.name, term)
                    || project
                        .description
                        .as_deref()
                        .is_some_and(|text| contains_folded(text, term))
            })
        {
            all.push(project);
        }
    }
    let total = all.len() as u64;
    let start = offset.min(total) as usize;
    let end = start.saturating_add(limit as usize).min(all.len());
    Ok((all[start..end].to_vec(), total))
}

/// Update a project's name and/or description under an optimistic version
/// check. Returns `VersionConflict { current_version }` when stale.
#[derive(Debug, Default)]
pub struct EditProject<'a> {
    pub name: Option<&'a str>,
    pub description: Option<Option<&'a str>>,
    pub readme: Option<Option<&'a str>>,
    pub visibility: Option<&'a str>,
}

pub async fn update_project(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    edit: EditProject<'_>,
    expected_version: i64,
) -> ProjectResult<Project> {
    access::get(db, actor, project_id, Role::Manager).await?;
    if edit.name.is_none()
        && edit.description.is_none()
        && edit.readme.is_none()
        && edit.visibility.is_none()
    {
        return Err(ProjectError::InvalidInput(
            "specify a name, description, README or visibility".into(),
        ));
    }
    if (edit.readme.is_some() || edit.visibility.is_some()) && actor.allow_repos.is_some() {
        return Err(ProjectError::Forbidden(
            "changing project README or visibility requires an unrestricted credential".into(),
        ));
    }
    let visibility = match edit.visibility {
        None => None,
        Some(VISIBILITY_PRIVATE) => Some(VISIBILITY_PRIVATE.to_string()),
        Some(VISIBILITY_ORGANIZATION) if actor.organization_id.is_some() => {
            Some(VISIBILITY_ORGANIZATION.to_string())
        }
        Some(VISIBILITY_ORGANIZATION) => {
            return Err(ProjectError::InvalidInput(
                "personal projects must be private".into(),
            ));
        }
        Some(_) => {
            return Err(ProjectError::InvalidInput(
                "visibility must be private or organization".into(),
            ));
        }
    };
    let readme = edit
        .readme
        .map(|value| {
            let value = value.filter(|text| !text.trim().is_empty());
            if value.is_some_and(|text| text.chars().count() > MAX_README_CHARS) {
                return Err(ProjectError::InvalidInput(format!(
                    "project README must be at most {MAX_README_CHARS} characters"
                )));
            }
            Ok(value.map(str::to_owned))
        })
        .transpose()?;
    let changes = project_ops::ProjectChanges {
        name: edit.name.map(validate_name).transpose()?,
        description: edit.description.map(validate_description).transpose()?,
        readme,
        visibility,
        ..Default::default()
    };
    let tx = access::begin(db).await?;
    if changes.name.is_some() {
        access::lock_namespace(&tx, actor).await?;
    }
    let current = access::lock(&tx, actor, project_id, Role::Manager).await?;
    access::check_version(expected_version, current.version)?;
    let updated = project_ops::update_project_if_version(
        &tx,
        project_id,
        expected_version,
        changes,
        Utc::now(),
    )
    .await?
    .ok_or_else(|| ProjectError::NotFound("project not found".into()))?;
    tx.commit().await?;
    Ok(updated)
}

/// Close (`close = true`) or reopen a project under an optimistic version check.
pub async fn set_project_state(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    close: bool,
    expected_version: i64,
) -> ProjectResult<Project> {
    access::get(db, actor, project_id, Role::Manager).await?;
    let state = if close { PROJECT_CLOSED } else { PROJECT_OPEN };
    let tx = access::begin(db).await?;
    let current = access::lock(&tx, actor, project_id, Role::Manager).await?;
    access::check_version(expected_version, current.version)?;
    let updated = project_ops::update_project_if_version(
        &tx,
        project_id,
        expected_version,
        project_ops::ProjectChanges {
            state: Some(state.to_string()),
            ..Default::default()
        },
        Utc::now(),
    )
    .await?
    .ok_or_else(|| ProjectError::NotFound("project not found".into()))?;
    tx.commit().await?;
    Ok(updated)
}

/// Visible item count and per-status counts for a project.
pub async fn project_stats(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<(u64, StatusCounts)> {
    access::get(db, actor, project_id, Role::Viewer).await?;
    let visible = collect_visible_items(db, actor, project_id).await?;
    let counts = count_statuses(&visible);
    Ok((counts.total(), counts))
}

// ── Items ────────────────────────────────────────────────────────────────

/// List visible items of a project with filtering, pagination and status
/// statistics — all computed after source visibility filtering.
pub async fn list_items(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    filter: &ItemFilter,
    offset: u64,
    limit: u64,
) -> ProjectResult<ItemPage> {
    access::get(db, actor, project_id, Role::Viewer).await?;
    let visible = collect_visible_items(db, actor, project_id).await?;
    let query = filter.query.as_ref();
    let prepared = if let Some(query) = query {
        Some(query.prepare(db, project_id, actor.id).await?)
    } else {
        None
    };
    let advanced = filter.matching_counts
        || query.is_some()
        || filter.assignee.is_some()
        || filter.label.is_some()
        || filter.object_state.is_some()
        || filter.archived.is_some()
        || filter.search.is_some();
    let legacy_counts = if advanced {
        StatusCounts::default()
    } else {
        count_statuses(&visible)
    };
    let basic: Vec<VisibleItem> = visible
        .into_iter()
        .filter(|entry| {
            filter
                .archived
                .is_none_or(|archived| entry.item.archived == archived)
                && query.is_none_or(|query| query.includes_archive(entry.item.archived))
        })
        .filter(|entry| {
            filter
                .status
                .as_ref()
                .is_none_or(|status| entry.item.status == *status)
                && filter
                    .object_type
                    .as_ref()
                    .is_none_or(|kind| entry.item.object_type == *kind)
                && filter
                    .object_state
                    .as_ref()
                    .is_none_or(|state| entry.object_state == *state)
        })
        .filter(|entry| match &filter.repo {
            None => true,
            Some((owner, name)) => entry.repo.owner == *owner && entry.repo.name == *name,
        })
        .collect();
    let assignee = if let Some(name) = &filter.assignee {
        match super::query::resolve_assignee(db, actor.id, name).await? {
            Some(id) => Some(id),
            None => {
                return Ok(ItemPage {
                    items: Vec::new(),
                    total: 0,
                    status_counts: StatusCounts::default(),
                });
            }
        }
    } else {
        None
    };
    let search = filter.search.as_deref().map(str::to_lowercase);
    let planning = if search.is_some() || query.is_some_and(|query| query.needs_planning()) {
        super::planning::for_visible_items(db, &basic).await?
    } else {
        HashMap::new()
    };
    let load_assignees = assignee.is_some() || query.is_some_and(|query| query.needs_assignees());
    let load_labels = filter.label.is_some() || query.is_some_and(|query| query.needs_labels());
    let mut filtered = Vec::new();
    for entry in basic {
        let source = if load_assignees || load_labels {
            let Some(source) =
                super::filters::load_source(db, &entry, load_assignees, load_labels).await?
            else {
                continue;
            };
            if assignee.is_some_and(|id| !source.assigned_to(id))
                || filter
                    .label
                    .as_deref()
                    .is_some_and(|label| !source.has_label(label))
            {
                continue;
            }
            Some(source)
        } else {
            None
        };
        let metadata = planning.get(&entry.item.id);
        if search
            .as_deref()
            .is_some_and(|needle| !super::query::search_matches(&entry, metadata, needle))
            || prepared
                .as_ref()
                .is_some_and(|query| !query.matches(&entry, metadata, source.as_ref()))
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
    actor: Actor<'_>,
    project_id: i64,
    item_id: i64,
) -> ProjectResult<VisibleItem> {
    access::get(db, actor, project_id, Role::Viewer).await?;
    let visible = collect_visible_items(db, actor, project_id).await?;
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
    actor: Actor<'_>,
    project_id: i64,
    repo_owner: &str,
    repo_name: &str,
    object_type: &str,
    number: i64,
    expected_object_id: Option<i64>,
    status: Option<&str>,
    note: Option<&str>,
) -> ProjectResult<VisibleItem> {
    let project = access::get(db, actor, project_id, Role::Editor).await?;
    require_open(&project)?;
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
    if visible_repo(db, actor, repo.id).await?.is_none() {
        return Err(ProjectError::Forbidden("access denied".into()));
    }

    let object_id = match object_type.as_str() {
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
            issue.id
        }
        "pr" => {
            let pull = pull_request_ops::find_by_repo_and_number(db, repo.id, number)
                .await?
                .ok_or_else(|| {
                    ProjectError::NotFound(format!(
                        "pull request #{number} not found in {repo_owner}/{repo_name}"
                    ))
                })?;
            pull.id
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
        created_by: Set(actor.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    let (tx, project) = begin_item_write(db, actor, project.id).await?;
    let (object_number, object_title, object_state) = match object_type.as_str() {
        "issue" => {
            if !crate::repo::features::get(&tx, repo.id)
                .await?
                .issues_enabled
            {
                return Err(ProjectError::NotFound(
                    "issue moved or no longer visible".into(),
                ));
            }
            let mut query = issue::Entity::find_by_id(object_id)
                .filter(issue::Column::RepoId.eq(repo.id))
                .filter(issue::Column::Number.eq(number))
                .filter(issue::Column::DeletedAt.is_null());
            if tx.get_database_backend() != DatabaseBackend::Sqlite {
                query = query.lock_shared();
            }
            let row = query
                .one(&tx)
                .await?
                .ok_or_else(|| ProjectError::NotFound("issue moved or no longer visible".into()))?;
            (row.number, row.title, row.state)
        }
        "pr" => {
            let mut query = pull_request::Entity::find_by_id(object_id)
                .filter(pull_request::Column::RepoId.eq(repo.id))
                .filter(pull_request::Column::Number.eq(number));
            if tx.get_database_backend() != DatabaseBackend::Sqlite {
                query = query.lock_shared();
            }
            let row = query.one(&tx).await?.ok_or_else(item_not_found)?;
            (row.number, row.title, row.state)
        }
        _ => unreachable!("object type was validated"),
    };
    access::current_token(&tx, actor).await?;
    access::require(&tx, actor, &project, Role::Editor).await?;
    let reference = visible_repo(&tx, actor, repo.id)
        .await?
        .ok_or_else(|| ProjectError::Forbidden("access denied".into()))?;
    let item = match project_ops::create_item(&tx, model).await {
        Ok(item) => item,
        Err(error) => {
            tx.rollback().await?;
            // The unique index is the arbiter under concurrency: a losing
            // insert finds the winner's row and reports the duplicate.
            if project_ops::find_item_by_identity(db, project_id, &object_type, object_id)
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
    actor: Actor<'_>,
    project_id: i64,
    item_id: i64,
    status: Option<&str>,
    note: Option<Option<&str>>,
    archived: Option<bool>,
    expected_version: i64,
) -> ProjectResult<VisibleItem> {
    let project = access::get(db, actor, project_id, Role::Editor).await?;
    require_open(&project)?;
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

    let (tx, current) = begin_item_write(db, actor, project.id).await?;
    let entry = visible_item_for_write(&tx, actor, &current, item_id).await?;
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
    actor: Actor<'_>,
    project_id: i64,
    item_id: i64,
    expected_version: i64,
) -> ProjectResult<()> {
    let project = access::get(db, actor, project_id, Role::Editor).await?;
    require_open(&project)?;
    let (tx, current) = begin_item_write(db, actor, project.id).await?;
    visible_item_for_write(&tx, actor, &current, item_id).await?;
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

fn item_not_found() -> ProjectError {
    ProjectError::NotFound("project item not found".into())
}

pub(super) async fn visible_item_for_write(
    tx: &DatabaseTransaction,
    actor: Actor<'_>,
    project: &Project,
    item_id: i64,
) -> ProjectResult<VisibleItem> {
    let candidate = project_ops::find_item_by_id(tx, item_id)
        .await?
        .filter(|item| item.project_id == project.id)
        .ok_or_else(item_not_found)?;
    let (object_number, object_title, object_state, source_repo_id) =
        match candidate.object_type.as_str() {
            "issue" => {
                let mut query = issue::Entity::find_by_id(candidate.object_id)
                    .filter(issue::Column::DeletedAt.is_null());
                if tx.get_database_backend() != DatabaseBackend::Sqlite {
                    query = query.lock_shared();
                }
                let row = query.one(tx).await?.ok_or_else(item_not_found)?;
                if !crate::repo::features::get(tx, row.repo_id)
                    .await?
                    .issues_enabled
                {
                    return Err(item_not_found());
                }
                (row.number, row.title, row.state, row.repo_id)
            }
            "pr" => {
                let mut query = pull_request::Entity::find_by_id(candidate.object_id);
                if tx.get_database_backend() != DatabaseBackend::Sqlite {
                    query = query.lock_shared();
                }
                let row = query.one(tx).await?.ok_or_else(item_not_found)?;
                (row.number, row.title, row.state, row.repo_id)
            }
            _ => return Err(item_not_found()),
        };
    let item = project_ops::find_item_by_id(tx, item_id)
        .await?
        .filter(|item| item.project_id == project.id && item.source_repo_id == source_repo_id)
        .ok_or_else(item_not_found)?;
    access::current_token(tx, actor).await?;
    access::require(tx, actor, project, Role::Editor).await?;
    let repo = visible_repo(tx, actor, source_repo_id)
        .await?
        .ok_or_else(item_not_found)?;
    Ok(VisibleItem {
        item,
        repo,
        object_number,
        object_title,
        object_state,
    })
}

#[derive(Debug, Serialize)]
pub struct ObjectLink {
    pub project_id: i64,
    pub project_name: String,
    pub project_state: String,
    pub item_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<i64>,
}

pub async fn object_links(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    kind: &str,
    object_id: i64,
) -> ProjectResult<Vec<ObjectLink>> {
    use rg_db::entities::project_item;
    let current_repo = match kind {
        "issue" => issue_ops::find_by_id(db, object_id)
            .await?
            .filter(|row| row.deleted_at.is_none())
            .map(|row| row.repo_id),
        "pr" => pull_request_ops::find_by_id(db, object_id)
            .await?
            .map(|row| row.repo_id),
        _ => {
            return Err(ProjectError::InvalidInput(
                "link source must be issue or pr".into(),
            ))
        }
    };
    if kind == "issue" {
        if let Some(repo_id) = current_repo {
            if !crate::repo::features::get(db, repo_id)
                .await?
                .issues_enabled
            {
                return Ok(Vec::new());
            }
        }
    }
    let Some(repo_id) = current_repo else {
        return Ok(Vec::new());
    };
    if visible_repo(db, actor, repo_id).await?.is_none() {
        return Ok(Vec::new());
    }
    let items = project_item::Entity::find()
        .filter(project_item::Column::ObjectType.eq(kind))
        .filter(project_item::Column::ObjectId.eq(object_id))
        .filter(project_item::Column::SourceRepoId.eq(repo_id))
        .all(db)
        .await?;
    let mut links = Vec::new();
    for item in items {
        let Some(project) = project_ops::find_project_by_id(db, item.project_id).await? else {
            continue;
        };
        let scoped = Actor {
            organization_id: project.organization_id,
            ..actor
        };
        if access::role_for(db, scoped, &project).await?.is_some() {
            links.push(ObjectLink {
                project_id: project.id,
                project_name: project.name,
                project_state: project.state,
                item_id: item.id,
                organization_id: project.organization_id,
            });
        }
    }
    links.sort_by_key(|link| std::cmp::Reverse(link.project_id));
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database};

    #[tokio::test]
    async fn an_item_write_that_observed_open_before_close_rechecks_under_lock() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE projects (
                id INTEGER PRIMARY KEY,
                owner_id INTEGER,
                organization_id INTEGER,
                name TEXT,
                description TEXT,
                readme TEXT,
                visibility TEXT NOT NULL DEFAULT 'private',
                state TEXT,
                version INTEGER,
                is_template BOOLEAN NOT NULL DEFAULT FALSE,
                deleted_at TEXT,
                created_at TEXT,
                updated_at TEXT
            )",
        )
        .await
        .unwrap();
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
        let actor = Actor {
            id: 7,
            organization_id: None,
            token_id: None,
            allow_repos: None,
        };
        assert!(matches!(
            begin_item_write(&db, actor, stale.id).await,
            Err(ProjectError::ProjectClosed)
        ));
        db.execute_unprepared("UPDATE projects SET state='open', version=3 WHERE id=1")
            .await
            .unwrap();
        begin_item_write(&db, actor, stale.id)
            .await
            .unwrap()
            .0
            .commit()
            .await
            .unwrap();
    }
}
