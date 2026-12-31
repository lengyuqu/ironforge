//! Organization service — business logic for org/team management.

//! Errors are typed ([`CoreError`]) rather than `anyhow`, so the HTTP layer can
//! map them to status codes via `AppError::from` instead of guessing from a
//! message prefix.

use sea_orm::{ConnectionTrait, DatabaseConnection, DatabaseTransaction, TransactionTrait};

use crate::error::{CoreError, CoreResult};
use rg_db::ops::{org_ops, repo_ops, user_ops};

/// Create a new organization.
pub async fn create_org(
    db: &DatabaseConnection,
    name: &str,
    display_name: Option<&str>,
    description: Option<&str>,
    owner_id: i64,
    visibility: &str,
) -> CoreResult<rg_db::entities::organization::Model> {
    // Validate org name (same rules as username)
    crate::validate_username(name)?;
    let _lifecycle = crate::repo::service::lifecycle_lock().lock().await;
    // Agents own nothing, organizations included.
    crate::agent::ensure_human(db, owner_id).await?;

    // Check visibility
    if visibility != "public" && visibility != "private" {
        return Err(CoreError::invalid_input(
            "visibility must be 'public' or 'private'",
        ));
    }

    // Check if org name is already taken
    if org_ops::get_org_by_name(db, name).await?.is_some() {
        return Err(CoreError::conflict(format!(
            "organization name '{}' is already taken",
            name
        )));
    }

    org_ops::create_org(db, name, display_name, description, owner_id, visibility).await?;
    // Re-read so the caller gets the persisted row (id, timestamps).
    org_ops::get_org_by_name(db, name)
        .await?
        .ok_or_else(|| CoreError::internal("organization disappeared after create"))
}

/// Get an organization by name.
pub async fn get_org_by_name(
    db: &DatabaseConnection,
    name: &str,
) -> CoreResult<Option<rg_db::entities::organization::Model>> {
    Ok(org_ops::get_org_by_name(db, name).await?)
}

/// Get an organization by ID.
pub async fn get_org(
    db: &DatabaseConnection,
    id: i64,
) -> CoreResult<Option<rg_db::entities::organization::Model>> {
    Ok(org_ops::get_org(db, id).await?)
}

/// List organizations for a user.
///
/// An agent sees only the organizations it belongs to **and** its owner
/// belongs to (the owner cap): membership alone must not show an agent an
/// organization its owner cannot see.
pub async fn list_user_orgs(
    db: &DatabaseConnection,
    user_id: i64,
) -> CoreResult<Vec<rg_db::entities::organization::Model>> {
    let orgs = org_ops::list_user_orgs(db, user_id).await?;
    match crate::agent::owner_cap(db, user_id).await? {
        crate::agent::OwnerCap::None => Ok(orgs),
        crate::agent::OwnerCap::Denied => Ok(Vec::new()),
        crate::agent::OwnerCap::Owner(owner_id) => {
            let mut kept = Vec::with_capacity(orgs.len());
            for org in orgs {
                if org_ops::is_org_member(db, org.id, owner_id).await? {
                    kept.push(org);
                }
            }
            Ok(kept)
        }
    }
}

