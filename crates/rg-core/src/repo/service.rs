//! Repository service — business logic for repo creation and access control.

use crate::error::{CoreContext, CoreError, CoreResult};
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, QueryFilter, TransactionTrait,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Mutex;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use rg_db::{
    entities::repository::ActiveModel as RepoActiveModel,
    ops::{repo_ops, user_ops},
};

use super::templates;

/// Options for repository creation (aligned with Gitea's CreateRepoOption).
#[derive(Debug, Clone)]
pub struct CreateRepoOptions {
    pub owner_id: i64,
    pub name: String,
    pub description: Option<String>,
    /// Repository topics, stored as a JSON array string.
    pub topics: Option<String>,
    /// Project homepage / site URL.
    pub site: Option<String>,
    pub is_private: bool,
    pub org_id: Option<i64>,
    /// Default branch name (default: "main")
    pub default_branch: Option<String>,
    /// Whether to auto-initialize the repo with initial files
    pub auto_init: bool,
    /// Comma-separated .gitignore template keys, e.g. "rust,python".
    pub gitignores: Option<String>,
    /// LICENSE template key (e.g., "mit", "apache-2.0")
    pub license: Option<String>,
    /// Repository to copy into the new one. Takes precedence over `auto_init`:
    /// a template already carries the files.
    pub template_repo_id: Option<i64>,
    /// README template key (e.g., "default")
    pub readme: Option<String>,
    /// Default issue label set (e.g., "default", "scrum", "none")
    pub issue_labels: Option<String>,
    /// Owner's display name for license substitution
    pub owner_display_name: String,
    /// Git author name used for auto-initialization commits.
    pub git_author_name: Option<String>,
    /// Git author email used for auto-initialization commits.
    pub git_author_email: Option<String>,
}

// ── Permission cache (30s TTL) ──────────────────────────────────────────
//
// ARCHITECTURAL LIMITATION (B-013):
//   1. The 30s TTL means that a permission revocation (e.g. collaborator
//      removal, org membership change) can take up to 30 seconds to take
//      effect for entries still in cache. The invalidate_perm_cache_* helpers
//      provide immediate invalidation for *known* mutation paths, but any
//      revocation that bypasses those helpers (direct DB edits, external
//      admin tools) will be subject to the full TTL window.
//   2. The cache is process-local (OnceLock<RwLock<HashMap>>). In a
//      multi-instance deployment each server maintains its own cache, so
//      invalidation on one instance does not propagate to others. A revocation
//      performed on instance A may still allow access on instance B for up to
//      30s until B's local TTL expires.
//
//   Mitigation for (2): set `IRONFORGE_DISABLE_PERM_CACHE=1` on every instance.
//   Reads then bypass the cache entirely (nothing populates or reads it), so
//   authorization is always decided from the database and no stale entry can
//   exist — invalidation still takes the global write lock, it just has nothing
//   to purge. Trades throughput for correctness until a shared cache or a pub/sub invalidation bus replaces it.

const PERM_CACHE_TTL: Duration = Duration::from_secs(30);

/// Whether the process-local permission cache is disabled.
///
/// Read once on first use. Set `IRONFORGE_DISABLE_PERM_CACHE=1` in
/// multi-instance deployments so a revocation on one instance cannot be
/// masked by another instance's stale cache.
fn perm_cache_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        matches!(
            std::env::var("IRONFORGE_DISABLE_PERM_CACHE").as_deref(),
            Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes")
        )
    })
}

/// Permission cache key: (repo_id, actor_id, for_write).
/// for_write=false → read check, for_write=true → write check.
type PermKey = (i64, Option<i64>, bool);
type PermEntry = (bool, Instant);

static PERM_CACHE: OnceLock<RwLock<HashMap<PermKey, PermEntry>>> = OnceLock::new();

fn perm_cache() -> &'static RwLock<HashMap<PermKey, PermEntry>> {
    PERM_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn check_perm_cache(repo_id: i64, actor_id: Option<i64>, for_write: bool) -> Option<bool> {
    if perm_cache_disabled() {
        return None;
    }
    let cache = perm_cache().read().unwrap_or_else(|e| e.into_inner());
    cache
        .get(&(repo_id, actor_id, for_write))
        .filter(|(_, ts)| ts.elapsed() < PERM_CACHE_TTL)
        .map(|(v, _)| *v)
}

fn set_perm_cache(repo_id: i64, actor_id: Option<i64>, for_write: bool, value: bool) {
    if perm_cache_disabled() {
        return;
    }
    let mut cache = perm_cache().write().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, (_, ts)| ts.elapsed() < PERM_CACHE_TTL);
    cache.insert((repo_id, actor_id, for_write), (value, Instant::now()));
}

/// Invalidate cached read+write permission for a specific user on a repo.
///
/// Call after a collaborator is added/updated/removed so that granted or
/// revoked access takes effect immediately instead of after the 30s TTL.
pub fn invalidate_perm_cache_user(repo_id: i64, user_id: i64) {
    let mut cache = perm_cache().write().unwrap_or_else(|e| e.into_inner());
    cache.remove(&(repo_id, Some(user_id), false));
    cache.remove(&(repo_id, Some(user_id), true));
}

/// Invalidate every cached permission entry for a repo (e.g. owner transfer
/// or deletion, which changes who can read/write).
pub fn invalidate_perm_cache_repo(repo_id: i64) {
    perm_cache()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(rid, _, _), _| *rid != repo_id);
}