/// Update an organization. `actor_id` must be an org owner/admin.
pub async fn update_org(
    db: &DatabaseConnection,
    id: i64,
    actor_id: i64,
    display_name: Option<&str>,
    description: Option<&str>,
    visibility: Option<&str>,
) -> CoreResult<rg_db::entities::organization::Model> {
    if !can_admin_org(db, id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    Ok(org_ops::update_org(db, id, display_name, description, visibility).await?)
}

/// Delete an organization with no active repositories (only its owner can do this).
pub async fn delete_org(
    db: &DatabaseConnection,
    id: i64,
    requesting_user_id: i64,
) -> CoreResult<()> {
    // Creating, restoring, or transferring a repository must finish before
    // checking whether its organization can be removed.
    let _lifecycle = crate::repo::service::lifecycle_lock().lock().await;
    let tx = db.begin().await?;
    let org = org_ops::lock_org(&tx, id)
        .await?
        .ok_or_else(|| CoreError::not_found("organization not found"))?;

    if org.owner_id != requesting_user_id {
        return Err(CoreError::forbidden(
            "only the organization owner can delete it",
        ));
    }

    let (_, live_repos) = repo_ops::list_by_org_paginated(&tx, id, 0, 1).await?;
    if live_repos > 0 {
        return Err(CoreError::conflict(
            "transfer or delete the organization's repositories before deleting it",
        ));
    }

    org_ops::delete_locked_org(&tx, org).await?;
    tx.commit().await?;
    crate::repo::service::invalidate_perm_cache_all();
    Ok(())
}

/// Reparent repositories that still reference the departing account, transfer
/// its organizations, and remove its memberships in the account transaction.
pub(crate) async fn release_account_org_obligations(
    tx: &DatabaseTransaction,
    user_id: i64,
    repos: &[rg_db::entities::repository::Model],
) -> CoreResult<()> {
    let mut org_ids = std::collections::BTreeSet::new();
    org_ids.extend(
        org_ops::list_owned_orgs(tx, user_id)
            .await?
            .into_iter()
            .map(|org| org.id),
    );
    org_ids.extend(repos.iter().filter_map(|repo| repo.org_id));

    for org_id in org_ids {
        let Some(org) = org_ops::lock_org(tx, org_id).await? else {
            // A deleted organization can leave tombstone rows for retention.
            // A live orphan indicates inconsistent data that needs repair.
            if repos
                .iter()
                .any(|repo| repo.org_id == Some(org_id) && repo.deleted_at.is_none())
            {
                return Err(CoreError::conflict(
                    "a live repository references a missing organization",
                ));
            }
            continue;
        };
        if org.owner_id == user_id || !has_active_primary_owner(tx, &org).await? {
            transfer_to_successor(tx, org, user_id).await?;
        } else {
            // Historical organization repositories may point to their creator,
            // even when that account is only a regular member.
            repo_ops::reparent_org_repositories(tx, org.id, Some(user_id), org.owner_id).await?;
        }
    }
    org_ops::remove_all_user_memberships(tx, user_id).await?;
    Ok(())
}

async fn has_active_primary_owner(
    tx: &DatabaseTransaction,
    org: &rg_db::entities::organization::Model,
) -> CoreResult<bool> {
    let active_human = user_ops::find_by_id(tx, org.owner_id)
        .await?
        .is_some_and(|user| user.is_active && user.kind == crate::agent::KIND_HUMAN);
    Ok(active_human
        && org_ops::find_org_member(tx, org.id, org.owner_id)
            .await?
            .is_some_and(|member| member.role == "owner"))
}

async fn transfer_to_successor(
    tx: &DatabaseTransaction,
    org: rg_db::entities::organization::Model,
    departing_user: i64,
) -> CoreResult<()> {
    let successor = org_ops::find_successor_owner(tx, org.id, departing_user)
        .await?
        .ok_or_else(|| {
            CoreError::conflict(format!(
                "organization '{}' has no other active owner; give it another owner first",
                org.name
            ))
        })?;
    Ok(org_ops::transfer_locked_org(tx, org, successor).await?)
}

/// Whether `actor_id` is the organization's owner, in the sense that matters
/// for changing who owns it: the primary owner or an `owner` member. A plain
/// `admin` is deliberately excluded — promoting someone to
/// `owner` (or demoting the last owner) is an ownership decision, not an
/// administrative one, and letting an admin take it lets any admin escalate
/// itself to owner.
pub async fn can_own_org<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    actor_id: i64,
) -> CoreResult<bool> {
    if crate::agent::owner_cap(db, actor_id).await? != crate::agent::OwnerCap::None {
        return Ok(false);
    }
    let Some(org) = org_ops::get_org(db, org_id).await? else {
        return Ok(false);
    };
    if org.owner_id == actor_id {
        return Ok(true);
    }
    Ok(org_ops::find_org_member(db, org_id, actor_id)
        .await?
        .is_some_and(|member| member.role == "owner"))
}