/// Clear the entire permission cache. Used for org/team membership changes
/// that can affect access across many repositories at once.
pub fn invalidate_perm_cache_all() {
    perm_cache()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Resolve an "owner" string to either a user ID or an org ID.
/// Returns (owner_id, org_id, owner_name_for_path).
/// - If owner is a username: returns (user_id, None, username)
/// - If owner is an org name: returns (org_owner_id, Some(org_id), org_name)
async fn resolve_owner(
    db: &DatabaseConnection,
    owner: &str,
) -> CoreResult<(i64, Option<i64>, String)> {
    // Try user first
    if let Some(user) = user_ops::find_by_username(db, owner).await? {
        return Ok((user.id, None, user.username.clone()));
    }

    // Try organization
    if let Some(org) = rg_db::ops::org_ops::get_org_by_name(db, owner).await? {
        return Ok((org.owner_id, Some(org.id), org.name.clone()));
    }

    Err(CoreError::not_found(format!(
        "owner '{}' not found (neither user nor organization)",
        owner
    )))
}

/// Find a repository by owner name (user or org) and repo name.
pub async fn find_repo_by_owner_name(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
) -> CoreResult<Option<rg_db::entities::repository::Model>> {
    find_repo_by_owner_name_on(db, owner, repo_name).await
}

/// Resolve repository identity in an existing database transaction.
pub async fn find_repo_by_owner_name_on<C: ConnectionTrait>(
    db: &C,
    owner: &str,
    repo_name: &str,
) -> CoreResult<Option<rg_db::entities::repository::Model>> {
    // Try as user
    if let Some(user) = user_ops::find_by_username(db, owner).await? {
        return Ok(repo_ops::find_by_owner_and_name(db, user.id, repo_name).await?);
    }

    // Try as organization
    if let Some(org) = rg_db::ops::org_ops::get_org_by_name(db, owner).await? {
        return Ok(repo_ops::find_by_org_and_name(db, org.id, repo_name).await?);
    }

    Ok(None)
}

/// Check whether `actor_id` (None = anonymous) can read the given repo.
/// Use this when you already have the repo model to avoid duplicate queries.
/// Takes into account: public repos, private repos (owner + collaborators + org members).
///
/// NOTE: read access is organization-wide — every member of the owning org can
/// read its private repositories. Team `permission = 'read'` therefore has no
/// effect, and team→repository mappings restrict **write** only (see
/// [`can_write_repo`]). Narrowing reads to teams would be a separate,
/// deliberate change to the read model.
pub async fn can_read_repo(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    if !repo.is_private {
        return Ok(true);
    }

    // Check permission cache (30s TTL) to avoid repeated DB queries
    if let Some(cached) = check_perm_cache(repo.id, actor_id, false) {
        return Ok(cached);
    }

    let result = read_grant(db, repo, actor_id).await?;
    let (result, cacheable) = apply_owner_cap(db, repo, actor_id, result, false).await?;

    if cacheable {
        set_perm_cache(repo.id, actor_id, false, result);
    }
    Ok(result)
}

/// Revalidate grants at the CI dispatch boundary without the permission cache.
pub(crate) async fn ci_dispatch_access(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    actor: i64,
    write: bool,
) -> CoreResult<bool> {
    let actor = Some(actor);
    let grant = if write {
        !repo.archived && write_grant(db, repo, actor).await?
    } else {
        !repo.is_private || read_grant(db, repo, actor).await?
    };
    Ok(apply_owner_cap(db, repo, actor, grant, write).await?.0)
}

async fn read_grant<C: ConnectionTrait>(
    db: &C,
    repo: &rg_db::entities::repository::Model,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    let result = match actor_id {
        Some(id) => {
            if id == repo.owner_id {
                true
            } else {
                let perm =
                    rg_db::ops::repo_collaborator_ops::get_permission(db, repo.id, id).await?;
                if perm.is_some() {
                    true
                } else if let Some(org_id) = repo.org_id {
                    rg_db::ops::org_ops::is_org_member(db, org_id, id).await?
                } else {
                    false
                }
            }
        }
        None => false,
    };
    Ok(result)
}

async fn write_grant<C: ConnectionTrait>(
    db: &C,
    repo: &rg_db::entities::repository::Model,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    let result = match actor_id {
        Some(id) => {
            if id == repo.owner_id {
                true
            } else {
                let perm =
                    rg_db::ops::repo_collaborator_ops::get_permission(db, repo.id, id).await?;
                let can_write_collab = matches!(perm.as_deref(), Some("write") | Some("admin"));
                if can_write_collab {
                    true
                } else if let Some(org_id) = repo.org_id {
                    if let Some(member) =
                        rg_db::ops::org_ops::find_org_member(db, org_id, id).await?
                    {
                        if member.role == "owner" || member.role == "admin" {
                            true
                        } else {
                            // A write team only grants access to the repos it is
                            // mapped to; a team with no mapping keeps the
                            // historical org-wide behaviour.
                            rg_db::ops::org_ops::is_member_of_write_team_for_repo(
                                db, org_id, id, repo.id,
                            )
                            .await?
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        }
        None => false,
    };
    Ok(result)
}

/// Evaluate source access in a project transaction without using the permission cache.
pub(crate) async fn project_repo_access<C: ConnectionTrait>(
    db: &C,
    repo: &rg_db::entities::repository::Model,
    actor_id: i64,
    write: bool,
) -> CoreResult<bool> {
    if write && repo.archived {
        return Ok(false);
    }
    let owner = match crate::agent::owner_cap(db, actor_id).await? {
        crate::agent::OwnerCap::None => None,
        crate::agent::OwnerCap::Owner(id) => Some(id),
        crate::agent::OwnerCap::Denied => return Ok(false),
    };
    for user in std::iter::once(actor_id).chain(owner) {
        if repo.is_private && !read_grant(db, repo, Some(user)).await? {
            return Ok(false);
        }
        if write && !write_grant(db, repo, Some(user)).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Check the current read grant when an operation crosses a repository boundary.
pub async fn require_current_read<C: ConnectionTrait>(
    db: &C,
    repo: &rg_db::entities::repository::Model,
    actor: i64,
) -> CoreResult<()> {
    if project_repo_access(db, repo, actor, false).await? {
        return Ok(());
    }
    Err(CoreError::forbidden("repository read access denied"))
}

/// Verify the current write grant without consulting or populating the process
/// cache, including the agent's owner cap and repository archive state.
pub async fn require_current_write<C: ConnectionTrait>(
    db: &C,
    repo: &rg_db::entities::repository::Model,
    actor: i64,
) -> CoreResult<()> {
    if project_repo_access(db, repo, actor, true).await? {
        return Ok(());
    }
    Err(CoreError::forbidden("repository write access denied"))
}

/// Recheck access after acquiring repository and object locks. Never use or
/// populate the process cache with a transaction snapshot. The caller needs
/// read access even when the discussion is unlocked or the actor is its author.
/// Returns the current write grant for author and discussion-lock checks.
pub(crate) async fn discussion_access(
    tx: &sea_orm::DatabaseTransaction,
    repo_id: i64,
    actor_id: i64,
) -> CoreResult<bool> {
    use rg_db::entities::repository;
    let repo = repository::Entity::find_by_id(repo_id)
        .one(tx)
        .await?
        .filter(|repo| repo.deleted_at.is_none())
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    if repo.archived {
        return Err(CoreError::forbidden("repository is archived"));
    }
    let owner = match crate::agent::owner_cap(tx, actor_id).await? {
        crate::agent::OwnerCap::None => None,
        crate::agent::OwnerCap::Denied => {
            return Err(CoreError::forbidden("account access denied"));
        }
        crate::agent::OwnerCap::Owner(id) => Some(id),
    };
    let mut writer = true;
    for id in std::iter::once(actor_id).chain(owner) {
        if repo.is_private && !read_grant(tx, &repo, Some(id)).await? {
            return Err(CoreError::forbidden("read access required"));
        }
        writer = writer && write_grant(tx, &repo, Some(id)).await?;
    }
    Ok(writer)
}

/// Apply the owner cap to an actor whose own grant has just been computed.
///
/// A person is not capped. An agent may do what it was granted **and** its
/// owner can currently do; with no usable owner it can do nothing.
///
/// Returns `(allowed, cacheable)`. An agent's "yes" is never cached: the owner's
/// half is looked up on every call (through the owner's own cache entry), so
/// taking a repository away from the owner takes it away from the agent exactly
/// as fast as from the owner — the existing invalidation calls name the owner,
/// not the agent.
async fn apply_owner_cap(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    actor_id: Option<i64>,
    own_grant: bool,
    for_write: bool,
) -> CoreResult<(bool, bool)> {
    let (Some(actor_id), true) = (actor_id, own_grant) else {
        return Ok((own_grant, true));
    };
    match crate::agent::owner_cap(db, actor_id).await? {
        crate::agent::OwnerCap::None => Ok((true, true)),
        crate::agent::OwnerCap::Denied => Ok((false, false)),
        crate::agent::OwnerCap::Owner(owner_id) => {
            // The owner is a person, so this does not recurse further.
            let owner_can = if for_write {
                Box::pin(can_write_repo(db, repo, Some(owner_id))).await?
            } else {
                Box::pin(can_read_repo(db, repo, Some(owner_id))).await?
            };
            Ok((owner_can, false))
        }
    }
}

/// Check whether `actor_id` (None = anonymous) can read `owner/repo`.
/// Takes into account: public repos, private repos (owner + collaborators + org members).
pub async fn can_read(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    let repo = find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| {
            CoreError::not_found(format!("repository '{}/{}' not found", owner, repo_name))
        })?;
    can_read_repo(db, &repo, actor_id).await
}

/// Check whether `actor_id` can write to the given repo.
/// Use this when you already have the repo model to avoid duplicate queries.
/// Owner always has write. Collaborators with "write" or "admin" can write.
/// Org owners/admins can write. Other org members need a write team, and that
/// team must be mapped to this repository (or have no mapping at all, which is
/// the historical org-wide behaviour).
pub async fn can_write_repo(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    // An archived repository is read-only for everyone, including its owner
    // and agents. Checked before the cache so archiving takes effect at once;
    // admin lifecycle actions (unarchive, rename, delete) do not use this gate.
    if repo.archived {
        return Ok(false);
    }
    write_permission_repo(db, repo, actor_id).await
}

/// The underlying write grant, ignoring the archive flag. Callers that need
/// to explain "archived" instead of "access denied" use this, so a stranger
/// still learns nothing more than a denial on a private repository.
pub async fn write_permission_repo(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    // Use a separate cache key prefix pattern: (repo_id, Some(user_id) or None)
    // We use the same cache key space as can_read_repo to reuse results.
    if let Some(cached) = check_perm_cache(repo.id, actor_id, true) {
        return Ok(cached);
    }

    let result = write_grant(db, repo, actor_id).await?;
    let (result, cacheable) = apply_owner_cap(db, repo, actor_id, result, true).await?;

    if cacheable {
        set_perm_cache(repo.id, actor_id, true, result);
    }
    Ok(result)
}

/// Check whether an actor may administer repository-scoped credentials and settings.
pub async fn can_admin_repo<C: sea_orm::ConnectionTrait>(
    db: &C,
    repo: &rg_db::entities::repository::Model,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    let Some(actor_id) = actor_id else {
        return Ok(false);
    };
    // An agent never administers a repository, whatever it was granted.
    if crate::agent::owner_cap(db, actor_id).await? != crate::agent::OwnerCap::None {
        return Ok(false);
    }
    if actor_id == repo.owner_id {
        return Ok(true);
    }
    if rg_db::ops::repo_collaborator_ops::get_permission(db, repo.id, actor_id)
        .await?
        .as_deref()
        == Some("admin")
    {
        return Ok(true);
    }
    let Some(org_id) = repo.org_id else {
        return Ok(false);
    };
    let Some(member) = rg_db::ops::org_ops::find_org_member(db, org_id, actor_id).await? else {
        return Ok(false);
    };
    if matches!(member.role.as_str(), "owner" | "admin") {
        return Ok(true);
    }
    Ok(rg_db::ops::org_ops::is_member_of_admin_team(db, org_id, actor_id).await?)
}

/// Check whether `actor_id` can write to `owner/repo`.
/// Owner always has write. Collaborators with "write" or "admin" can write.
/// Org admins/members with write team permission can write.
pub async fn can_write(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    let repo = find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| {
            CoreError::not_found(format!("repository '{}/{}' not found", owner, repo_name))
        })?;
    can_write_repo(db, &repo, actor_id).await
}

/// Create a new repository (bare git init + DB record).
/// If org_id is Some, the repo belongs to the organization.
///
/// Legacy signature — kept for internal callers that don't need template options.
pub async fn create_repo(
    db: &DatabaseConnection,
    owner_id: i64,
    name: &str,
    description: Option<&str>,
    is_private: bool,
    repo_root: &std::path::Path,
    org_id: Option<i64>,
) -> CoreResult<rg_db::entities::repository::Model> {
    create_repo_with_opts(
        db,
        CreateRepoOptions {
            template_repo_id: None,
            owner_id,
            name: name.to_string(),
            description: description.map(str::to_string),
            topics: None,
            site: None,
            is_private,
            org_id,
            default_branch: Some("main".to_string()),
            auto_init: false,
            gitignores: None,
            license: None,
            readme: None,
            issue_labels: None,
            owner_display_name: String::new(),
            git_author_name: None,
            git_author_email: None,
        },
        repo_root,
    )
    .await
}

/// Whether a live repository already uses `name` in the namespace a create is
/// about to write to.
///
/// A repository's namespace is its organization when it has one, otherwise its
/// owning user. `owner_id` of an organization repository is only the member who
/// created it, so checking `(owner_id, name)` for an org repo both missed
/// duplicates created by a different member and blocked a user from having a
/// personal repo and an org repo of the same name.
async fn repo_name_taken(
    db: &DatabaseConnection,
    owner_id: i64,
    org_id: Option<i64>,
    name: &str,
) -> CoreResult<bool> {
    let existing = match org_id {
        Some(org_id) => repo_ops::find_by_org_and_name(db, org_id, name).await?,
        None => repo_ops::find_by_owner_and_name(db, owner_id, name).await?,
    };
    Ok(existing.is_some())
}

/// Turn a failed repository write into the error the caller should see.
///
/// The name checks above run before the write, so two requests can both pass
/// them; the live-name unique index (a partial index on SQLite/PostgreSQL,
/// generated-column indexes on MySQL) then rejects the loser. That is the same
/// "already exists" answer the early check gives, not a server fault. Any other
/// database failure stays internal, with `context` saying what was being done.
fn name_conflict_or_internal(
    error: anyhow::Error,
    conflict_message: String,
    context: &str,
) -> CoreError {
    let lost_race = error
        .downcast_ref::<sea_orm::DbErr>()
        .and_then(|e| e.sql_err())
        .is_some_and(|e| matches!(e, sea_orm::SqlErr::UniqueConstraintViolation(_)));
    if lost_race {
        CoreError::conflict(conflict_message)
    } else {
        CoreError::internal(format!("{context}: {error:#}"))
    }
}

/// Create a new repository with full template/auto-init support.
/// Disk path of an existing repository, resolving its owner's name.
///
/// Repositories live at `{repo_root}/{owner_or_org}/{name}.git`; the prefix is
/// the owner's *current* name, so it has to be looked up rather than stored.
async fn repository_disk_path(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
    repo_root: &std::path::Path,
) -> CoreResult<std::path::PathBuf> {
    let prefix = if let Some(org_id) = repo.org_id {
        rg_db::ops::org_ops::get_org(db, org_id)
            .await?
            .ok_or_else(|| CoreError::not_found("repository owner organization not found"))?
            .name
    } else {
        rg_db::ops::user_ops::find_by_id(db, repo.owner_id)
            .await?
            .ok_or_else(|| CoreError::not_found("repository owner not found"))?
            .username
    };
    Ok(repo_root.join(format!("{}/{}.git", prefix, repo.name)))
}

pub async fn create_repo_with_opts(
    db: &DatabaseConnection,
    opts: CreateRepoOptions,
    repo_root: &std::path::Path,
) -> CoreResult<rg_db::entities::repository::Model> {
    let owner_id = opts.owner_id;
    let name = &opts.name;
    // Agents own nothing: a repository belongs to a person or an organization.
    crate::agent::ensure_human(db, owner_id).await?;

    // Validate repo name (prevents path traversal via repo name)
    crate::validate_repo_name(name)
        .with_context(|| format!("invalid repository name: {}", name))?;

    // Resolve and authorize the template before touching disk: a private
    // template the creator cannot read must not be copied, and a rejected
    // template must not leave an orphan bare repository behind.
    let template = match opts.template_repo_id {
        Some(template_id) => {
            let template = rg_db::ops::repo_ops::find_by_id(db, template_id)
                .await?
                .ok_or_else(|| CoreError::not_found("template repository not found"))?;
            if !template.is_template {
                // Being copyable is an explicit choice by the template's owner;
                // without the flag any repository would be silently readable
                // through this path.
                return Err(CoreError::invalid_input(
                    "the selected repository is not marked as a template",
                ));
            }
            if !can_read_repo(db, &template, Some(owner_id)).await? {
                return Err(CoreError::forbidden("cannot read template repository"));
            }
            Some(template)
        }
        None => None,
    };
    // A template keeps its default branch unless the caller chose one.
    let default_branch_owned = match (&opts.default_branch, &template) {
        (Some(branch), _) => branch.clone(),
        (None, Some(template)) => template.default_branch.clone(),
        (None, None) => "main".to_string(),
    };
    let default_branch = default_branch_owned.as_str();
    validate_branch_name(default_branch)?;
    // Reject unknown file-template keys instead of silently creating a repo
    // without the README/LICENSE/.gitignore the caller asked for.
    if template.is_none() && opts.auto_init {
        if let Some(gitignores) = opts.gitignores.as_deref() {
            for key in gitignores
                .split(',')
                .map(str::trim)
                .filter(|key| !key.is_empty())
            {
                if templates::gitignore_content(key).is_none() {
                    return Err(CoreError::invalid_input(format!(
                        "unknown .gitignore template: {key}"
                    )));
                }
            }
        }
        if let Some(license) = opts.license.as_deref().filter(|key| !key.is_empty()) {
            if templates::license_content(license).is_none() {
                return Err(CoreError::invalid_input(format!(
                    "unknown license template: {license}"
                )));
            }
        }
        if let Some(readme) = opts.readme.as_deref().filter(|key| !key.is_empty()) {
            if templates::readme_content(readme, name, "").is_none() {
                return Err(CoreError::invalid_input(format!(
                    "unknown README template: {readme}"
                )));
            }
        }
    }

    // Check name conflict (per owner and per organization)
    if repo_name_taken(db, owner_id, opts.org_id, name).await? {
        return Err(CoreError::conflict(format!(
            "repository '{}' already exists",
            name
        )));
    }

    // Serialize namespace resolution and directory changes against other
    // repository lifecycle operations and organization deletion.
    let _lifecycle = lifecycle_lock().lock().await;

    // Determine path prefix: org name or user name
    let path_prefix = if let Some(oid) = opts.org_id {
        let org = rg_db::ops::org_ops::get_org(db, oid)
            .await?
            .ok_or_else(|| CoreError::not_found("organization not found"))?;
        org.name
    } else {
        let owner_user = rg_db::ops::user_ops::find_by_id(db, owner_id)
            .await?
            .ok_or_else(|| CoreError::not_found("owner not found"))?;
        owner_user.username
    };

    // Create bare git repo on disk using gix
    let git_path = repo_root.join(format!("{}/{}.git", path_prefix, name));

    // Re-check under the lock: a live repository may have been created since
    // the early check above.
    if repo_name_taken(db, owner_id, opts.org_id, name).await? {
        return Err(CoreError::conflict(format!(
            "repository '{}' already exists",
            name
        )));
    }
    quarantine_leftover_dir(
        db,
        &git_path,
        repo_root,
        &path_prefix,
        owner_id,
        opts.org_id,
        name,
    )
    .await?;
    std::fs::create_dir_all(&git_path)
        .with_context(|| format!("failed to create directory: {:?}", git_path))?;

    gix::create::into(
        &git_path,
        gix::create::Kind::Bare,
        gix::create::Options::default(),
    )
    .with_context(|| format!("gix init --bare failed for {:?}", git_path))?;
    // A first push to a custom default branch must make the newly created
    // repository browsable and cloneable without specifying a branch.
    std::fs::write(
        git_path.join("HEAD"),
        format!("ref: refs/heads/{default_branch}\n"),
    )
    .context("could not set the initial default branch")?;

    // A template carries the files, so it replaces `auto_init` rather than
    // stacking on top of it.
    if let Some(template) = &template {
        let source = repository_disk_path(db, template, repo_root).await?;
        let source_for_copy = source.clone();
        let target = git_path.clone();
        let copy = tokio::task::spawn_blocking(move || {
            copy_repository_contents(&source_for_copy, &target)
        })
        .await
        .map_err(|error| CoreError::internal(format!("template copy task failed: {error}")))?;
        if let Err(error) = copy {
            let _ = std::fs::remove_dir_all(&git_path);
            return Err(CoreError::internal(format!(
                "template copy failed: {error}"
            )));
        }
        // An explicitly requested default branch must exist in a non-empty
        // template; otherwise the new repository would advertise an unborn
        // default while carrying data on other branches.
        if opts.default_branch.is_some() {
            let source_has_branch = {
                let src = gix::open(&source).map_err(|error| {
                    CoreError::internal(format!("failed to open template repository: {error}"))
                })?;
                let refs = src.references().map_err(|error| {
                    CoreError::internal(format!("failed to list template refs: {error}"))
                })?;
                let mut found = false;
                for reference in refs
                    .all()
                    .map_err(|error| {
                        CoreError::internal(format!("failed to list template refs: {error}"))
                    })?
                    .flatten()
                {
                    if reference.name().as_bstr().starts_with(b"refs/heads/") {
                        found = true;
                        break;
                    }
                }
                found
            };
            let branch_exists = gix::open(&git_path)
                .ok()
                .map(|repo| {
                    let spec = format!("refs/heads/{default_branch}");
                    repo.rev_parse_single(spec.as_str()).is_ok()
                })
                .unwrap_or(false);
            if source_has_branch && !branch_exists {
                let _ = std::fs::remove_dir_all(&git_path);
                return Err(CoreError::invalid_input(format!(
                    "default branch '{default_branch}' does not exist in the template"
                )));
            }
        }
        // Point HEAD at the effective default branch (copied refs may point
        // elsewhere or the caller may have chosen another branch).
        if let Err(error) = std::fs::write(
            git_path.join("HEAD"),
            format!("ref: refs/heads/{default_branch}\n"),
        ) {
            let _ = std::fs::remove_dir_all(&git_path);
            return Err(CoreError::internal(format!(
                "could not set the initial default branch: {error}"
            )));
        }
    }

    // Auto-initialize with template files if requested
    if template.is_none() && opts.auto_init {
        let init_result = auto_init_repo(
            &git_path,
            name,
            opts.description.as_deref().unwrap_or(""),
            default_branch,
            opts.gitignores.as_deref(),
            opts.license.as_deref(),
            opts.readme.as_deref(),
            &opts.owner_display_name,
            opts.git_author_name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| {
                    if opts.owner_display_name.trim().is_empty() {
                        "IronForge"
                    } else {
                        opts.owner_display_name.as_str()
                    }
                }),
            opts.git_author_email
                .as_deref()
                .filter(|email| !email.trim().is_empty())
                .unwrap_or("ironforge@example.invalid"),
        );

        if let Err(e) = &init_result {
            // If auto_init fails, clean up the bare repo so we don't leave
            // an inconsistent state
            let _ = std::fs::remove_dir_all(&git_path);
            return Err(CoreError::internal(format!(
                "auto-initialization failed: {}",
                e
            )));
        }

        init_result?;
    }

    // Insert DB record
    let now = Utc::now();
    let model = RepoActiveModel {
        owner_id: Set(owner_id),
        name: Set(name.to_string()),
        description: Set(opts.description),
        topics: Set(opts.topics),
        site: Set(opts.site),
        license: Set(opts.license),
        is_private: Set(opts.is_private),
        default_branch: Set(default_branch.to_string()),
        stars_count: Set(0),
        forks_count: Set(0),
        org_id: Set(opts.org_id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };

    // Insert DB record. If this fails, remove the bare repository we just
    // created: otherwise the name is taken on disk while the DB has no row,
    // and a retry fails at `gix::create::into` with a confusing error.
    let repo = match repo_ops::create(db, model).await {
        Ok(repo) => repo,
        Err(error) => {
            if let Err(cleanup) = std::fs::remove_dir_all(&git_path) {
                tracing::error!(
                    path = %git_path.display(),
                    error = %cleanup,
                    "failed to remove bare repository after DB insert failure; manual cleanup required"
                );
            }
            return Err(name_conflict_or_internal(
                error,
                format!("repository '{}' already exists", name),
                "failed to record repository in the database (disk cleaned up)",
            ));
        }
    };

    // Keep the metadata FTS table in sync. Triggers also maintain it; use an
    // upsert so the explicit write is safe on SQLite, PostgreSQL and MySQL.
    let backend = db.get_database_backend();
    let fts_sql =
        crate::search::dialect::metadata_fts_upsert_sql(backend, "repos_fts", "name, description");
    let description = repo.description.as_deref().unwrap_or("");
    if let Err(e) = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            backend,
            rg_db::prepare_sql(backend, &fts_sql),
            [
                repo.id.into(),
                repo.name.as_str().into(),
                description.into(),
            ],
        ))
        .await
    {
        tracing::warn!(repo_id = repo.id, error = %e, "failed to update repos_fts index");
    }

    // Create default issue labels if requested
    if let Some(ref label_set) = opts.issue_labels {
        if label_set != "none" {
            if let Err(e) = create_default_labels(db, repo.id, label_set).await {
                tracing::warn!(repo_id = repo.id, label_set = %label_set, error = %e,
                    "failed to create default labels");
            }
        }
    }

    Ok(repo)
}

/// Auto-initialize a bare repo with initial files (README, LICENSE, .gitignore)
/// by writing blobs, a tree, and the initial commit directly into the bare
/// repository with gix — no temporary worktree, no git CLI.
#[allow(clippy::too_many_arguments)]
fn auto_init_repo(
    bare_path: &std::path::Path,
    repo_name: &str,
    description: &str,
    default_branch: &str,
    gitignore_keys: Option<&str>,
    license_key: Option<&str>,
    readme_key: Option<&str>,
    owner_name: &str,
    git_author_name: &str,
    git_author_email: &str,
) -> CoreResult<()> {
    // Collect the template files to seed. All templates live at the tree root.
    let mut files: Vec<(&'static str, Vec<u8>)> = Vec::new();

    if let Some(content) = gitignore_keys.and_then(templates::merge_gitignore) {
        files.push((".gitignore", content.into_bytes()));
    }
    if let Some(key) = license_key {
        if !key.is_empty() {
            if let Some(tmpl) = templates::license_content(key) {
                let year = Utc::now().format("%Y").to_string();
                let content = tmpl
                    .content
                    .replace("{YEAR}", &year)
                    .replace("{AUTHOR}", owner_name);
                files.push(("LICENSE", content.into_bytes()));
            }
        }
    }
    let readme_key = readme_key.unwrap_or("default");
    if !readme_key.is_empty() {
        if let Some(content) = templates::readme_content(readme_key, repo_name, description) {
            files.push(("README.md", content.into_bytes()));
        }
    }

    // If no files were written, skip creating the initial commit.
    if files.is_empty() {
        tracing::info!(%repo_name, "auto_init: no template files to commit, skipping");
        return Ok(());
    }

    // Write blobs + tree + initial commit directly into the bare repository.
    let repo = gix::open(bare_path)
        .with_context(|| format!("failed to open bare repository: {:?}", bare_path))?;

    let mut entries = Vec::with_capacity(files.len());
    for (name, content) in &files {
        let blob_id = repo
            .write_blob(content)
            .map_err(|e| CoreError::internal(format!("failed to write blob for {name}: {e}")))?;
        entries.push(rg_git_obj_tree_entry(name, blob_id.detach()));
    }
    // Tree entries must be sorted the way git expects (plain byte order is
    // sufficient here: all entries are non-tree blobs at the root).
    entries.sort_by(|a, b| a.filename.cmp(&b.filename));
    let tree_id = repo
        .write_object(&gix::objs::Tree { entries })
        .map_err(|e| CoreError::internal(format!("failed to write initial tree: {e}")))?;

    let now = gix::date::Time::now_utc();
    // `SignatureRef.time` is the raw git timestamp string (`<seconds> <offset>`).
    let time_str = format!("{} +0000", now.seconds);
    let signature = gix::actor::SignatureRef {
        name: git_author_name.as_bytes().into(),
        email: git_author_email.as_bytes().into(),
        time: time_str.as_str(),
    };
    let branch_ref = format!("refs/heads/{default_branch}");
    let commit_id = repo
        .commit_as(
            signature,
            signature,
            branch_ref.as_str(),
            "Initial commit",
            tree_id.detach(),
            std::iter::empty::<gix::hash::ObjectId>(),
        )
        .map_err(|e| CoreError::internal(format!("failed to create initial commit: {e}")))?;

    // Point HEAD at the default branch (bare repos default to whatever
    // `init.defaultBranch` was; make it deterministic).
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

    let branch_name: gix::refs::FullName = branch_ref
        .clone()
        .try_into()
        .map_err(|e| CoreError::internal(format!("invalid branch reference: {e}")))?;
    let head_name: gix::refs::FullName = "HEAD"
        .try_into()
        .map_err(|e| CoreError::internal(format!("invalid HEAD reference: {e}")))?;
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "init".into(),
            },
            expected: PreviousValue::Any,
            new: gix::refs::Target::Symbolic(branch_name),
        },
        name: head_name,
        deref: false,
    })
    .map_err(|e| CoreError::internal(format!("failed to set HEAD to {branch_ref}: {e}")))?;

    tracing::info!(
        repo = %repo_name,
        branch = %default_branch,
        commit = %commit_id.detach(),
        files = files.len(),
        "auto-initialized repository with template files"
    );

    Ok(())
}

/// Build a root-level tree entry for `name` pointing at `object_id`.
fn rg_git_obj_tree_entry(name: &str, object_id: gix::hash::ObjectId) -> gix::objs::tree::Entry {
    gix::objs::tree::Entry {
        mode: gix::objs::tree::EntryKind::Blob.into(),
        filename: name.as_bytes().into(),
        oid: object_id,
    }
}

/// Create default issue labels for a newly created repository.
async fn create_default_labels(
    db: &DatabaseConnection,
    repo_id: i64,
    label_set: &str,
) -> CoreResult<()> {
    let labels = templates::default_labels(label_set);

    for label_def in &labels {
        let now = Utc::now();
        let model = rg_db::entities::label::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id),
            name: Set(label_def.name.clone()),
            color: Set(label_def.color.clone()),
            description: Set(Some(label_def.description.clone())),
            created_at: Set(now),
            updated_at: Set(now),
        };
        rg_db::ops::label_ops::create(db, model).await?;
    }

    tracing::info!(
        repo_id = repo_id,
        count = labels.len(),
        "created default issue labels"
    );

    Ok(())
}

/// Star a repository. Returns true if newly starred, false if unstarred.
pub async fn toggle_star(db: &DatabaseConnection, user_id: i64, repo_id: i64) -> CoreResult<bool> {
    let starred = rg_db::ops::repo_star_ops::toggle_star(db, user_id, repo_id).await?;
    // Refresh cache count field
    rg_db::ops::repo_ops::update_stars_count(db, repo_id).await?;
    Ok(starred)
}

/// Set (or clear) a user's star idempotently and refresh the cached count.
pub async fn set_star(
    db: &DatabaseConnection,
    user_id: i64,
    repo_id: i64,
    starred: bool,
) -> CoreResult<bool> {
    let starred = rg_db::ops::repo_star_ops::set_star(db, user_id, repo_id, starred).await?;
    rg_db::ops::repo_ops::update_stars_count(db, repo_id).await?;
    Ok(starred)
}

/// Check if user has starred a repo.
pub async fn is_starred(db: &DatabaseConnection, user_id: i64, repo_id: i64) -> CoreResult<bool> {
    Ok(rg_db::ops::repo_star_ops::is_starred(db, user_id, repo_id).await?)
}

/// List stargazers of a repo.
pub async fn list_stargazers(
    db: &DatabaseConnection,
    repo_id: i64,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<rg_db::entities::repo_star::Model>, i64)> {
    Ok(rg_db::ops::repo_star_ops::list_stargazers(db, repo_id, offset, limit).await?)
}

/// Set and return the watch state for a repo. The active watcher list and
/// notification fan-out use the explicit `watching` state.
pub async fn set_watch(
    db: &DatabaseConnection,
    user_id: i64,
    repo_id: i64,
    state: &str,
) -> CoreResult<String> {
    Ok(rg_db::ops::repo_watch_ops::set_watch_state(db, user_id, repo_id, state).await?)
}

/// Get watch state.
pub async fn get_watch(
    db: &DatabaseConnection,
    user_id: i64,
    repo_id: i64,
) -> CoreResult<Option<String>> {
    Ok(rg_db::ops::repo_watch_ops::get_watch_state(db, user_id, repo_id).await?)
}

/// Soft-delete a repository.
pub async fn delete_repo(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    repo_id: i64,
) -> CoreResult<()> {
    delete_repo_with_retention(db, repo_root, repo_id, deleted_repo_retention()).await
}

/// How long the git data of a deleted repository is kept before being purged.
///
/// `IRONFORGE_DELETED_REPO_RETENTION_DAYS` (default 30). `0` removes the data
/// as part of the delete itself.
pub fn deleted_repo_retention() -> chrono::Duration {
    const DEFAULT_DAYS: i64 = 30;
    let days = std::env::var("IRONFORGE_DELETED_REPO_RETENTION_DAYS")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|days| *days >= 0)
        .unwrap_or(DEFAULT_DAYS);
    chrono::Duration::days(days)
}

/// Process-wide guard for operations that move or create repository
/// directories. Without it a create racing another create (or a delete) can
/// quarantine or remove a directory the other side has just made.
pub(crate) fn lifecycle_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Serialize a bounded repository read with directory creation, rename and
/// deletion. Callers must impose a deadline while holding this global guard.
pub async fn lock_repository_lifecycle() -> tokio::sync::MutexGuard<'static, ()> {
    lifecycle_lock().lock().await
}

/// Directory a deleted repository's data is moved to.
///
/// It lives next to the live path (same filesystem, so the move is an atomic
/// rename) and cannot collide with a live repository: live paths always end in
/// `.git`, tombstones end in `.git.deleted-<id>`, and git requests for them
/// resolve no repository row.
pub fn tombstone_path(
    repo_root: &std::path::Path,
    namespace: &str,
    name: &str,
    repo_id: i64,
) -> std::path::PathBuf {
    repo_root.join(format!("{namespace}/{name}.git.deleted-{repo_id}"))
}

/// Files staged until the account's database transaction commits.
#[derive(Default)]
pub(crate) struct AccountRepositoryDeletion {
    moved: Vec<(PathBuf, PathBuf)>,
    tombstones: Vec<PathBuf>,
}

impl Drop for AccountRepositoryDeletion {
    fn drop(&mut self) {
        for (live, tombstone) in self.moved.iter().rev() {
            if let Err(error) = std::fs::rename(tombstone, live) {
                tracing::error!(
                    from = %tombstone.display(),
                    to = %live.display(),
                    %error,
                    "failed to restore a staged repository after account deletion rolled back"
                );
            }
        }
    }
}

impl AccountRepositoryDeletion {
    pub(crate) async fn purge(mut self) {
        self.moved.clear();
        for tombstone in &self.tombstones {
            remove_tombstone(tombstone).await;
        }
    }
}

/// Stage personal repository paths while holding the repository lifecycle lock.
/// A retained row owns only its tombstone, since the live name may be reused.
pub(crate) async fn stage_account_repository_deletion<C: ConnectionTrait>(
    tx: &C,
    root: &Path,
    username: &str,
    repos: &[rg_db::entities::repository::Model],
) -> CoreResult<AccountRepositoryDeletion> {
    let mut staged = AccountRepositoryDeletion::default();
    let personal: Vec<_> = repos.iter().filter(|repo| repo.org_id.is_none()).collect();
    if personal.is_empty() {
        return Ok(staged);
    }
    let name = Path::new(username);
    if name.file_name() != Some(name.as_os_str()) {
        return Err(CoreError::internal(
            "invalid repository namespace in database",
        ));
    }
    let namespace = root.join(name);
    if !storage_directory_exists(&namespace)? {
        return Ok(staged);
    }
    let shared_org = rg_db::ops::org_ops::get_org_by_name(tx, username).await?;
    for repo in personal {
        crate::validate_repo_name(&repo.name)?;
        let tombstone = tombstone_path(root, username, &repo.name, repo.id);
        if repo.deleted_at.is_none() {
            let shared_live_path = match &shared_org {
                Some(org) => repo_ops::find_by_org_and_name(tx, org.id, &repo.name)
                    .await?
                    .is_some(),
                None => false,
            };
            let live = namespace.join(format!("{}.git", repo.name));
            if !shared_live_path && storage_directory_exists(&live)? {
                if storage_directory_exists(&tombstone)? {
                    return Err(CoreError::conflict(format!(
                        "repository tombstone already exists: {}",
                        tombstone.display()
                    )));
                }
                std::fs::rename(&live, &tombstone).with_context(|| {
                    format!(
                        "failed to stage repository for account deletion: {}",
                        live.display()
                    )
                })?;
                staged.moved.push((live, tombstone.clone()));
            }
        }
        if storage_directory_exists(&tombstone)? {
            staged.tombstones.push(tombstone);
        }
    }
    Ok(staged)
}

fn storage_directory_exists(path: &Path) -> CoreResult<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(CoreError::conflict(format!(
            "repository storage path is not a directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(CoreError::internal(format!(
            "failed to inspect repository storage {}: {error}",
            path.display()
        ))),
    }
}

/// Namespace (user or organization name) a repository's directory lives under.
pub async fn repo_namespace(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
) -> CoreResult<String> {
    if let Some(org_id) = repo.org_id {
        return Ok(rg_db::ops::org_ops::get_org(db, org_id)
            .await?
            .ok_or_else(|| CoreError::not_found("repository organization not found"))?
            .name);
    }
    Ok(user_ops::find_by_id(db, repo.owner_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository owner not found"))?
        .username)
}

/// Resolve a repository id to its `(owner-or-org name, repository name)`.
///
/// Used to build fork clone URLs for pull requests (the PR row only stores
/// `head_repo_id`; clients need the namespace to clone from).
pub async fn repo_owner_and_name_by_id(
    db: &DatabaseConnection,
    repo_id: i64,
) -> CoreResult<Option<(String, String)>> {
    use sea_orm::EntityTrait;
    let Some(repo) = rg_db::entities::repository::Entity::find_by_id(repo_id)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let namespace = repo_namespace(db, &repo).await?;
    Ok(Some((namespace, repo.name)))
}

/// Soft-delete a repository **and** free its on-disk path.
///
/// Soft-deleting only the row used to leave `<ns>/<name>.git` in place, so the
/// name could never be created again (`gix init` refuses an existing
/// directory) and, had it been reused, the new repository would have inherited
/// the old one's history. The directory is therefore moved to a tombstone
/// first; the row is soft-deleted second, and the move is undone if that
/// fails, so a live row always has its directory.
///
/// The tombstone is kept for `retention` (recoverable by hand) and then removed
/// by [`purge_deleted_repositories`]. A zero retention removes it right away.
pub async fn delete_repo_with_retention(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    repo_id: i64,
    retention: chrono::Duration,
) -> CoreResult<()> {
    let _guard = lifecycle_lock().lock().await;

    let repo = repo_ops::find_by_id(db, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    let _ref_safety = super::ref_safety::lock_repositories(&[repo_id]).await;
    let namespace = repo_namespace(db, &repo).await?;
    check_shared_namespace_path(db, &namespace, repo.org_id, &repo.name).await?;
    let live = repo_root.join(format!("{namespace}/{}.git", repo.name));
    let tombstone = tombstone_path(repo_root, &namespace, &repo.name, repo.id);

    let moved = if live.exists() {
        if tombstone.exists() {
            return Err(CoreError::internal(format!(
                "tombstone path already exists: {}",
                tombstone.display()
            )));
        }
        tokio::fs::rename(&live, &tombstone)
            .await
            .map_err(|error| {
                CoreError::internal(format!(
                    "failed to move repository {} aside: {error}",
                    live.display()
                ))
            })?;
        true
    } else {
        false
    };

    if let Err(error) = rg_db::ops::repo_ops::soft_delete(db, repo_id).await {
        if moved {
            if let Err(rollback) = tokio::fs::rename(&tombstone, &live).await {
                tracing::error!(
                    from = %tombstone.display(),
                    to = %live.display(),
                    error = %rollback,
                    "failed to restore repository directory after a failed delete; manual cleanup required"
                );
            }
        }
        return Err(error.into());
    }

    // Manually remove from the metadata FTS table as a defensive fallback.
    let backend = db.get_database_backend();
    if let Err(e) = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            backend,
            rg_db::prepare_sql(backend, "DELETE FROM repos_fts WHERE rowid = ?"),
            [repo_id.into()],
        ))
        .await
    {
        tracing::warn!(repo_id = repo_id, error = %e, "failed to remove repo from repos_fts index");
    }
    // The code index is keyed by repo_id and is useless once the data is gone.
    // (Issue and wiki rows are excluded at query time — see `search::service`.)
    if let Err(e) = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            backend,
            rg_db::prepare_sql(backend, "DELETE FROM code_fts WHERE repo_id = ?"),
            [repo_id.into()],
        ))
        .await
    {
        tracing::warn!(repo_id = repo_id, error = %e, "failed to remove repo from code_fts index");
    }

    invalidate_perm_cache_repo(repo_id);

    if moved && retention <= chrono::Duration::zero() {
        remove_tombstone(&tombstone).await;
    }
    Ok(())
}

async fn remove_tombstone(path: &std::path::Path) {
    let path = path.to_path_buf();
    let removed = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(path)).await
    };
    match removed {
        Ok(Ok(())) => tracing::info!(path = %path.display(), "purged deleted repository data"),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(Err(error)) => tracing::error!(
            path = %path.display(), %error,
            "failed to remove deleted repository data"
        ),
        Err(error) => tracing::error!(
            path = %path.display(), %error,
            "purge task failed"
        ),
    }
}

/// Remove the git data of repositories deleted longer than `retention` ago.
///
/// The rows stay (child tables reference them); only the on-disk tombstone is
/// removed, and a row whose tombstone is already gone is skipped, so the pass
/// is idempotent. Returns how many directories were removed.
pub async fn purge_deleted_repositories(
    db: &DatabaseConnection,
    repo_root: &std::path::Path,
    retention: chrono::Duration,
) -> CoreResult<usize> {
    let cutoff = Utc::now() - retention;
    let mut purged = 0;
    for repo in repo_ops::list_deleted_before(db, cutoff).await? {
        let namespace = match repo_namespace(db, &repo).await {
            Ok(namespace) => namespace,
            // Owner/org itself is gone: the tombstone path can no longer be
            // derived, so leave it for manual cleanup rather than guess.
            Err(_) => continue,
        };
        let tombstone = tombstone_path(repo_root, &namespace, &repo.name, repo.id);
        if tombstone.exists() {
            remove_tombstone(&tombstone).await;
            purged += 1;
        }
    }
    Ok(purged)
}

async fn check_shared_namespace_path(
    db: &DatabaseConnection,
    namespace: &str,
    org_id: Option<i64>,
    name: &str,
) -> CoreResult<()> {
    let occupied = if org_id.is_some() {
        match user_ops::find_by_username(db, namespace).await? {
            Some(user) => repo_ops::find_by_owner_and_name(db, user.id, name)
                .await?
                .is_some(),
            None => false,
        }
    } else {
        match rg_db::ops::org_ops::get_org_by_name(db, namespace).await? {
            Some(org) => repo_ops::find_by_org_and_name(db, org.id, name)
                .await?
                .is_some(),
            None => false,
        }
    };
    if occupied {
        return Err(CoreError::conflict(format!(
            "repository path '{namespace}/{name}' is shared with another owner"
        )));
    }
    Ok(())
}

/// A directory sits at a path about to be used by a new repository although no
/// live repository owns it: the leftover of a `delete_repo` from before
/// tombstones existed. Move it aside instead of deleting it, so no data is lost
/// and the new repository cannot inherit its contents.
async fn quarantine_leftover_dir(
    db: &DatabaseConnection,
    git_path: &std::path::Path,
    repo_root: &std::path::Path,
    namespace: &str,
    owner_id: i64,
    org_id: Option<i64>,
    name: &str,
) -> CoreResult<()> {
    check_shared_namespace_path(db, namespace, org_id, name).await?;
    if !git_path.exists() {
        return Ok(());
    }
    let destination = match repo_ops::find_latest_deleted(db, owner_id, org_id, name).await? {
        Some(deleted) => tombstone_path(repo_root, namespace, name, deleted.id),
        None => repo_root.join(format!(
            "{namespace}/{name}.git.orphan-{}",
            Utc::now().timestamp()
        )),
    };
    if destination.exists() {
        return Err(CoreError::conflict(format!(
            "repository path is occupied by leftover data: {}",
            git_path.display()
        )));
    }
    tracing::warn!(
        from = %git_path.display(),
        to = %destination.display(),
        "moving leftover repository directory aside before creating a new repository"
    );
    tokio::fs::rename(git_path, &destination)
        .await
        .map_err(|error| {
            CoreError::internal(format!(
                "failed to move leftover repository directory aside: {error}"
            ))
        })
}

/// Find repo by owner/name (skip soft-deleted).
pub async fn find_active_repo_by_owner_name(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
) -> CoreResult<Option<rg_db::entities::repository::Model>> {
    // Reuse find_repo_by_owner_name logic but add deleted_at IS NULL filter
    // Actually existing find_repo_by_owner_name doesn't check deleted_at,
    // so we need to query via rg_db::ops and filter
    let repo = find_repo_by_owner_name(db, owner, repo_name).await?;
    Ok(repo.filter(|r| r.deleted_at.is_none()))
}