/// Add a member to an organization as an authorized owner or administrator.
pub async fn add_org_member(
    db: &DatabaseConnection,
    org_id: i64,
    actor_id: i64,
    user_id: i64,
    role: &str,
) -> CoreResult<rg_db::entities::organization_member::Model> {
    let _lifecycle = crate::repo::service::lifecycle_lock().lock().await;
    let tx = db.begin().await?;
    org_ops::lock_org(&tx, org_id).await?;
    if !can_admin_org(&tx, org_id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    if !matches!(role, "owner" | "admin" | "member") {
        return Err(CoreError::invalid_input(
            "role must be 'owner', 'admin', or 'member'",
        ));
    }
    let user = user_ops::find_by_id(&tx, user_id)
        .await?
        .ok_or_else(|| CoreError::not_found("user not found"))?;
    if role == "owner" {
        if !can_own_org(&tx, org_id, actor_id).await? {
            return Err(CoreError::forbidden(
                "only an organization owner can grant the owner role",
            ));
        }
        if crate::agent::is_agent(&user) {
            return Err(CoreError::invalid_input(
                "an agent account cannot own an organization",
            ));
        }
    }
    let member = org_ops::add_org_member(&tx, org_id, user_id, role).await?;
    tx.commit().await?;
    crate::repo::service::invalidate_perm_cache_all();
    Ok(member)
}

/// Remove a member and, when needed, transfer primary ownership before removal.
pub async fn remove_org_member(
    db: &DatabaseConnection,
    org_id: i64,
    actor_id: i64,
    user_id: i64,
) -> CoreResult<()> {
    let _lifecycle = crate::repo::service::lifecycle_lock().lock().await;
    let tx = db.begin().await?;
    let org = org_ops::lock_org(&tx, org_id)
        .await?
        .ok_or_else(|| CoreError::forbidden("requires organization admin"))?;
    if !can_admin_org(&tx, org_id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    let target_is_owner = org_ops::find_org_member(&tx, org_id, user_id)
        .await?
        .is_some_and(|member| member.role == "owner");
    if org.owner_id == user_id || target_is_owner {
        if !can_own_org(&tx, org_id, actor_id).await? {
            return Err(CoreError::forbidden(
                "only an organization owner can remove an owner",
            ));
        }
        let primary_stays = org.owner_id != user_id && has_active_primary_owner(&tx, &org).await?;
        if !primary_stays {
            transfer_to_successor(&tx, org, user_id).await?;
        }
    }
    org_ops::remove_org_member(&tx, org_id, user_id).await?;
    tx.commit().await?;
    crate::repo::service::invalidate_perm_cache_all();
    Ok(())
}

/// List organization members.
pub async fn list_org_members(
    db: &DatabaseConnection,
    org_id: i64,
) -> CoreResult<Vec<rg_db::entities::organization_member::Model>> {
    Ok(org_ops::list_org_members(db, org_id).await?)
}

/// Check if user is a member of the org.
///
/// This is the **raw** membership row. It is not an authorization answer for an
/// agent: use [`is_effective_org_member`] when the result decides what the
/// caller may see or do.
pub async fn is_org_member(db: &DatabaseConnection, org_id: i64, user_id: i64) -> CoreResult<bool> {
    Ok(org_ops::is_org_member(db, org_id, user_id).await?)
}

/// Membership with the agent owner cap applied: an agent counts as a member
/// only if its owner is one too (and the owner is an active person). A person
/// is a member exactly when the row exists.
pub async fn is_effective_org_member<C: sea_orm::ConnectionTrait>(
    db: &C,
    org_id: i64,
    user_id: i64,
) -> CoreResult<bool> {
    if !org_ops::is_org_member(db, org_id, user_id).await? {
        return Ok(false);
    }
    match crate::agent::owner_cap(db, user_id).await? {
        crate::agent::OwnerCap::None => Ok(true),
        crate::agent::OwnerCap::Denied => Ok(false),
        // The owner is a person, so this does not recurse further.
        crate::agent::OwnerCap::Owner(owner_id) => {
            Ok(org_ops::is_org_member(db, org_id, owner_id).await?)
        }
    }
}

/// Find a specific org member.
pub async fn find_org_member(
    db: &DatabaseConnection,
    org_id: i64,
    user_id: i64,
) -> CoreResult<Option<rg_db::entities::organization_member::Model>> {
    Ok(org_ops::find_org_member(db, org_id, user_id).await?)
}

/// Check if a user is a member of a team.
pub async fn is_team_member(
    db: &DatabaseConnection,
    team_id: i64,
    user_id: i64,
) -> CoreResult<bool> {
    Ok(org_ops::is_team_member(db, team_id, user_id).await?)
}

// ── Authorization ────────────────────────────────────────────

/// Whether `actor_id` may administer `org_id`.
///
/// This is the org-scoped counterpart of `repo::service::can_admin_repo`: the
/// org creator (`owner_id`), an org member whose role is `owner` or `admin`,
/// or a member of an admin team. Team and membership mutations MUST go through
/// this check — the org/team service functions themselves take no actor and so
/// cannot enforce it.
pub async fn can_admin_org<C: sea_orm::ConnectionTrait>(
    db: &C,
    org_id: i64,
    actor_id: i64,
) -> CoreResult<bool> {
    // An agent never administers an organization, whatever role it was given
    // (the same rule as `can_admin_repo`): membership rows are written by org
    // admins, and an admin role on an agent must not let it change who belongs
    // to the org or which teams may write which repositories.
    if crate::agent::owner_cap(db, actor_id).await? != crate::agent::OwnerCap::None {
        return Ok(false);
    }
    let Some(org) = org_ops::get_org(db, org_id).await? else {
        return Ok(false);
    };
    if org.owner_id == actor_id {
        return Ok(true);
    }
    if let Some(member) = org_ops::find_org_member(db, org_id, actor_id).await? {
        if matches!(member.role.as_str(), "owner" | "admin") {
            return Ok(true);
        }
    }
    Ok(org_ops::is_member_of_admin_team(db, org_id, actor_id).await?)
}

/// Whether `actor_id` may read the org and its teams/members.
///
/// Public organizations are readable by anyone (including anonymous callers);
/// private organizations are visible only to members. `actor_id` is `None`
/// for unauthenticated requests.
pub async fn can_read_org<C: sea_orm::ConnectionTrait>(
    db: &C,
    org_id: i64,
    actor_id: Option<i64>,
) -> CoreResult<bool> {
    let Some(org) = org_ops::get_org(db, org_id).await? else {
        return Ok(false);
    };
    if org.visibility != "private" {
        return Ok(true);
    }
    match actor_id {
        Some(uid) => is_effective_org_member(db, org_id, uid).await,
        None => Ok(false),
    }
}

/// Resolve an org by name and authorize `actor_id` to read it.
///
/// Used by the org/team read endpoints, which must not leak private-org team
/// and member lists to anonymous or non-member callers.
pub async fn require_org_read(
    db: &DatabaseConnection,
    org_name: &str,
    actor_id: Option<i64>,
) -> CoreResult<rg_db::entities::organization::Model> {
    let org = org_ops::get_org_by_name(db, org_name)
        .await?
        .ok_or_else(|| CoreError::not_found("organization not found"))?;
    if !can_read_org(db, org.id, actor_id).await? {
        return Err(CoreError::forbidden("organization is private"));
    }
    Ok(org)
}

/// Resolve an org by name and authorize `actor_id` to administer it.
///
/// Returns the org model on success so callers do not repeat the lookup.
pub async fn require_org_admin(
    db: &DatabaseConnection,
    org_name: &str,
    actor_id: i64,
) -> CoreResult<rg_db::entities::organization::Model> {
    let org = org_ops::get_org_by_name(db, org_name)
        .await?
        .ok_or_else(|| CoreError::not_found("organization not found"))?;
    if !can_admin_org(db, org.id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    Ok(org)
}

// ── Team service ─────────────────────────────────────────────

/// Create a team. `actor_id` must be an org owner/admin.
pub async fn create_team(
    db: &DatabaseConnection,
    org_id: i64,
    actor_id: i64,
    name: &str,
    description: Option<&str>,
    permission: &str,
) -> CoreResult<rg_db::entities::team::Model> {
    if !can_admin_org(db, org_id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    create_team_unchecked(db, org_id, name, description, permission).await
}

/// Create a team without an authorization check.
pub(crate) async fn create_team_unchecked(
    db: &DatabaseConnection,
    org_id: i64,
    name: &str,
    description: Option<&str>,
    permission: &str,
) -> CoreResult<rg_db::entities::team::Model> {
    if permission != "read" && permission != "write" && permission != "admin" {
        return Err(CoreError::invalid_input(
            "permission must be 'read', 'write', or 'admin'",
        ));
    }
    Ok(org_ops::create_team(db, org_id, name, description, permission).await?)
}

/// List teams for an organization.
pub async fn list_org_teams(
    db: &DatabaseConnection,
    org_id: i64,
) -> CoreResult<Vec<rg_db::entities::team::Model>> {
    Ok(org_ops::list_org_teams(db, org_id).await?)
}

/// Get a team by ID.
pub async fn get_team(
    db: &DatabaseConnection,
    id: i64,
) -> CoreResult<Option<rg_db::entities::team::Model>> {
    Ok(org_ops::get_team(db, id).await?)
}

/// List the repositories a team is explicitly mapped to.
///
/// An empty list means the team is not restricted and keeps the historical
/// org-wide access.
pub async fn list_team_repositories(db: &DatabaseConnection, team_id: i64) -> CoreResult<Vec<i64>> {
    Ok(org_ops::list_team_repositories(db, team_id)
        .await?
        .into_iter()
        .map(|mapping| mapping.repo_id)
        .collect())
}

/// Replace a team repository mapping. `actor_id` must be an org owner/admin
/// of the team org.
///
/// Every listed repository must belong to the same organization as the team;
/// otherwise a team could be pointed at another org repository.
pub async fn set_team_repositories(
    db: &DatabaseConnection,
    team_id: i64,
    actor_id: i64,
    repo_ids: &[i64],
) -> CoreResult<()> {
    let team = org_ops::get_team(db, team_id)
        .await?
        .ok_or_else(|| CoreError::not_found("team not found"))?;
    if !can_admin_org(db, team.org_id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }

    for repo_id in repo_ids {
        let repo = rg_db::ops::repo_ops::find_by_id(db, *repo_id)
            .await?
            .ok_or_else(|| CoreError::not_found(format!("repository {repo_id} not found")))?;
        if repo.org_id != Some(team.org_id) {
            return Err(CoreError::invalid_input(format!(
                "repository {repo_id} does not belong to this organization"
            )));
        }
    }

    org_ops::set_team_repositories(db, team_id, repo_ids).await?;
    // Team scope changed — drop cached access decisions.
    crate::repo::service::invalidate_perm_cache_all();
    Ok(())
}
/// Delete a team. `actor_id` must be an org owner/admin of the team's org.
pub async fn delete_team(db: &DatabaseConnection, id: i64, actor_id: i64) -> CoreResult<()> {
    let team = org_ops::get_team(db, id)
        .await?
        .ok_or_else(|| CoreError::not_found("team not found"))?;
    if !can_admin_org(db, team.org_id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    delete_team_unchecked(db, id).await
}

/// Delete a team without an authorization check.
pub(crate) async fn delete_team_unchecked(db: &DatabaseConnection, id: i64) -> CoreResult<()> {
    org_ops::delete_team(db, id).await?;
    crate::repo::service::invalidate_perm_cache_all();
    Ok(())
}

/// Add a member to a team. `actor_id` must be an org owner/admin of the team's org.
pub async fn add_team_member(
    db: &DatabaseConnection,
    team_id: i64,
    actor_id: i64,
    user_id: i64,
    role: &str,
) -> CoreResult<rg_db::entities::team_member::Model> {
    let _lifecycle = crate::repo::service::lifecycle_lock().lock().await;
    let team = org_ops::get_team(db, team_id)
        .await?
        .ok_or_else(|| CoreError::not_found("team not found"))?;
    if !can_admin_org(db, team.org_id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    add_team_member_unchecked(db, team_id, user_id, role).await
}

/// Add a member to a team without an authorization check.
pub(crate) async fn add_team_member_unchecked(
    db: &DatabaseConnection,
    team_id: i64,
    user_id: i64,
    role: &str,
) -> CoreResult<rg_db::entities::team_member::Model> {
    if role != "member" && role != "maintainer" {
        return Err(CoreError::invalid_input(
            "role must be 'member' or 'maintainer'",
        ));
    }
    if user_ops::find_by_id(db, user_id).await?.is_none() {
        return Err(CoreError::not_found("user not found"));
    }
    let member = org_ops::add_team_member(db, team_id, user_id, role).await?;
    // Team membership can grant repo access — flush perm cache.
    crate::repo::service::invalidate_perm_cache_all();
    Ok(member)
}

/// Remove a member from a team. `actor_id` must be an org owner/admin of the team's org.
pub async fn remove_team_member(
    db: &DatabaseConnection,
    team_id: i64,
    actor_id: i64,
    user_id: i64,
) -> CoreResult<()> {
    let team = org_ops::get_team(db, team_id)
        .await?
        .ok_or_else(|| CoreError::not_found("team not found"))?;
    if !can_admin_org(db, team.org_id, actor_id).await? {
        return Err(CoreError::forbidden("requires organization admin"));
    }
    remove_team_member_unchecked(db, team_id, user_id).await
}

/// Remove a member from a team without an authorization check.
pub(crate) async fn remove_team_member_unchecked(
    db: &DatabaseConnection,
    team_id: i64,
    user_id: i64,
) -> CoreResult<()> {
    org_ops::remove_team_member(db, team_id, user_id).await?;
    crate::repo::service::invalidate_perm_cache_all();
    Ok(())
}

/// List team members.
pub async fn list_team_members(
    db: &DatabaseConnection,
    team_id: i64,
) -> CoreResult<Vec<rg_db::entities::team_member::Model>> {
    Ok(org_ops::list_team_members(db, team_id).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The error type must carry semantics, not a message prefix, so the HTTP
    /// layer can map it to a status code.
    #[test]
    fn core_error_display_carries_semantics() {
        assert_eq!(CoreError::forbidden("x").to_string(), "forbidden: x");
        assert_eq!(CoreError::not_found("x").to_string(), "x");
        assert_eq!(
            CoreError::invalid_input("x").to_string(),
            "invalid input: x"
        );
        assert_eq!(CoreError::conflict("x").to_string(), "conflict: x");
    }
}