/// Copy every ref, the symbolic HEAD and the whole object universe from one
/// bare repository into another.
///
/// `target_dir` must already exist and be empty. Extracted from `fork_repo` so
/// that creating a repository from a template reuses exactly the same object
/// transfer — the two differ only in the bookkeeping around it.
fn copy_repository_contents(
    source_dir: &std::path::Path,
    target_dir: &std::path::Path,
) -> anyhow::Result<()> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

    let src = gix::open(source_dir)
        .map_err(|error| anyhow::anyhow!("failed to open source repository: {error}"))?;
    // The caller owns initialisation: `fork_repo` creates the target first,
    // and a template copy writes into the repository `create_repo` just made.
    let dst = gix::open(target_dir)
        .map_err(|error| anyhow::anyhow!("failed to open target repository: {error}"))?;

    // Copy every ref (loose and packed alike).
    let platform = src
        .references()
        .map_err(|error| anyhow::anyhow!("failed to list source refs: {error}"))?;
    let refs = platform
        .all()
        .map_err(|error| anyhow::anyhow!("failed to iterate source refs: {error}"))?;
    for reference in refs.flatten() {
        let target = reference.target();
        let Some(id) = target.try_id() else {
            continue;
        };
        let name = reference.name().to_owned();
        dst.reference(
            name,
            gix::hash::ObjectId::from(id),
            PreviousValue::MustNotExist,
            "fork: copy ref",
        )
        .map_err(|error| anyhow::anyhow!("failed to copy ref: {error}"))?;
    }

    // Point HEAD at the same branch as the source.
    let referent = src
        .head()
        .ok()
        .and_then(|head| head.referent_name().map(|name| name.to_owned()));
    if let Some(name) = referent {
        dst.edit_reference(RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: "fork: set HEAD".into(),
                },
                expected: PreviousValue::Any,
                new: gix::refs::Target::Symbolic(name),
            },
            name: "HEAD"
                .try_into()
                .map_err(|error| anyhow::anyhow!("invalid HEAD ref: {error}"))?,
            deref: false,
        })
        .map_err(|error| anyhow::anyhow!("failed to set HEAD: {error}"))?;
    }

    // Transfer the object universe as one pack.
    let pack = rg_git::ops::pack_universe(source_dir)
        .map_err(|error| anyhow::anyhow!("failed to pack source objects: {error}"))?;
    rg_git::ops::index_pack_bytes(target_dir, &pack)
        .map_err(|error| anyhow::anyhow!("failed to index fork pack: {error}"))?;
    Ok(())
}

/// Copy only the configured default branch, including its reachable history.
fn copy_default_branch(
    source_dir: &std::path::Path,
    target_dir: &std::path::Path,
    branch: &str,
) -> anyhow::Result<()> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

    let source = gix::open(source_dir)?;
    let target = gix::open(target_dir)?;
    let branch_ref = format!("refs/heads/{branch}");
    let name: gix::refs::FullName = branch_ref.clone().try_into()?;
    if let Some(reference) = source.try_find_reference(branch_ref.as_str())? {
        let id = reference
            .try_id()
            .context("default branch does not point directly to a commit")?
            .detach();
        let pack = rg_git::ops::pack_for_wants(source_dir, &[id.to_string()], &[], &[])?;
        rg_git::ops::index_pack_bytes(target_dir, &pack)?;
        target.reference(
            name.clone(),
            id,
            PreviousValue::MustNotExist,
            "fork: copy default branch",
        )?;
    } else if source.head()?.id().is_some() {
        anyhow::bail!("the configured default branch is missing");
    }
    target.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "fork: set HEAD".into(),
            },
            expected: PreviousValue::Any,
            new: gix::refs::Target::Symbolic(name),
        },
        name: "HEAD".try_into()?,
        deref: false,
    })?;
    Ok(())
}

/// Whether a fork target name is already used in the destination namespace.
async fn fork_target_exists(
    db: &DatabaseConnection,
    user_id: i64,
    org_id: Option<i64>,
    repo_name: &str,
) -> CoreResult<bool> {
    match org_id {
        Some(org_id) => Ok(repo_ops::find_by_org_and_name(db, org_id, repo_name)
            .await?
            .is_some()),
        None => Ok(repo_ops::find_by_owner_and_name(db, user_id, repo_name)
            .await?
            .is_some()),
    }
}

#[derive(Debug, Default)]
pub struct ForkOptions<'a> {
    pub org: Option<&'a str>,
    pub name: Option<&'a str>,
    pub default_branch_only: bool,
}

/// Fork a repository. Returns the forked repo.
///
/// A fork normally lands in the caller's personal namespace. Passing
/// `options.org` puts it in that organization instead; the caller must be a
/// member of it, the same bar as creating a repository there directly.
pub async fn fork_repo(
    db: &DatabaseConnection,
    user_id: i64,
    owner: &str,
    repo_name: &str,
    options: ForkOptions<'_>,
    repo_root: &std::path::Path,
) -> CoreResult<rg_db::entities::repository::Model> {
    let target_name = options.name.unwrap_or(repo_name);
    crate::validate_repo_name(target_name)?;
    crate::platform::validate_repo_path(target_name)
        .map_err(|error| CoreError::invalid_input(error.to_string()))?;
    let source_repo = find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("source repository not found"))?;

    if source_repo.is_private && !can_read_repo(db, &source_repo, Some(user_id)).await? {
        return Err(CoreError::forbidden("cannot read private repository"));
    }

    // Agents own nothing, forks included.
    let forker = crate::agent::ensure_human(db, user_id).await?;

    let (target_org_id, target_namespace) = match options.org {
        Some(org_name) => {
            let org = rg_db::ops::org_ops::get_org_by_name(db, org_name)
                .await?
                .ok_or_else(|| CoreError::not_found("organization not found"))?;
            if !rg_db::ops::org_ops::is_org_member(db, org.id, user_id).await? {
                return Err(CoreError::forbidden(
                    "you are not a member of this organization",
                ));
            }
            (Some(org.id), org.name)
        }
        None => (None, forker.username.clone()),
    };

    let conflict_message = match options.org {
        Some(org) => format!("repository '{target_name}' already exists in organization '{org}'",),
        None => format!("repository '{target_name}' already exists in your account"),
    };
    if fork_target_exists(db, user_id, target_org_id, target_name).await? {
        return Err(CoreError::conflict(conflict_message));
    }

    // Same serialization as create/delete/transfer: the leftover check and the
    // cleanup below must not act on a directory another lifecycle operation has
    // just created. (Held for the whole fork, so a very large fork delays other
    // repository create/delete calls on this instance.)
    let _lifecycle = lifecycle_lock().lock().await;
    if fork_target_exists(db, user_id, target_org_id, target_name).await? {
        return Err(CoreError::conflict(conflict_message));
    }

    let source_repo = find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .filter(|current| current.id == source_repo.id)
        .ok_or_else(|| CoreError::conflict("source repository changed; resolve it again"))?;
    if source_repo.is_private && !can_read_repo(db, &source_repo, Some(user_id)).await? {
        return Err(CoreError::forbidden("cannot read private repository"));
    }
    let source_namespace = repo_namespace(db, &source_repo).await?;
    let source_path = repo_root.join(format!("{source_namespace}/{}.git", source_repo.name));
    let target_path = repo_root.join(format!("{target_namespace}/{target_name}.git"));
    // A directory left by a delete from before tombstones existed would make
    // `gix::create` refuse the fork; move it aside (never delete it).
    quarantine_leftover_dir(
        db,
        &target_path,
        repo_root,
        &target_namespace,
        user_id,
        target_org_id,
        target_name,
    )
    .await?;
    std::fs::create_dir_all(
        target_path
            .parent()
            .context("target path has no parent directory")?,
    )
    .with_context(|| format!("failed to create directory: {:?}", target_path.parent()))?;

    let target_dir = target_path.clone();
    let default_branch = source_repo.default_branch.clone();
    let default_branch_only = options.default_branch_only;
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        if target_dir.exists() {
            anyhow::bail!(
                "target repository path already exists: {}",
                target_dir.display()
            );
        }
        gix::create::into(
            &target_dir,
            gix::create::Kind::Bare,
            gix::create::Options::default(),
        )
        .map_err(|error| anyhow::anyhow!("failed to init bare fork: {error}"))?;
        let copied = if default_branch_only {
            copy_default_branch(&source_path, &target_dir, &default_branch)
        } else {
            copy_repository_contents(&source_path, &target_dir)
        };
        if copied.is_err() {
            if let Err(error) = std::fs::remove_dir_all(&target_dir) {
                tracing::error!(%error, path = %target_dir.display(), "failed to remove incomplete fork directory");
            }
        }
        copied
    })
    .await
    .map_err(|error| CoreError::internal(format!("fork task failed: {error}")))?
    .map_err(|error| CoreError::internal(format!("fork failed: {error}")))?;

    let now = Utc::now();
    let model = RepoActiveModel {
        owner_id: Set(user_id),
        name: Set(target_name.to_string()),
        description: Set(source_repo.description.clone()),
        is_private: Set(source_repo.is_private),
        default_branch: Set(source_repo.default_branch.clone()),
        fork_id: Set(None),
        stars_count: Set(0),
        forks_count: Set(0),
        org_id: Set(target_org_id),
        origin_repo_id: Set(Some(source_repo.id)),
        topics: Set(source_repo.topics.clone()),
        site: Set(source_repo.site.clone()),
        license: Set(source_repo.license.clone()),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
        ..Default::default()
    };

    // Like `create_repo`: if the row cannot be recorded, do not leave a
    // directory behind that no repository owns.
    let forked = match repo_ops::create(db, model).await {
        Ok(forked) => forked,
        Err(error) => {
            if let Err(cleanup) = std::fs::remove_dir_all(&target_path) {
                tracing::error!(
                    path = %target_path.display(),
                    error = %cleanup,
                    "failed to remove fork directory after DB insert failure; manual cleanup required"
                );
            }
            return Err(name_conflict_or_internal(
                error,
                conflict_message,
                "failed to record fork in the database (disk cleaned up)",
            ));
        }
    };

    Ok(forked)
}

/// List readable forks of a repository whose access the caller has checked.
pub async fn list_forks(
    db: &DatabaseConnection,
    origin_repo_id: i64,
    reader_id: Option<i64>,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<repo_ops::ForkListEntry>, u64)> {
    let readers = private_repo_readers(db, reader_id).await?;
    Ok(repo_ops::list_forks(db, origin_repo_id, &readers, offset, limit).await?)
}

/// Accounts that must each have a grant before a repository collection can
/// show private rows. An empty list limits the collection to public rows.
pub async fn private_repo_readers(
    db: &DatabaseConnection,
    reader_id: Option<i64>,
) -> CoreResult<Vec<i64>> {
    use crate::agent::OwnerCap;

    Ok(match reader_id {
        Some(id) => match crate::agent::owner_cap(db, id).await? {
            OwnerCap::None => vec![id],
            OwnerCap::Owner(owner_id) => vec![id, owner_id],
            OwnerCap::Denied => Vec::new(),
        },
        None => Vec::new(),
    })
}

/// Whether a repository write path must refuse because the repository is
/// archived. Always returns an error for the caller to propagate.
pub async fn ensure_repo_writable(db: &DatabaseConnection, repo_id: i64) -> CoreResult<()> {
    // A missing row is handled by the caller's own lookup/validation; only an
    // existing archived row is refused here.
    if let Some(repo) = repo_ops::find_by_id(db, repo_id).await? {
        if repo.archived {
            return Err(CoreError::forbidden("repository is archived"));
        }
    }
    Ok(())
}

/// Validate a supplied homepage without fetching it or rewriting user input.
pub fn normalize_homepage(raw: String) -> Result<Option<String>, CoreError> {
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.len() > 2048 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(CoreError::invalid_input("invalid homepage URL"));
    }
    let url =
        reqwest::Url::parse(&raw).map_err(|_| CoreError::invalid_input("invalid homepage URL"))?;
    if !(raw.starts_with("http://") || raw.starts_with("https://"))
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(CoreError::invalid_input(
            "homepage must be an absolute HTTP(S) URL without credentials",
        ));
    }
    Ok(Some(raw))
}

/// Representation-based token for repository settings, also used to guard
/// renames against stale reads. Includes the name and archive state so any
/// settings/lifecycle change invalidates an earlier token.
pub fn settings_version(repo: &rg_db::entities::repository::Model) -> String {
    use sha2::{Digest, Sha256};
    let value = serde_json::json!([
        repo.id,
        repo.name,
        repo.description,
        repo.is_private,
        repo.default_branch,
        repo.archived,
        repo.topics,
        repo.site
    ]);
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

/// Set or clear the read-only archive flag. Requires an administrator (the
/// HTTP handler enforces `require_admin`); idempotent for repeated calls.
pub async fn archive_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    archived: bool,
) -> CoreResult<rg_db::entities::repository::Model> {
    let _lifecycle = lifecycle_lock().lock().await;
    let _guard = super::ref_safety::lock_repositories(&[repo_id]).await;
    let current = repo_ops::find_by_id(db, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    if current.archived == archived {
        return Ok(current);
    }
    // Update only the two columns so a concurrent settings edit is not
    // overwritten with a stale full-row snapshot.
    let now = Utc::now();
    rg_db::entities::repository::Entity::update_many()
        .col_expr(
            rg_db::entities::repository::Column::Archived,
            sea_orm::sea_query::Expr::value(archived),
        )
        .col_expr(
            rg_db::entities::repository::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(rg_db::entities::repository::Column::Id.eq(repo_id))
        .filter(rg_db::entities::repository::Column::DeletedAt.is_null())
        .exec(db)
        .await?;
    invalidate_perm_cache_repo(repo_id);
    repo_ops::find_by_id(db, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))
}

/// Rename a repository inside its current namespace, moving the bare
/// directory and the database row together. `expected_version` is the
/// `settings_version` the caller read; `route_name` is the name the request
/// was routed on, used to detect a concurrent rename/transfer.
#[allow(clippy::too_many_arguments)]
pub async fn rename_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    expected_owner_id: i64,
    expected_org_id: Option<i64>,
    route_name: &str,
    new_name: &str,
    expected_version: &str,
    repo_root: &std::path::Path,
) -> CoreResult<rg_db::entities::repository::Model> {
    crate::validate_repo_name(new_name)?;
    let _lifecycle = lifecycle_lock().lock().await;
    let current = repo_ops::find_by_id(db, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    if current.owner_id != expected_owner_id
        || current.org_id != expected_org_id
        || current.name != route_name
    {
        return Err(CoreError::conflict(
            "repository identity changed; resolve it again",
        ));
    }
    if current.name == new_name {
        return Err(CoreError::invalid_input(
            "new name is the same as the current repository name",
        ));
    }
    if settings_version(&current) != expected_version {
        return Err(CoreError::conflict(
            "repository settings changed; reload before renaming",
        ));
    }
    if repo_name_taken(db, current.owner_id, current.org_id, new_name).await? {
        return Err(CoreError::conflict(format!(
            "repository '{}' already exists",
            new_name
        )));
    }
    let namespace = if let Some(org_id) = current.org_id {
        rg_db::ops::org_ops::get_org(db, org_id)
            .await?
            .ok_or_else(|| CoreError::not_found("repository owner organization not found"))?
            .name
    } else {
        rg_db::ops::user_ops::find_by_id(db, current.owner_id)
            .await?
            .ok_or_else(|| CoreError::not_found("repository owner not found"))?
            .username
    };
    check_shared_namespace_path(db, &namespace, current.org_id, &current.name).await?;
    check_shared_namespace_path(db, &namespace, current.org_id, new_name).await?;
    let old_path = repo_root.join(format!("{namespace}/{}.git", current.name));
    let new_path = repo_root.join(format!("{namespace}/{new_name}.git"));
    if !old_path.exists() {
        return Err(CoreError::internal(format!(
            "repository storage missing on disk: {}",
            old_path.display()
        )));
    }
    if new_path.exists() {
        return Err(CoreError::conflict(format!(
            "repository path for '{}' already exists",
            new_name
        )));
    }
    // Serialize with settings updates and pushes touching the old path; the
    // settings handler re-checks the route identity after taking this guard.
    let _ref_order = rg_git::ref_updates::RefUpdateGuard::acquire(&old_path).await;
    let _ref_safety = super::ref_safety::lock_repositories(&[repo_id]).await;

    let txn = db.begin().await?;
    // Lock the row and re-read inside the transaction. Retry short SQLite
    // busy contention the same way settings updates do.
    let mut attempts = 0u32;
    loop {
        let result = rg_db::entities::repository::Entity::update_many()
            .col_expr(
                rg_db::entities::repository::Column::Id,
                sea_orm::sea_query::Expr::col(rg_db::entities::repository::Column::Id),
            )
            .filter(rg_db::entities::repository::Column::Id.eq(repo_id))
            .filter(rg_db::entities::repository::Column::DeletedAt.is_null())
            .exec(&txn)
            .await;
        match result {
            Ok(_) => break,
            Err(error) if rg_db::is_sqlite_busy(&error) && attempts < 50 => {
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(error) => {
                let _ = txn.rollback().await;
                return Err(error.into());
            }
        }
    }
    let fresh = rg_db::entities::repository::Entity::find_by_id(repo_id)
        .filter(rg_db::entities::repository::Column::DeletedAt.is_null())
        .one(&txn)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    if fresh.owner_id != expected_owner_id
        || fresh.org_id != expected_org_id
        || fresh.name != route_name
    {
        let _ = txn.rollback().await;
        return Err(CoreError::conflict(
            "repository identity changed; resolve it again",
        ));
    }
    if settings_version(&fresh) != expected_version {
        let _ = txn.rollback().await;
        return Err(CoreError::conflict(
            "repository settings changed; reload before renaming",
        ));
    }
    let mut active: RepoActiveModel = fresh.into();
    active.name = Set(new_name.to_string());
    active.updated_at = Set(Utc::now());
    if let Err(error) = active.update(&txn).await {
        let _ = txn.rollback().await;
        return Err(name_conflict_or_internal(
            error.into(),
            format!("repository '{}' already exists", new_name),
            "failed to rename repository",
        ));
    }
    // Move the bare repository before committing; if this fails the
    // transaction rolls back and the old route still exists untouched.
    if let Err(error) = std::fs::rename(&old_path, &new_path) {
        let _ = txn.rollback().await;
        return Err(CoreError::internal(format!(
            "failed to move repository directory: {error}"
        )));
    }
    if let Err(error) = txn.commit().await {
        // Restore the directory so disk and database agree again.
        if let Err(rollback) = std::fs::rename(&new_path, &old_path) {
            tracing::error!(
                from = %new_path.display(),
                to = %old_path.display(),
                error = %rollback,
                "failed to roll the repository directory back after a failed rename commit; manual cleanup required"
            );
        }
        return Err(error.into());
    }
    invalidate_perm_cache_repo(repo_id);
    let updated = repo_ops::find_by_id(db, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found after rename"))?;
    // Keep the metadata search index in sync (best effort, like create).
    let backend = db.get_database_backend();
    let fts_sql =
        crate::search::dialect::metadata_fts_upsert_sql(backend, "repos_fts", "name, description");
    let description = updated.description.as_deref().unwrap_or("");
    if let Err(error) = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            backend,
            rg_db::prepare_sql(backend, &fts_sql),
            [
                updated.id.into(),
                updated.name.as_str().into(),
                description.into(),
            ],
        ))
        .await
    {
        tracing::warn!(repo_id = updated.id, error = %error, "failed to update repos_fts index after rename");
    }
    Ok(updated)
}

/// Outcome of fast-forwarding a fork branch from its upstream.
#[derive(Debug, Clone)]
pub struct ForkSyncResult {
    pub source_repo_id: i64,
    pub source_repository: String,
    pub target_repo_id: i64,
    pub target_repository: String,
    pub branch: String,
    pub status: &'static str,
    pub source_sha: String,
    pub previous_sha: Option<String>,
    pub target_sha: String,
}

/// Sync a fork branch from its upstream (`origin_repo_id`).
///
/// Fast-forward only: the fork branch is never overwritten when the two
/// histories have diverged, when the upstream does not contain the fork tip,
/// or when branch protection on the fork refuses a direct update. No ref is
/// touched on refusal. A mirror's upstream refresh is a different feature and
/// is never used here.
#[allow(clippy::too_many_arguments)]
pub async fn sync_fork(
    db: &DatabaseConnection,
    actor_id: i64,
    target_repo_id: i64,
    route_owner_id: i64,
    route_org_id: Option<i64>,
    route_name: &str,
    requested_branch: Option<&str>,
    repo_root: &std::path::Path,
) -> CoreResult<ForkSyncResult> {
    let _lifecycle = lifecycle_lock().lock().await;
    let target = repo_ops::find_by_id(db, target_repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    if target.owner_id != route_owner_id
        || target.org_id != route_org_id
        || target.name != route_name
    {
        return Err(CoreError::conflict(
            "repository identity changed; resolve it again",
        ));
    }
    if !can_write_repo(db, &target, Some(actor_id)).await? {
        if target.archived {
            return Err(CoreError::forbidden("repository is archived"));
        }
        return Err(CoreError::forbidden("write access denied"));
    }
    let source_id = target
        .origin_repo_id
        .ok_or_else(|| CoreError::invalid_input("repository is not a fork"))?;
    let source = repo_ops::find_by_id(db, source_id)
        .await?
        .ok_or_else(|| CoreError::conflict("upstream repository is not available"))?;
    if source.id == target.id {
        return Err(CoreError::invalid_input("repository is not a fork"));
    }
    if !can_read_repo(db, &source, Some(actor_id)).await? {
        return Err(CoreError::forbidden("cannot read upstream repository"));
    }
    let branch = requested_branch
        .unwrap_or(target.default_branch.as_str())
        .to_string();
    validate_branch_name(&branch)?;
    if branch != target.default_branch && requested_branch.is_none() {
        return Err(CoreError::invalid_input("invalid branch"));
    }

    let source_path = repository_disk_path(db, &source, repo_root).await?;
    let target_path = repository_disk_path(db, &target, repo_root).await?;
    if !source_path.exists() || !target_path.exists() {
        return Err(CoreError::internal("repository storage missing on disk"));
    }
    let source_ref = format!("refs/heads/{branch}");
    let target_ref = format!("refs/heads/{branch}");
    let source_sha = rg_git::ops::try_rev_parse(&source_path, &source_ref)
        .map_err(|error| CoreError::internal(format!("failed to read upstream branch: {error}")))?
        .ok_or_else(|| CoreError::not_found(format!("upstream branch '{branch}' not found")))?;
    let previous_sha = rg_git::ops::try_rev_parse(&target_path, &target_ref)
        .map_err(|error| CoreError::internal(format!("failed to read fork branch: {error}")))?;

    let target_label = format!("{}/{}", owner_namespace(db, &target).await?, target.name);
    let source_label = format!("{}/{}", owner_namespace(db, &source).await?, source.name);

    // Branch protection on the fork (the target branch being updated): the
    // same verdict as a direct push by this actor.
    let rules = crate::branch_protection::organization::all_for_repo(db, target.id).await?;
    let refname = format!("refs/heads/{branch}");
    let matching: Vec<_> = rules
        .into_iter()
        .filter(|rule| crate::branch_protection::service::rule_matches_ref(rule, &refname))
        .collect();
    if let Some((_, message)) =
        crate::branch_protection::service::direct_push_rejections(&matching, Some(actor_id))
            .into_iter()
            .next()
    {
        return Err(CoreError::conflict(format!(
            "branch protection prevents syncing branch '{branch}': {message}"
        )));
    }
    if matching.iter().any(|rule| rule.require_signed_commits) {
        return Err(CoreError::conflict(format!(
            "branch protection prevents syncing branch '{branch}': branch requires cryptographically signed commits"
        )));
    }

    let result = |status: &'static str,
                  previous_sha: Option<String>,
                  target_sha: String,
                  source_sha: &str| ForkSyncResult {
        source_repo_id: source.id,
        source_repository: source_label.clone(),
        target_repo_id: target.id,
        target_repository: target_label.clone(),
        branch: branch.clone(),
        status,
        source_sha: source_sha.to_string(),
        previous_sha,
        target_sha,
    };

    if previous_sha.as_deref() == Some(source_sha.as_str()) {
        return Ok(result(
            "up_to_date",
            previous_sha,
            source_sha.clone(),
            &source_sha,
        ));
    }

    // Copy objects reachable from the upstream tip that the fork lacks. This
    // only adds loose/packed objects; no ref moves yet.
    let src_for_copy = source_path.clone();
    let tip_for_copy = source_sha.clone();
    let dst_for_copy = target_path.clone();
    tokio::task::spawn_blocking(move || {
        rg_git::ops::copy_objects_from_source(&src_for_copy, &tip_for_copy, &dst_for_copy)
    })
    .await
    .map_err(|error| CoreError::internal(format!("fork sync object copy task failed: {error}")))?
    .map_err(|error| CoreError::internal(format!("fork sync object copy failed: {error}")))?;

    let Some(previous) = previous_sha.clone() else {
        // Target branch does not exist yet: create it from the upstream tip,
        // guarded so a concurrent creation is not overwritten.
        let repo = gix::open(&target_path)
            .map_err(|error| CoreError::internal(format!("failed to open fork: {error}")))?;
        let full_name: gix::refs::FullName = target_ref
            .clone()
            .try_into()
            .map_err(|error| CoreError::internal(format!("invalid branch ref: {error}")))?;
        use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
        repo.edit_reference(RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: "fork sync: fast-forward from upstream".into(),
                },
                expected: PreviousValue::MustNotExist,
                new: gix::refs::Target::Object(
                    gix::hash::ObjectId::from_hex(source_sha.as_bytes()).map_err(|error| {
                        CoreError::internal(format!("invalid upstream sha: {error}"))
                    })?,
                ),
            },
            name: full_name,
            deref: false,
        })
        .map_err(|_| CoreError::conflict("fork branch changed during sync; retry"))?;
        return Ok(result("synced", None, source_sha.clone(), &source_sha));
    };

    // Decide the relationship in the fork (which now has the upstream objects).
    let target_is_ancestor =
        rg_git::merge_analysis::is_ancestor(&target_path, &previous, &source_sha).map_err(
            |error| CoreError::internal(format!("failed to compare histories: {error}")),
        )?;
    if !target_is_ancestor {
        let source_is_ancestor =
            rg_git::merge_analysis::is_ancestor(&target_path, &source_sha, &previous).map_err(
                |error| CoreError::internal(format!("failed to compare histories: {error}")),
            )?;
        if source_is_ancestor {
            return Ok(result(
                "ahead",
                Some(previous.clone()),
                previous,
                &source_sha,
            ));
        }
        return Err(CoreError::conflict(
            "fork and upstream branches have diverged; refusing to overwrite the fork branch",
        ));
    }
    rg_git::merge_analysis::update_ref_expecting(
        &target_path,
        &target_ref,
        &source_sha,
        &previous,
        "fork sync: fast-forward from upstream",
    )
    .map_err(|_| CoreError::conflict("fork branch changed during sync; retry"))?;
    Ok(result(
        "synced",
        Some(previous),
        source_sha.clone(),
        &source_sha,
    ))
}

async fn owner_namespace(
    db: &DatabaseConnection,
    repo: &rg_db::entities::repository::Model,
) -> CoreResult<String> {
    if let Some(org_id) = repo.org_id {
        return Ok(rg_db::ops::org_ops::get_org(db, org_id)
            .await?
            .ok_or_else(|| CoreError::not_found("repository owner organization not found"))?
            .name);
    }
    Ok(rg_db::ops::user_ops::find_by_id(db, repo.owner_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository owner not found"))?
        .username)
}

/// Transfer a repository to a new owner (see the authorization rules below:
/// organization admins move org repos; the destination must be the actor's own
/// account or an organization they belong to).
pub async fn transfer_repo(
    db: &DatabaseConnection,
    user_id: i64,
    owner: &str,
    repo_name: &str,
    new_owner: &str,
    repo_root: &std::path::Path,
) -> CoreResult<rg_db::entities::repository::Model> {
    let _lifecycle = lifecycle_lock().lock().await;
    let repo = find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    let _ref_safety = super::ref_safety::lock_repositories(&[repo.id]).await;

    // Who may move the repository out of where it is now.
    //
    // For an organization repository `owner_id` is merely the member who
    // created it. Authorizing on it let any member who once created a repo take
    // the organization's code into their own account; it is the organization's
    // administrators who decide where org repositories live.
    match repo.org_id {
        Some(org_id) => {
            if !crate::org::can_admin_org(db, org_id, user_id).await? {
                return Err(CoreError::forbidden(
                    "only organization owners and admins can transfer an organization repository",
                ));
            }
        }
        None => {
            if repo.owner_id != user_id {
                return Err(CoreError::forbidden("only repository owner can transfer"));
            }
        }
    }

    let (new_owner_id, new_org_id, new_owner_name) = resolve_owner(db, new_owner).await?;
    // Neither end of a transfer may be an agent: agents own nothing.
    crate::agent::ensure_human(db, user_id).await?;
    crate::agent::ensure_human(db, new_owner_id).await?;

    // Who may move a repository *into* the destination. A transfer lands data
    // and a name in someone else's namespace, so it needs the destination's
    // consent; without an accept/decline flow that is approximated by:
    //  - an organization: the actor must belong to it (the bar for creating a
    //    repository there);
    //  - a user: only the actor themself (reclaiming a repo into their own
    //    namespace). Pushing a repository into another person's account
    //    unasked is refused.
    match new_org_id {
        Some(org_id) => {
            let org = rg_db::ops::org_ops::get_org(db, org_id)
                .await?
                .ok_or_else(|| CoreError::not_found("destination organization not found"))?;
            let belongs = org.owner_id == user_id
                || rg_db::ops::org_ops::is_org_member(db, org_id, user_id).await?;
            if !belongs {
                return Err(CoreError::forbidden(
                    "you must be a member of the destination organization to transfer a repository into it",
                ));
            }
        }
        None => {
            if new_owner_id != user_id {
                return Err(CoreError::forbidden(
                    "a repository can only be transferred to your own account or to an organization you belong to",
                ));
            }
        }
    }

    // The destination namespace is the organization when transferring to one;
    // `new_owner_id` is then merely the org's owner user, whose *personal*
    // repositories are irrelevant (the old check looked at those).
    if repo_name_taken(db, new_owner_id, new_org_id, repo_name).await? {
        return Err(CoreError::conflict(format!(
            "repository '{}' already exists at destination",
            repo_name
        )));
    }

    check_shared_namespace_path(db, owner, repo.org_id, &repo.name).await?;
    let old_path = repo_root.join(format!("{}/{}.git", owner, repo_name));
    let new_path = repo_root.join(format!("{}/{}.git", new_owner_name, repo_name));
    // Leftover data of an earlier delete must not block (or be overwritten by)
    // the move; it is set aside, never removed.
    quarantine_leftover_dir(
        db,
        &new_path,
        repo_root,
        &new_owner_name,
        new_owner_id,
        new_org_id,
        repo_name,
    )
    .await?;
    std::fs::create_dir_all(
        new_path
            .parent()
            .context("new path has no parent directory")?,
    )
    .with_context(|| format!("failed to create directory: {:?}", new_path.parent()))?;
    std::fs::rename(&old_path, &new_path).with_context(|| {
        format!(
            "failed to move repository from {:?} to {:?}",
            old_path, new_path
        )
    })?;

    // The directory has moved; if the DB update fails the repository would be
    // stranded at the new path while the DB still points the old owner at it,
    // so move it back before returning the error.
    if let Err(error) = repo_ops::update_owner(db, repo.id, new_owner_id, new_org_id).await {
        if let Err(rollback) = std::fs::rename(&new_path, &old_path) {
            tracing::error!(
                from = %new_path.display(),
                to = %old_path.display(),
                error = %rollback,
                "failed to roll the repository directory back after a failed transfer; manual cleanup required"
            );
        }
        return Err(name_conflict_or_internal(
            error,
            format!("repository '{}' already exists at destination", repo_name),
            "failed to update repository ownership (directory rolled back)",
        ));
    }
    // Ownership (and thus who can read/write) changed — drop cached decisions.
    invalidate_perm_cache_repo(repo.id);

    repo_ops::find_by_id(db, repo.id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found after transfer"))
}

// ── Commit Status ──────────────────────────────────────────────────────

/// Create a commit status. Validates that state is one of: pending, success, failure, error.
#[allow(clippy::too_many_arguments)]
pub async fn create_commit_status(
    db: &DatabaseConnection,
    repo_id: i64,
    sha: &str,
    state: &str,
    context: &str,
    description: Option<&str>,
    target_url: Option<&str>,
    creator_id: i64,
) -> CoreResult<rg_db::entities::commit_status::Model> {
    ensure_repo_writable(db, repo_id).await?;
    let valid_states = ["pending", "success", "failure", "error"];
    if !valid_states.contains(&state) {
        return Err(CoreError::invalid_input(format!(
            "invalid commit status state: '{}', must be one of: {:?}",
            state, valid_states
        )));
    }

    let now = Utc::now();
    let model = rg_db::entities::commit_status::ActiveModel {
        repo_id: sea_orm::Set(repo_id),
        sha: sea_orm::Set(sha.to_string()),
        state: sea_orm::Set(state.to_string()),
        context: sea_orm::Set(context.to_string()),
        description: sea_orm::Set(description.map(str::to_string)),
        target_url: sea_orm::Set(target_url.map(str::to_string)),
        creator_id: sea_orm::Set(creator_id),
        created_at: sea_orm::Set(now),
        updated_at: sea_orm::Set(now),
        ..Default::default()
    };

    store_commit_status(db, repo_id, sha, context, model).await
}

/// Store a status and its repository event atomically. Callers enforce their
/// existing authorization and validation before calling this function.
pub async fn store_commit_status(
    db: &DatabaseConnection,
    repo_id: i64,
    sha: &str,
    context: &str,
    model: rg_db::entities::commit_status::ActiveModel,
) -> CoreResult<rg_db::entities::commit_status::Model> {
    let txn = db.begin().await?;
    let status =
        rg_db::ops::commit_status_ops::create_or_update(&txn, repo_id, sha, context, model).await?;
    let payload = serde_json::json!({"status_id": status.id, "sha": status.sha, "context": status.context, "state": status.state, "creator_id": status.creator_id});
    crate::webhook::service::record_event_in_txn(&txn, repo_id, "commit_status.changed", &payload)
        .await?;
    txn.commit().await?;
    if let Err(error) =
        crate::webhook::service::deliver_event(db, repo_id, "commit_status.changed", &payload).await
    {
        tracing::warn!(%error, "failed to deliver commit status event");
    }
    Ok(status)
}

/// List all statuses for a commit SHA in a repository.
pub async fn list_commit_statuses(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    sha: &str,
) -> CoreResult<Vec<rg_db::entities::commit_status::Model>> {
    let repo = find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    Ok(rg_db::ops::commit_status_ops::list_by_sha(db, repo.id, sha).await?)
}

/// Get the combined status for a commit SHA.
/// Returns "failure" if any failure, "pending" if any pending, "success" otherwise.
pub async fn get_combined_status(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    sha: &str,
) -> CoreResult<serde_json::Value> {
    combined_status_with_ci(db, owner, repo_name, sha, false).await
}

/// Opt in to the latest native pipeline without changing legacy status clients.
pub async fn combined_status_with_ci(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    sha: &str,
    include_ci: bool,
) -> CoreResult<serde_json::Value> {
    let repo = find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;

    // Compute the summary and rows from one snapshot. An update between
    // separate count and list queries could otherwise report a false pass.
    let external = rg_db::ops::commit_status_ops::list_by_sha(db, repo.id, sha).await?;
    let mut statuses: Vec<_> = external.iter().map(|s| serde_json::json!(s)).collect();
    if include_ci {
        if let Some(run) = rg_db::ops::pipeline_ops::list_by_repo_and_commit(db, repo.id, sha, 1)
            .await?
            .first()
        {
            let state = match run.status.as_str() {
                "success" => "success",
                "running" | "pending" | "queued" | "manual" | "waiting_approval" | "blocked" => {
                    "pending"
                }
                _ => "failure",
            };
            statuses.push(serde_json::json!({
                "context": "IronForge CI", "pipeline_id": run.id, "sha": sha,
                "state":state, "description":format!("#{} {}",run.id,run.status),
            }));
        }
    }
    let combined = if statuses
        .iter()
        .any(|s| matches!(s["state"].as_str(), Some("failure" | "error")))
    {
        "failure"
    } else if statuses.is_empty() || statuses.iter().any(|s| s["state"] == "pending") {
        "pending"
    } else {
        "success"
    };
    Ok(serde_json::json!({
        "state": combined,
        "sha": sha,
        "total_count": statuses.len(),
        "statuses": statuses
    }))
}

// ── Watch Notifications ────────────────────────────────────────────────

/// Notify watchers of a push event to a repository.
/// This should be called from the push handler after a successful push.
pub async fn notify_watchers_push(
    db: &DatabaseConnection,
    repo_id: i64,
    repo_name: &str,
    pusher_name: &str,
    ref_name: &str,
) -> CoreResult<()> {
    crate::notification::notify_watchers(
        db,
        repo_id,
        pusher_name,
        &format!("New push to {}", repo_name),
        "push",
        Some(format!("{} pushed to {}", pusher_name, ref_name)),
    )
    .await
}

/// Classify a failure from the branch-protection direct-commit check.
///
/// A rule rejection is a permission problem (`Forbidden`); a database failure
/// while loading the rules is an internal fault and must not be reported to
/// the caller as "forbidden". Accepts either an `anyhow::Error` or a
/// [`CoreError`] so it keeps working while that service is being migrated.
fn direct_commit_error(error: impl Into<anyhow::Error>) -> CoreError {
    let error: anyhow::Error = error.into();
    match error.downcast::<CoreError>() {
        Ok(core) => core,
        Err(error) if error.downcast_ref::<sea_orm::DbErr>().is_some() => {
            CoreError::Internal(error)
        }
        Err(error) => CoreError::forbidden(error.to_string()),
    }
}

/// The database knows the repository but its bare repository is gone from
/// disk. That is a server-side inconsistency, not a missing resource for the
/// caller, and the filesystem path must never reach the client.
fn missing_repo_storage(repo_path: &std::path::Path) -> CoreError {
    CoreError::internal(format!(
        "repository storage missing on disk: {}",
        repo_path.display()
    ))
}

/// Reject branch names that cannot form a valid `refs/heads/<branch>` ref.
fn validate_branch_name(branch: &str) -> CoreResult<()> {
    if branch.is_empty() || gix::refs::FullName::try_from(format!("refs/heads/{branch}")).is_err() {
        return Err(CoreError::invalid_input(format!(
            "invalid branch name: {branch}"
        )));
    }
    Ok(())
}

/// Reject file paths that are empty, absolute, or contain `.`/`..`/empty
/// components or NUL bytes.
fn validate_repo_file_path(file_path: &str) -> CoreResult<()> {
    let path = std::path::Path::new(file_path);
    if file_path.contains('\0')
        || path.as_os_str().is_empty()
        || path.is_absolute()
        || file_path.ends_with('/')
        || file_path.contains("//")
        || path
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(CoreError::invalid_input(format!(
            "invalid repository file path: {}",
            file_path.replace('\0', "")
        )));
    }
    Ok(())
}

/// Options for a server-side file commit beyond the file itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileCommitOptions<'a> {
    /// The tip the branch must be at. A different tip fails with
    /// [`FileCommitError::RefAdvanced`] instead of committing on top of work the
    /// caller has not seen. A branch that does not exist counts as a different
    /// tip.
    pub expected_tip: Option<&'a str>,
    /// Run every check and report what would happen, changing nothing.
    pub dry_run: bool,
}

/// What a file commit did, or (for a dry run) would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCommitReport {
    /// `true` when nothing was written.
    pub dry_run: bool,
    pub branch: String,
    /// The branch tip before the commit; `None` when the branch does not exist
    /// yet and the commit would create it from the default branch.
    pub tip_before: Option<String>,
    /// The commit actually written to the branch. Dry runs have no commit.
    pub commit_sha: Option<String>,
    /// Blob of the file before the change; `None` for a file being created.
    pub blob_before: Option<String>,
}

/// Why a file commit failed. Everything but [`Self::RefAdvanced`] is an
/// ordinary domain error.
#[derive(Debug)]
pub enum FileCommitError {
    /// The branch is not at `expected`; it is at `current` (`None`: missing).
    RefAdvanced {
        current: Option<String>,
        expected: String,
    },
    Core(CoreError),
}

impl From<CoreError> for FileCommitError {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

impl From<FileCommitError> for CoreError {
    fn from(error: FileCommitError) -> Self {
        match error {
            FileCommitError::Core(core) => core,
            FileCommitError::RefAdvanced { current, expected } => CoreError::conflict(format!(
                "branch is at {current:?}, not at the expected {expected}"
            )),
        }
    }
}

/// Fail with `RefAdvanced` unless the branch is at the expected tip. Returns the
/// current tip (`None` when the branch does not exist).
fn check_expected_tip(
    repo_path: &std::path::Path,
    branch: &str,
    expected: Option<&str>,
) -> Result<Option<String>, FileCommitError> {
    let tip = rg_git::ops::try_rev_parse(repo_path, &format!("refs/heads/{branch}"))
        .ok()
        .flatten();
    if let Some(expected) = expected {
        if tip.as_deref() != Some(expected) {
            return Err(FileCommitError::RefAdvanced {
                current: tip,
                expected: expected.to_string(),
            });
        }
    }
    Ok(tip)
}

/// Create or update a file in a repository.
///
/// This function:
/// 1. Creates a temp working directory
/// 2. Clones the bare repo
/// 3. Creates/updates the file
/// 4. Commits the change
/// 5. Pushes back to the bare repo
/// 6. Cleans up the temp directory
///
/// - `file_path`: Path within the repo (e.g., "README.md" or "docs/api.md")
/// - `content`: File content (UTF-8 string)
/// - `message`: Commit message
/// - `branch`: Target branch (default: repo's default branch)
/// - `sha`: Blob SHA of the file being updated (required for updates to prevent overwrites)
#[allow(clippy::too_many_arguments)]
pub async fn create_or_update_file(
    db: &DatabaseConnection,
    repo_id: i64,
    owner: &str,
    repo_name: &str,
    file_path: &str,
    content: &str,
    message: &str,
    branch: &str,
    sha: Option<&str>,
    author_name: &str,
    author_email: &str,
    repo_root: &std::path::Path,
    actor_id: Option<i64>,
) -> CoreResult<()> {
    create_or_update_file_with(
        db,
        repo_id,
        owner,
        repo_name,
        file_path,
        content,
        message,
        branch,
        sha,
        author_name,
        author_email,
        repo_root,
        actor_id,
        FileCommitOptions::default(),
    )
    .await
    .map(|_| ())
    .map_err(CoreError::from)
}

/// Scan the content a content-API commit would introduce and write the audit
/// trail for it. Returns the rejection message when a blocking rule matched.
///
/// The message (and every audit row) carries the path, the line and the rule
/// name only — the matched text never leaves the scanner.
pub(crate) async fn scan_commit_content(
    db: &DatabaseConnection,
    repo_id: i64,
    repo_label: &str,
    actor_id: Option<i64>,
    files: &[(&str, &[u8])],
) -> Option<String> {
    let report = scan_secrets(files);
    let details = secret_scan_details(&report);

    if let Some(message) = report.rejection_message() {
        record_secret_scan(
            db,
            repo_id,
            repo_label,
            actor_id,
            "repo.secret_scan_rejected",
            &details,
        )
        .await;
        return Some(message);
    }
    if !report.findings.is_empty() {
        record_secret_scan(
            db,
            repo_id,
            repo_label,
            actor_id,
            "repo.secret_scan_findings",
            &details,
        )
        .await;
    }
    if !report.skipped.is_empty() {
        record_secret_scan(
            db,
            repo_id,
            repo_label,
            actor_id,
            "repo.secret_scan_skipped",
            &details,
        )
        .await;
    }
    None
}

async fn record_secret_scan(
    db: &DatabaseConnection,
    repo_id: i64,
    repo_label: &str,
    actor_id: Option<i64>,
    action: &'static str,
    details: &str,
) {
    crate::audit::record(
        db,
        actor_id,
        None,
        action,
        Some("repo"),
        Some(repo_id),
        Some(repo_label),
        None,
        None,
        Some(details),
    )
    .await;
}

/// The scan itself, shared by the DB-backed and the sync commit paths.
fn scan_secrets(files: &[(&str, &[u8])]) -> rg_git::secret_scan::Report {
    rg_git::secret_scan::scan_files(files, &rg_git::secret_scan::AllowList::default_rules())
}

/// Serialise a scan report for the audit row: no matched text, ever.
fn secret_scan_details(report: &rg_git::secret_scan::Report) -> String {
    let findings: Vec<serde_json::Value> = report
        .findings
        .iter()
        .map(|finding| {
            serde_json::json!({
                "path": finding.path,
                "line": finding.line,
                "rule": finding.rule.name(),
            })
        })
        .collect();
    let skipped: Vec<String> = report.skipped.iter().map(|skip| skip.reason()).collect();
    serde_json::json!({
        "scanned_files": report.scanned_files,
        "findings": findings,
        "skipped": skipped,
    })
    .to_string()
}

/// [`create_or_update_file`] with an expected branch tip and a dry-run mode.
///
/// A dry run does the same validation, protection check, existence check and
/// blob-sha check as a real commit, in the same order, and stops before it
/// creates the branch or writes anything.
#[allow(clippy::too_many_arguments)]
pub async fn create_or_update_file_with(
    db: &DatabaseConnection,
    repo_id: i64,
    owner: &str,
    repo_name: &str,
    file_path: &str,
    content: &str,
    message: &str,
    branch: &str,
    sha: Option<&str>,
    author_name: &str,
    author_email: &str,
    repo_root: &std::path::Path,
    actor_id: Option<i64>,
    options: FileCommitOptions<'_>,
) -> Result<FileCommitReport, FileCommitError> {
    validate_branch_name(branch)?;
    validate_repo_file_path(file_path)?;
    ensure_repo_writable(db, repo_id)
        .await
        .map_err(FileCommitError::Core)?;

    // Secret scanning runs on the content this commit would introduce, before
    // anything is written. A hard rule refuses the commit (422 SECRET_DETECTED);
    // a warning-level rule only leaves an audit row. The error text names the
    // path and the rule, never the matched text.
    if let Some(message) = scan_commit_content(
        db,
        repo_id,
        &format!("{owner}/{repo_name}"),
        actor_id,
        &[(file_path, content.as_bytes())],
    )
    .await
    {
        return Err(CoreError::secret_detected(message).into());
    }

    // Branch protection must be enforced here (not only in the receive-pack
    // hook) so the REST contents API cannot bypass `require_pr` /
    // `require_signed_commits` with a plain POST.
    crate::branch_protection::service::check_direct_commit_allowed(db, repo_id, branch, actor_id)
        .await
        .map_err(direct_commit_error)?;

    let repo_path = repo_root.join(format!("{}/{}.git", owner, repo_name));

    if !repo_path.exists() {
        return Err(missing_repo_storage(&repo_path).into());
    }

    // A branch that does not exist yet is created from the default HEAD when the
    // commit is written, so until then the file checks look at HEAD: updating an
    // existing file on a new branch works, and "create" of a file that already
    // exists there is refused instead of silently overwriting it.
    let branch_ref = format!("refs/heads/{branch}");
    let lookup_ref = if rg_git::ops::try_rev_parse(&repo_path, &branch_ref)
        .ok()
        .flatten()
        .is_some()
    {
        branch_ref.as_str()
    } else {
        "HEAD"
    };

    // Verify the file SHA if this is an update (not a create)
    if let Some(expected_sha) = sha {
        // Check if the file exists and its current SHA matches
        let current_sha = get_file_sha(&repo_path, lookup_ref, file_path)?;
        if current_sha.is_none() {
            return Err(FileCommitError::Core(CoreError::not_found(format!(
                "file does not exist: {}",
                file_path
            ))));
        }
        if let Some(current) = current_sha {
            if current != expected_sha {
                return Err(FileCommitError::Core(CoreError::conflict(format!(
                    "file SHA mismatch: expected {}, got {}",
                    expected_sha, current
                ))));
            }
        }
    } else {
        // This is a create operation - check if file already exists
        let current_sha = get_file_sha(&repo_path, lookup_ref, file_path)?;
        if current_sha.is_some() {
            return Err(FileCommitError::Core(CoreError::conflict(format!(
                "file already exists: {} (use update with sha)",
                file_path
            ))));
        }
    }

    let tip_before = check_expected_tip(&repo_path, branch, options.expected_tip)?;
    let blob_before = get_file_sha(&repo_path, lookup_ref, file_path)?;
    if options.dry_run {
        return Ok(FileCommitReport {
            dry_run: true,
            branch: branch.to_string(),
            tip_before,
            commit_sha: None,
            blob_before,
        });
    }

    // gix-native direct commit — replaces the clone/add/commit/push
    // worktree chain (and its temp directory) entirely. The branch ref is
    // snapshotted before the write so a concurrent advance is rejected
    // (equivalent to the old fast-forward push guard).
    let mut tip_snapshot = tip_before.clone();
    if tip_snapshot.is_none() {
        // Mirror the old `checkout -b` fallback for repos where the branch
        // does not exist yet: branch from the current default HEAD.
        if let Some(head) = rg_git::ops::try_rev_parse(&repo_path, "HEAD")
            .ok()
            .flatten()
        {
            rg_git::ops::update_ref(
                &repo_path,
                &branch_ref,
                &head,
                "create branch via file edit",
            )
            .map_err(|error| CoreError::internal(format!("failed to create branch: {error}")))?;
            tip_snapshot = Some(head);
        }
    }
    let create_branch = tip_snapshot.is_none();
    let repo_dir = repo_path.clone();
    let branch_owned = branch.to_string();
    let file_path_owned = file_path.to_string();
    let content_bytes = content.as_bytes().to_vec();
    let message_owned = message.to_string();
    let author_name_owned = author_name.to_string();
    let author_email_owned = author_email.to_string();
    let expected_blob = sha.map(|value| value.to_string());
    let outcome = tokio::task::spawn_blocking(move || {
        rg_git::ops::commit_tree_edits(
            &repo_dir,
            &branch_owned,
            tip_snapshot.as_deref(),
            &[rg_git::ops::TreeEdit::SetFile {
                path: file_path_owned,
                content: content_bytes,
                expected_blob_sha: expected_blob,
            }],
            &message_owned,
            &author_name_owned,
            &author_email_owned,
            create_branch,
        )
    })
    .await
    .map_err(|error| CoreError::internal(format!("file commit task failed: {error}")))?
    .map_err(|error| CoreError::internal(format!("failed to commit file: {error}")))?;
    let commit_sha = match outcome {
        rg_git::ops::CommitTreeOutcome::Committed(sha) => sha,
        rg_git::ops::CommitTreeOutcome::TipAdvanced { actual } => {
            // The branch moved between the check above and the write. When the
            // caller named a tip, say so with the same typed error.
            return Err(match options.expected_tip {
                Some(expected) => FileCommitError::RefAdvanced {
                    current: actual,
                    expected: expected.to_string(),
                },
                None => FileCommitError::Core(CoreError::conflict(format!(
                    "branch head changed while committing (now at {actual:?})"
                ))),
            });
        }
    };

    tracing::info!(
        repo = %repo_name,
        file = %file_path,
        branch = %branch,
        "file created/updated successfully"
    );

    Ok(FileCommitReport {
        dry_run: false,
        branch: branch.to_string(),
        tip_before,
        commit_sha: Some(commit_sha),
        blob_before,
    })
}

#[derive(Debug, Clone)]
pub struct FileUpdate {
    pub path: String,
    pub content: String,
    pub expected_blob_sha: String,
}

/// Update multiple existing files and publish them as one commit.
///
/// The branch head and every touched blob are checked before writing. The
/// normal fast-forward push is the final concurrency guard if the branch moves
/// after those checks.
#[allow(clippy::too_many_arguments)]
pub fn update_files_in_commit(
    owner: &str,
    repo_name: &str,
    branch: &str,
    expected_head_sha: &str,
    updates: &[FileUpdate],
    message: &str,
    author_name: &str,
    author_email: &str,
    repo_root: &std::path::Path,
) -> CoreResult<String> {
    if updates.is_empty() {
        return Err(CoreError::invalid_input(
            "at least one file update is required",
        ));
    }
    let repo_path = repo_root.join(format!("{owner}/{repo_name}.git"));
    if !repo_path.exists() {
        return Err(missing_repo_storage(&repo_path));
    }

    let mut unique_paths = HashSet::new();
    for update in updates {
        let path = std::path::Path::new(&update.path);
        if path.as_os_str().is_empty()
            || path.is_absolute()
            || path
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(CoreError::invalid_input(format!(
                "invalid repository file path: {}",
                update.path
            )));
        }
        if !unique_paths.insert(update.path.as_str()) {
            return Err(CoreError::conflict(format!(
                "duplicate file update: {}",
                update.path
            )));
        }
    }

    // Same rule set as the single-file route. This path has no database
    // handle, so an audit row for it cannot be written here; the transport
    // records the request and the rejection reaches the client either way.
    let scanned: Vec<(&str, &[u8])> = updates
        .iter()
        .map(|update| (update.path.as_str(), update.content.as_bytes()))
        .collect();
    let report = scan_secrets(&scanned);
    if let Some(message) = report.rejection_message() {
        return Err(CoreError::secret_detected(message));
    }
    if !report.findings.is_empty() {
        tracing::warn!(
            findings = report.findings.len(),
            "secret scan flagged file updates without blocking them"
        );
    }

    // gix-native direct commit — replaces the clone/add/commit/push chain.
    // The expected head acts as the optimistic-concurrency guard (the old
    // fast-forward push rejection).
    let edits: Vec<rg_git::ops::TreeEdit> = updates
        .iter()
        .map(|update| rg_git::ops::TreeEdit::SetFile {
            path: update.path.clone(),
            content: update.content.as_bytes().to_vec(),
            expected_blob_sha: Some(update.expected_blob_sha.clone()),
        })
        .collect();
    match rg_git::ops::commit_tree_edits(
        &repo_path,
        branch,
        Some(expected_head_sha),
        &edits,
        message,
        author_name,
        author_email,
        false,
    ) {
        Ok(rg_git::ops::CommitTreeOutcome::Committed(sha)) => Ok(sha),
        Ok(rg_git::ops::CommitTreeOutcome::TipAdvanced { actual }) => Err(CoreError::conflict(
            format!("branch head changed: expected {expected_head_sha}, got {actual:?}"),
        )),
        Err(error) => Err(CoreError::internal(format!(
            "failed to commit file updates: {error}"
        ))),
    }
}

/// Delete a file from a repository.
///
/// Similar to `create_or_update_file()`, but removes the file instead.
#[allow(clippy::too_many_arguments)]
pub async fn delete_file(
    db: &DatabaseConnection,
    repo_id: i64,
    owner: &str,
    repo_name: &str,
    file_path: &str,
    message: &str,
    branch: &str,
    sha: &str,
    author_name: &str,
    author_email: &str,
    repo_root: &std::path::Path,
    actor_id: Option<i64>,
) -> CoreResult<()> {
    delete_file_with(
        db,
        repo_id,
        owner,
        repo_name,
        file_path,
        message,
        branch,
        sha,
        author_name,
        author_email,
        repo_root,
        actor_id,
        FileCommitOptions::default(),
    )
    .await
    .map(|_| ())
    .map_err(CoreError::from)
}

/// [`delete_file`] with an expected branch tip and a dry-run mode; see
/// [`create_or_update_file_with`].
#[allow(clippy::too_many_arguments)]
pub async fn delete_file_with(
    db: &DatabaseConnection,
    repo_id: i64,
    owner: &str,
    repo_name: &str,
    file_path: &str,
    message: &str,
    branch: &str,
    sha: &str,
    author_name: &str,
    author_email: &str,
    repo_root: &std::path::Path,
    actor_id: Option<i64>,
    options: FileCommitOptions<'_>,
) -> Result<FileCommitReport, FileCommitError> {
    validate_branch_name(branch)?;
    validate_repo_file_path(file_path)?;
    ensure_repo_writable(db, repo_id)
        .await
        .map_err(FileCommitError::Core)?;

    // See `create_or_update_file`: the contents API must not bypass branch
    // protection.
    crate::branch_protection::service::check_direct_commit_allowed(db, repo_id, branch, actor_id)
        .await
        .map_err(direct_commit_error)?;

    let repo_path = repo_root.join(format!("{}/{}.git", owner, repo_name));

    if !repo_path.exists() {
        return Err(missing_repo_storage(&repo_path).into());
    }

    // Verify the file SHA to prevent accidental deletes
    let current_sha = get_file_sha(&repo_path, &format!("refs/heads/{branch}"), file_path)?;
    if current_sha.is_none() {
        return Err(FileCommitError::Core(CoreError::not_found(format!(
            "file does not exist: {}",
            file_path
        ))));
    }
    if let Some(current) = current_sha {
        if current != sha {
            return Err(FileCommitError::Core(CoreError::conflict(format!(
                "file SHA mismatch: expected {}, got {}",
                sha, current
            ))));
        }
    }

    let tip_before = check_expected_tip(&repo_path, branch, options.expected_tip)?;
    if options.dry_run {
        return Ok(FileCommitReport {
            dry_run: true,
            branch: branch.to_string(),
            tip_before,
            commit_sha: None,
            blob_before: Some(sha.to_string()),
        });
    }

    // gix-native direct commit — replaces the clone/rm/commit/push chain.
    let tip_snapshot = tip_before.clone();
    let repo_dir = repo_path.clone();
    let branch_owned = branch.to_string();
    let file_path_owned = file_path.to_string();
    let message_owned = message.to_string();
    let author_name_owned = author_name.to_string();
    let author_email_owned = author_email.to_string();
    let outcome = tokio::task::spawn_blocking(move || {
        rg_git::ops::commit_tree_edits(
            &repo_dir,
            &branch_owned,
            tip_snapshot.as_deref(),
            &[rg_git::ops::TreeEdit::RemoveFile {
                path: file_path_owned,
            }],
            &message_owned,
            &author_name_owned,
            &author_email_owned,
            false,
        )
    })
    .await
    .map_err(|error| CoreError::internal(format!("file deletion task failed: {error}")))?
    .map_err(|error| CoreError::internal(format!("failed to delete file: {error}")))?;
    let commit_sha = match outcome {
        rg_git::ops::CommitTreeOutcome::Committed(sha) => sha,
        rg_git::ops::CommitTreeOutcome::TipAdvanced { actual } => {
            return Err(match options.expected_tip {
                Some(expected) => FileCommitError::RefAdvanced {
                    current: actual,
                    expected: expected.to_string(),
                },
                None => FileCommitError::Core(CoreError::conflict(format!(
                    "branch head changed while deleting (now at {actual:?})"
                ))),
            });
        }
    };

    tracing::info!(
        repo = %repo_name,
        file = %file_path,
        branch = %branch,
        "file deleted successfully"
    );

    Ok(FileCommitReport {
        dry_run: false,
        branch: branch.to_string(),
        tip_before,
        commit_sha: Some(commit_sha),
        blob_before: Some(sha.to_string()),
    })
}

// ── Batch file commit ────────────────────────────────────────────────

/// One path-level change inside a [`commit_batch`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchEdit {
    /// Create or replace a file. `expected_blob_sha`: some = update (the blob
    /// must still match), none = create (the path must be free).
    Create { path: String, content: String },
    Update {
        path: String,
        content: String,
        expected_blob_sha: String,
    },
    Delete {
        path: String,
        expected_blob_sha: String,
    },
    /// Move a file, keeping its content and mode. `expected_blob_sha` pins the
    /// content the caller last saw.
    Move {
        from: String,
        to: String,
        expected_blob_sha: String,
    },
}

impl BatchEdit {
    /// The path this edit writes to.
    pub fn target(&self) -> &str {
        match self {
            BatchEdit::Create { path, .. }
            | BatchEdit::Update { path, .. }
            | BatchEdit::Delete { path, .. } => path,
            BatchEdit::Move { to, .. } => to,
        }
    }

    /// The path this edit reads. For a move the source, otherwise the target.
    fn source(&self) -> &str {
        match self {
            BatchEdit::Move { from, .. } => from,
            other => other.target(),
        }
    }

    fn is_remove(&self) -> bool {
        matches!(self, BatchEdit::Delete { .. })
    }
}

/// What a batch commit checks: everything, or nothing if `dry_run`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BatchCommitOptions<'a> {
    /// The tip the branch must be at. **Not** defaulted to HEAD: a batch is for
    /// agents replaying a plan, and an unpinned batch would silently commit on
    /// top of whatever landed meanwhile. A branch that does not exist counts as
    /// a different tip.
    pub expected_tip: &'a str,
    /// Check and report, write nothing.
    pub dry_run: bool,
}

/// What a batch commit did, or (for a dry run) would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCommitReport {
    pub dry_run: bool,
    pub branch: String,
    /// The branch tip before the commit.
    pub tip_before: String,
    /// The single commit carrying every edit; `None` for a dry run.
    pub commit_sha: Option<String>,
    /// One entry per edit, in request order: the operation, the paths, and the
    /// blob the path held before (`None` when the path was free or is being
    /// deleted).
    pub files: Vec<BatchCommitFile>,
}

/// One edit as it was applied (or would be).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCommitFile {
    /// `create` | `update` | `delete` | `move`.
    pub operation: &'static str,
    /// `None` for an edit that only has one path.
    pub from: Option<String>,
    pub path: String,
    pub blob_before: Option<String>,
}

/// Why a batch commit failed. Everything but the two typed variants is an
/// ordinary domain error.
#[derive(Debug)]
pub enum BatchCommitError {
    /// The branch is not at `expected`; it is at `current` (`None`: missing).
    RefAdvanced {
        current: Option<String>,
        expected: String,
    },
    /// The edits contradict each other.
    PathConflict {
        reason: String,
    },
    Core(CoreError),
}

impl From<CoreError> for BatchCommitError {
    fn from(error: CoreError) -> Self {
        // A ref that moved during the write is the same answer as one that had
        // already moved when the batch was checked.
        if let CoreError::Conflict(message) = &error {
            if let Some((current, expected)) = message
                .strip_prefix(REF_ADVANCED_TAG)
                .and_then(|rest| rest.split_once('\u{1}'))
            {
                return Self::RefAdvanced {
                    current: (!current.is_empty()).then(|| current.to_string()),
                    expected: expected.to_string(),
                };
            }
        }
        Self::Core(error)
    }
}

impl From<BatchCommitError> for CoreError {
    fn from(error: BatchCommitError) -> Self {
        match error {
            BatchCommitError::Core(core) => core,
            BatchCommitError::PathConflict { reason } => CoreError::conflict(reason),
            BatchCommitError::RefAdvanced { current, expected } => CoreError::conflict(format!(
                "{REF_ADVANCED_TAG}{}{MOVE_SEP}{expected}",
                current.unwrap_or_default()
            )),
        }
    }
}

/// Marks a conflict message as a moved branch, so [`BatchCommitError`] can
/// recognise it after it has been through `CoreError`. Not part of the API
/// contract: the HTTP layer turns it into `reason: REF_ADVANCED`.
const REF_ADVANCED_TAG: &str = "\u{1}ref-advanced\u{1}";
const MOVE_SEP: char = '\u{1}';

/// Commit a set of file edits to one branch as **one** commit, or as none.
///
/// Every edit is checked before the first object is written: the branch tip,
/// each blob sha the caller pinned, path validity and the edits' consistency
/// with each other. Then a single commit is built and the branch is moved once,
/// guarded on the tip read at the start. A failure at any step leaves the
/// branch exactly where it was — that is the whole point of a batch, and it is
/// what a caller replaying an agent's plan relies on.
///
/// A `move` whose destinations overlap its sources is refused as
/// `PathConflict` rather than ordered: a tree edit batch has no ordering the
/// caller could rely on, so "a→b, b→a" is reported instead of guessed at.
#[allow(clippy::too_many_arguments)]
pub async fn commit_batch(
    db: &DatabaseConnection,
    repo_id: i64,
    owner: &str,
    repo_name: &str,
    branch: &str,
    edits: &[BatchEdit],
    message: &str,
    author_name: &str,
    author_email: &str,
    repo_root: &std::path::Path,
    actor_id: Option<i64>,
    options: BatchCommitOptions<'_>,
) -> Result<BatchCommitReport, BatchCommitError> {
    validate_branch_name(branch)?;
    if edits.is_empty() {
        return Err(CoreError::invalid_input("at least one edit is required").into());
    }
    if message.trim().is_empty() {
        return Err(CoreError::invalid_input("commit message is required").into());
    }
    for edit in edits {
        validate_repo_file_path(edit.target())?;
        if let BatchEdit::Move { from, .. } = edit {
            validate_repo_file_path(from)?;
        }
    }
    check_batch_consistency(edits)?;
    ensure_repo_writable(db, repo_id)
        .await
        .map_err(BatchCommitError::Core)?;

    // Same permission surface as the single-file route: a batch must not become
    // the way around `require_pr` / `require_signed_commits`.
    crate::branch_protection::service::check_direct_commit_allowed(db, repo_id, branch, actor_id)
        .await
        .map_err(direct_commit_error)?;

    let repo_path = repo_root.join(format!("{}/{}.git", owner, repo_name));
    if !repo_path.exists() {
        return Err(missing_repo_storage(&repo_path).into());
    }

    // Secret scanning covers the content the batch writes: `Create` and
    // `Update` carry bytes, `Delete`/`Move` do not introduce any. Over the
    // per-batch file budget the scan is skipped and audited, not enforced.
    let batch_content: Vec<(&str, &[u8])> = edits
        .iter()
        .filter_map(|edit| match edit {
            BatchEdit::Create { path, content } | BatchEdit::Update { path, content, .. } => {
                Some((path.as_str(), content.as_bytes()))
            }
            BatchEdit::Delete { .. } | BatchEdit::Move { .. } => None,
        })
        .collect();
    if let Some(message) = scan_commit_content(
        db,
        repo_id,
        &format!("{owner}/{repo_name}"),
        actor_id,
        &batch_content,
    )
    .await
    {
        return Err(CoreError::secret_detected(message).into());
    }

    // No fallback to HEAD: a batch names the tip it is based on, and a branch
    // that does not exist is a stale plan, not a request to create it from
    // HEAD. (The single-file route keeps its HEAD fallback for compatibility.)
    let tip_before = rg_git::ops::try_rev_parse(&repo_path, &format!("refs/heads/{branch}"))
        .ok()
        .flatten()
        .ok_or_else(|| BatchCommitError::RefAdvanced {
            current: None,
            expected: options.expected_tip.to_string(),
        })?;
    if tip_before != options.expected_tip {
        return Err(BatchCommitError::RefAdvanced {
            current: Some(tip_before),
            expected: options.expected_tip.to_string(),
        });
    }

    // Resolve each edit against the tip into a git-level tree edit, recording
    // the blob the path held so the report (and a dry run) can name it.
    let repo_dir = repo_path.clone();
    let tip_for_plan = tip_before.clone();
    let branch_for_plan = branch.to_string();
    let plan_edits = edits.to_vec();
    let planned = tokio::task::spawn_blocking(move || -> Result<_, BatchCommitError> {
        let mut tree_edits = Vec::with_capacity(plan_edits.len());
        let mut files = Vec::with_capacity(plan_edits.len());
        for edit in &plan_edits {
            let tree_edit = match edit {
                BatchEdit::Create { path, content } => {
                    if blob_sha(&repo_dir, &tip_for_plan, path)?.is_some() {
                        return Err(CoreError::conflict(format!(
                            "file already exists: {path} (use update with sha)"
                        ))
                        .into());
                    }
                    rg_git::ops::TreeEdit::SetFile {
                        path: path.clone(),
                        content: content.as_bytes().to_vec(),
                        expected_blob_sha: None,
                    }
                }
                BatchEdit::Update {
                    path,
                    content,
                    expected_blob_sha,
                } => {
                    let current = blob_sha(&repo_dir, &tip_for_plan, path)?;
                    match current {
                        None => {
                            return Err(CoreError::not_found(format!(
                                "file does not exist: {path}"
                            ))
                            .into())
                        }
                        Some(actual) if actual != *expected_blob_sha => {
                            return Err(CoreError::conflict(format!(
                                "file SHA mismatch for {path}: expected {expected_blob_sha}, got {actual}"
                            ))
                            .into())
                        }
                        Some(_) => {}
                    }
                    rg_git::ops::TreeEdit::SetFile {
                        path: path.clone(),
                        content: content.as_bytes().to_vec(),
                        expected_blob_sha: Some(expected_blob_sha.clone()),
                    }
                }
                BatchEdit::Delete {
                    path,
                    expected_blob_sha,
                } => {
                    let current = blob_sha(&repo_dir, &tip_for_plan, path)?;
                    match current {
                        None => {
                            return Err(CoreError::not_found(format!(
                                "file does not exist: {path}"
                            ))
                            .into())
                        }
                        Some(actual) if actual != *expected_blob_sha => {
                            return Err(CoreError::conflict(format!(
                                "file SHA mismatch for {path}: expected {expected_blob_sha}, got {actual}"
                            ))
                            .into())
                        }
                        Some(_) => {}
                    }
                    rg_git::ops::TreeEdit::RemoveFile { path: path.clone() }
                }
                BatchEdit::Move {
                    from,
                    to,
                    expected_blob_sha,
                } => {
                    let Some(source) = blob_sha(&repo_dir, &tip_for_plan, from)? else {
                        return Err(CoreError::not_found(format!(
                            "file does not exist: {from}"
                        ))
                        .into());
                    };
                    if source != *expected_blob_sha {
                        return Err(CoreError::conflict(format!(
                            "file SHA mismatch for {from}: expected {expected_blob_sha}, got {source}"
                        ))
                        .into());
                    }
                    if blob_sha(&repo_dir, &tip_for_plan, to)?.is_some() {
                        return Err(CoreError::conflict(format!(
                            "file already exists: {to} (a move does not overwrite)"
                        ))
                        .into());
                    }
                    rg_git::ops::TreeEdit::MoveFile {
                        from: from.clone(),
                        to: to.clone(),
                    }
                }
            };
            files.push(BatchCommitFile {
                operation: edit.operation(),
                from: match edit {
                    BatchEdit::Move { from, .. } => Some(from.clone()),
                    _ => None,
                },
                path: edit.target().to_string(),
                blob_before: if edit.is_remove() {
                    None
                } else {
                    blob_sha(&repo_dir, &tip_for_plan, edit.source())?
                },
            });
            tree_edits.push(tree_edit);
        }

        if options.dry_run {
            // Check the batch against the tree the way a real commit would, so a
            // dry run fails wherever the real call would, but do not write the
            // commit or move the ref.
            rg_git::ops::validate_tree_edits(
                &repo_dir,
                &branch_for_plan,
                Some(&tip_for_plan),
                &tree_edits,
                false,
            )
            .map_err(|error| CoreError::conflict(error.to_string()))?;
        }
        Ok((tree_edits, files))
    })
    .await
    .map_err(|error| CoreError::internal(format!("batch commit plan task failed: {error}")))??;

    let (tree_edits, files) = planned;
    if options.dry_run {
        return Ok(BatchCommitReport {
            dry_run: true,
            branch: branch.to_string(),
            tip_before,
            commit_sha: None,
            files,
        });
    }

    // merge + object writes are real CPU work; keep them off the async workers.
    let repo_dir = repo_path.clone();
    let branch_owned = branch.to_string();
    let tip_snapshot = tip_before.clone();
    let message_owned = message.to_string();
    let author_name_owned = author_name.to_string();
    let author_email_owned = author_email.to_string();
    let outcome = tokio::task::spawn_blocking(move || {
        rg_git::ops::commit_tree_edits(
            &repo_dir,
            &branch_owned,
            Some(&tip_snapshot),
            &tree_edits,
            &message_owned,
            &author_name_owned,
            &author_email_owned,
            false,
        )
    })
    .await
    .map_err(|error| CoreError::internal(format!("batch commit task failed: {error}")))?
    .map_err(|error| BatchCommitError::Core(CoreError::conflict(error.to_string())))?;

    let commit_sha = match outcome {
        rg_git::ops::CommitTreeOutcome::Committed(sha) => sha,
        rg_git::ops::CommitTreeOutcome::TipAdvanced { actual } => {
            return Err(BatchCommitError::RefAdvanced {
                current: actual,
                expected: options.expected_tip.to_string(),
            });
        }
    };

    tracing::info!(
        repo = %repo_name,
        branch = %branch,
        files = files.len(),
        commit = %commit_sha,
        "batch file commit written"
    );

    Ok(BatchCommitReport {
        dry_run: false,
        branch: branch.to_string(),
        tip_before,
        commit_sha: Some(commit_sha),
        files,
    })
}

impl BatchEdit {
    /// The operation name reported for this edit.
    fn operation(&self) -> &'static str {
        match self {
            BatchEdit::Create { .. } => "create",
            BatchEdit::Update { .. } => "update",
            BatchEdit::Delete { .. } => "delete",
            BatchEdit::Move { .. } => "move",
        }
    }
}

/// The blob sha at `path` in the tree of `tip`, or `None` when the path is free.
fn blob_sha(repo_path: &std::path::Path, tip: &str, path: &str) -> CoreResult<Option<String>> {
    let repo = gix::open(repo_path).map_err(|error| {
        CoreError::internal(format!(
            "failed to open repository {}: {error}",
            repo_path.display()
        ))
    })?;
    let commit = repo
        .rev_parse_single(tip)
        .map_err(|error| CoreError::internal(format!("failed to resolve {tip}: {error}")))?
        .object()
        .map_err(|error| CoreError::internal(format!("failed to read {tip}: {error}")))?
        .peel_to_tree()
        .map_err(|error| CoreError::internal(format!("failed to peel {tip} to a tree: {error}")))?;
    Ok(commit
        .lookup_entry_by_path(path)
        .map_err(|error| CoreError::internal(format!("failed to look up {path}: {error}")))?
        .map(|entry| entry.id().to_string()))
}

/// Reject a batch that contradicts itself: two edits writing the same path, or
/// a move whose source another edit also writes.
///
/// A chain (`a→b`, `b→c`) is rejected too: the batch is one commit, so a caller
/// that wants a rename chain must express it as the end state. Cycle detection
/// is deliberately just a set intersection — no attempt is made to order the
/// edits.
fn check_batch_consistency(edits: &[BatchEdit]) -> CoreResult<()> {
    let mut targets: HashMap<&str, usize> = HashMap::new();
    for (index, edit) in edits.iter().enumerate() {
        if let Some(previous) = targets.insert(edit.target(), index) {
            return Err(CoreError::conflict(format!(
                "edits #{} and #{} both write to '{}'",
                previous + 1,
                index + 1,
                edit.target()
            )));
        }
    }
    // A path cannot be moved away and written in the same commit: which one
    // wins would depend on an order the caller was never promised.
    for (index, edit) in edits.iter().enumerate() {
        if let BatchEdit::Move { from, to, .. } = edit {
            if let Some(at) = targets.get(from.as_str()) {
                return Err(CoreError::conflict(format!(
                    "PATH_CONFLICT: edit #{} moves '{from}' to '{to}' while edit #{} also writes '{from}'",
                    index + 1,
                    at + 1
                )));
            }
        }
    }
    Ok(())
}

/// Get the blob SHA of a file at a given ref, or `None` when the ref or the
/// path does not exist. Failing to open the repository is an internal error.
fn get_file_sha(
    repo_path: &std::path::Path,
    git_ref: &str,
    file_path: &str,
) -> CoreResult<Option<String>> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;

    let target = format!("{}:{}", git_ref, file_path);
    Ok(repo
        .rev_parse_single(target.as_str())
        .ok()
        .map(|object_id| object_id.to_string()))
}

#[cfg(test)]
mod perm_cache_tests {
    use super::*;

    // The cache is a process-global static; serialize these tests so the
    // `invalidate_all` case can't race with the others under parallel runs.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn invalidate_user_drops_only_that_user_read_and_write() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, user, other) = (910_001, 42, 43);
        set_perm_cache(repo, Some(user), false, true);
        set_perm_cache(repo, Some(user), true, true);
        set_perm_cache(repo, Some(other), false, true);

        invalidate_perm_cache_user(repo, user);

        assert_eq!(check_perm_cache(repo, Some(user), false), None);
        assert_eq!(check_perm_cache(repo, Some(user), true), None);
        // Other users on the same repo are untouched.
        assert_eq!(check_perm_cache(repo, Some(other), false), Some(true));
    }

    #[test]
    fn invalidate_repo_drops_all_entries_for_that_repo_only() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (repo, keep) = (910_002, 910_003);
        set_perm_cache(repo, None, false, true);
        set_perm_cache(repo, Some(7), true, true);
        set_perm_cache(keep, Some(7), true, true);

        invalidate_perm_cache_repo(repo);

        assert_eq!(check_perm_cache(repo, None, false), None);
        assert_eq!(check_perm_cache(repo, Some(7), true), None);
        assert_eq!(check_perm_cache(keep, Some(7), true), Some(true));
    }

    #[test]
    fn invalidate_all_clears_everything() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_perm_cache(910_004, Some(1), false, true);
        set_perm_cache(910_005, Some(2), true, true);

        invalidate_perm_cache_all();

        assert_eq!(check_perm_cache(910_004, Some(1), false), None);
        assert_eq!(check_perm_cache(910_005, Some(2), true), None);
    }
}

#[cfg(test)]
mod name_race_tests {
    use super::*;

    /// A real unique-index violation, produced by the live-name index.
    async fn lost_race_error() -> anyhow::Error {
        let db = rg_db::connect("sqlite::memory:").await.unwrap();
        rg_db::run_migrations(&db).await.unwrap();
        let user = user_ops::create_user(&db, "racer", "racer@example.invalid", "x", "Racer")
            .await
            .unwrap();
        let model = || RepoActiveModel {
            owner_id: Set(user.id),
            name: Set("same".to_string()),
            default_branch: Set("main".to_string()),
            stars_count: Set(0),
            forks_count: Set(0),
            created_at: Set(Utc::now()),
            updated_at: Set(Utc::now()),
            ..Default::default()
        };
        repo_ops::create(&db, model()).await.unwrap();
        repo_ops::create(&db, model()).await.unwrap_err()
    }

    #[tokio::test]
    async fn losing_a_race_for_a_name_is_a_conflict_not_a_server_error() {
        let error = name_conflict_or_internal(
            lost_race_error().await,
            "repository 'same' already exists".to_string(),
            "failed to record repository in the database",
        );
        assert!(
            matches!(&error, CoreError::Conflict(message) if message == "repository 'same' already exists"),
            "expected a conflict, got {error:?}"
        );
    }

    #[test]
    fn other_database_failures_stay_internal() {
        let error = name_conflict_or_internal(
            anyhow::Error::new(sea_orm::DbErr::Custom("connection reset".into())),
            "repository 'same' already exists".to_string(),
            "failed to record repository in the database",
        );
        assert!(
            matches!(&error, CoreError::Internal(_)),
            "expected an internal error, got {error:?}"
        );
    }
}

#[cfg(test)]
mod secret_scan_tests {
    use super::*;
    use sea_orm::EntityTrait;

    const PRIVATE_KEY: &str = "-----BEGIN RSA PRIVATE KEY-----";

    fn bare_repo(root: &std::path::Path) -> std::path::PathBuf {
        let path = root.join("acme/demo.git");
        std::fs::create_dir_all(&path).unwrap();
        gix::init_bare(&path).unwrap();
        path
    }

    fn commit(repo: &std::path::Path, parent: Option<&str>, files: &[(&str, &str)]) -> String {
        let edits: Vec<rg_git::ops::TreeEdit> = files
            .iter()
            .map(|(path, content)| rg_git::ops::TreeEdit::SetFile {
                path: (*path).to_string(),
                content: content.as_bytes().to_vec(),
                expected_blob_sha: None,
            })
            .collect();
        match rg_git::ops::commit_tree_edits(
            repo,
            "main",
            parent,
            &edits,
            "test commit",
            "Test",
            "test@example.invalid",
            parent.is_none(),
        )
        .unwrap()
        {
            rg_git::ops::CommitTreeOutcome::Committed(sha) => sha,
            rg_git::ops::CommitTreeOutcome::TipAdvanced { actual } => {
                panic!("tip advanced to {actual:?}")
            }
        }
    }

    async fn memory_db() -> DatabaseConnection {
        let db = rg_db::connect("sqlite::memory:").await.unwrap();
        rg_db::run_migrations(&db).await.unwrap();
        db
    }

    /// A repository created from a template starts with the template's history,
    /// and the flag is what makes it copyable at all.
    #[tokio::test]
    async fn a_repository_created_from_a_template_starts_with_its_history() {
        let db = memory_db().await;
        let temp = tempfile::tempdir().unwrap();
        let owner = user_ops::create_user(&db, "owner", "owner@example.invalid", "x", "Owner")
            .await
            .unwrap();

        let template = create_repo(
            &db,
            owner.id,
            "cookiecutter",
            Some("a template"),
            false,
            temp.path(),
            None,
        )
        .await
        .unwrap();
        let template = repo_ops::set_template(&db, template.id, true)
            .await
            .unwrap();
        assert!(template.is_template);
        let tip = commit(
            &temp.path().join("owner/cookiecutter.git"),
            None,
            &[("README.md", "# Template"), ("src/main.rs", "fn main() {}")],
        );

        let options = |name: &str, template_repo_id: Option<i64>| CreateRepoOptions {
            owner_id: owner.id,
            name: name.to_string(),
            description: None,
            topics: None,
            site: None,
            is_private: false,
            org_id: None,
            default_branch: None,
            auto_init: false,
            gitignores: None,
            license: None,
            template_repo_id,
            readme: None,
            issue_labels: None,
            owner_display_name: "Owner".to_string(),
            git_author_name: None,
            git_author_email: None,
        };

        let created =
            create_repo_with_opts(&db, options("my-service", Some(template.id)), temp.path())
                .await
                .expect("template copy must succeed");

        let created_path = temp.path().join("owner/my-service.git");
        let repo = gix::open(&created_path).unwrap();
        let head = repo.head_commit().expect("the copy carries a HEAD");
        assert_eq!(
            head.id().to_string(),
            tip,
            "the new repository must start at the template's tip"
        );
        // The default branch pointer came along too, not just the objects.
        assert_eq!(
            repo.head_name().unwrap().unwrap().shorten().to_string(),
            "main"
        );
        assert_eq!(created.name, "my-service");

        // A repository that is not marked as a template must not be copyable:
        // the flag is the owner's explicit choice, not an accident of visibility.
        let plain = create_repo(&db, owner.id, "plain", None, false, temp.path(), None)
            .await
            .unwrap();
        let refused =
            create_repo_with_opts(&db, options("copied", Some(plain.id)), temp.path()).await;
        assert!(
            matches!(&refused, Err(CoreError::InvalidInput(_))),
            "expected a refusal, got {refused:?}"
        );
    }

    #[tokio::test]
    async fn the_content_api_refuses_a_secret_with_a_stable_code() {
        let db = memory_db().await;
        let temp = tempfile::tempdir().unwrap();
        let repo_path = bare_repo(temp.path());

        let error = create_or_update_file_with(
            &db,
            1,
            "acme",
            "demo",
            "deploy/id_rsa",
            PRIVATE_KEY,
            "add key",
            "main",
            None,
            "Test",
            "test@example.invalid",
            temp.path(),
            None,
            FileCommitOptions::default(),
        )
        .await
        .unwrap_err();

        match CoreError::from(error) {
            CoreError::Coded {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 422);
                assert_eq!(code, "SECRET_DETECTED");
                assert!(message.contains("deploy/id_rsa"), "{message}");
                assert!(message.contains("private_key"), "{message}");
                assert!(!message.contains("PRIVATE KEY"), "{message}");
            }
            other => panic!("expected a coded rejection, got {other:?}"),
        }

        // Nothing was written, and the refusal left an audit row.
        assert!(rg_git::ops::try_rev_parse(&repo_path, "refs/heads/main")
            .unwrap()
            .is_none());
        let rows = rg_db::entities::audit_log::Entity::find()
            .all(&db)
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|row| row.action == "repo.secret_scan_rejected"),
            "{rows:?}"
        );
    }

    #[tokio::test]
    async fn the_content_api_accepts_clean_content() {
        let db = memory_db().await;
        let temp = tempfile::tempdir().unwrap();
        bare_repo(temp.path());

        create_or_update_file_with(
            &db,
            1,
            "acme",
            "demo",
            "src/main.rs",
            "fn main() {}\n",
            "add main",
            "main",
            None,
            "Test",
            "test@example.invalid",
            temp.path(),
            None,
            FileCommitOptions::default(),
        )
        .await
        .expect("clean content is committed");
    }

    #[tokio::test]
    async fn a_warning_rule_does_not_block_the_content_api() {
        let db = memory_db().await;
        let temp = tempfile::tempdir().unwrap();
        bare_repo(temp.path());
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";

        create_or_update_file_with(
            &db,
            1,
            "acme",
            "demo",
            "src/token.rs",
            jwt,
            "add token",
            "main",
            None,
            "Test",
            "test@example.invalid",
            temp.path(),
            None,
            FileCommitOptions::default(),
        )
        .await
        .expect("a warning-level finding does not block");

        let rows = rg_db::entities::audit_log::Entity::find()
            .all(&db)
            .await
            .unwrap();
        assert!(
            rows.iter()
                .any(|row| row.action == "repo.secret_scan_findings"),
            "{rows:?}"
        );
    }

    #[tokio::test]
    async fn the_batch_api_refuses_a_secret() {
        let db = memory_db().await;
        let temp = tempfile::tempdir().unwrap();
        let repo_path = bare_repo(temp.path());
        let tip = commit(
            repo_path.as_path(),
            None,
            &[("src/main.rs", "fn main() {}\n")],
        );

        let error = commit_batch(
            &db,
            1,
            "acme",
            "demo",
            "main",
            &[BatchEdit::Create {
                path: "deploy/id_rsa".to_string(),
                content: PRIVATE_KEY.to_string(),
            }],
            "add key",
            "Test",
            "test@example.invalid",
            temp.path(),
            None,
            BatchCommitOptions {
                expected_tip: &tip,
                dry_run: false,
            },
        )
        .await
        .unwrap_err();

        match CoreError::from(error) {
            CoreError::Coded { code, .. } => assert_eq!(code, "SECRET_DETECTED"),
            other => panic!("expected a coded rejection, got {other:?}"),
        }
        // The branch is still where it was.
        assert_eq!(
            rg_git::ops::try_rev_parse(&repo_path, "refs/heads/main")
                .unwrap()
                .as_deref(),
            Some(tip.as_str())
        );
    }

    #[test]
    fn the_bulk_update_path_refuses_a_secret_without_a_database() {
        let temp = tempfile::tempdir().unwrap();
        let repo_path = bare_repo(temp.path());
        let tip = commit(
            repo_path.as_path(),
            None,
            &[("deploy/key.pem", "placeholder\n")],
        );
        let blob = rg_git::ops::blob_at(&repo_path, &tip, "deploy/key.pem")
            .unwrap()
            .unwrap()
            .0;

        let updates = vec![FileUpdate {
            path: "deploy/key.pem".to_string(),
            content: PRIVATE_KEY.to_string(),
            expected_blob_sha: blob.clone(),
        }];
        let error = update_files_in_commit(
            "acme",
            "demo",
            "main",
            &tip,
            &updates,
            "rotate key",
            "Test",
            "test@example.invalid",
            temp.path(),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                CoreError::Coded {
                    code: "SECRET_DETECTED",
                    ..
                }
            ),
            "{error:?}"
        );

        // Clean content still commits.
        let clean = vec![FileUpdate {
            path: "deploy/key.pem".to_string(),
            content: "placeholder\n".to_string(),
            expected_blob_sha: blob,
        }];
        update_files_in_commit(
            "acme",
            "demo",
            "main",
            &tip,
            &clean,
            "touch key",
            "Test",
            "test@example.invalid",
            temp.path(),
        )
        .expect("clean content commits");
    }
}
