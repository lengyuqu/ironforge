//! Database operations for organizations, teams, and org/team membership.

use anyhow::{Context, Result};
use sea_orm::sea_query::Expr;
use sea_orm::*;

use crate::entities::{organization, organization_member, repository, team, team_member};

// ── Organization ops ──────────────────────────────────────────

/// Create a new organization.
///
/// The org row and the owner's membership row are written in one
/// transaction — an org without its owner member would be unmanageable.
pub async fn create_org(
    db: &DatabaseConnection,
    name: &str,
    display_name: Option<&str>,
    description: Option<&str>,
    owner_id: i64,
    visibility: &str,
) -> Result<organization::Model> {
    let now = chrono::Utc::now();
    let model = organization::ActiveModel {
        name: Set(name.to_string()),
        display_name: Set(display_name.map(|s| s.to_string())),
        description: Set(description.map(|s| s.to_string())),
        owner_id: Set(owner_id),
        visibility: Set(visibility.to_string()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };

    let txn = db
        .begin()
        .await
        .context("db: begin create-org transaction")?;
    let result = model.insert(&txn).await.context("db: create org")?;

    // Auto-add the owner as an org member with "owner" role
    add_org_member(&txn, result.id, owner_id, "owner").await?;
    txn.commit()
        .await
        .context("db: commit create-org transaction")?;

    Ok(result)
}

/// Get an organization by ID.
pub async fn get_org<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<organization::Model>> {
    organization::Entity::find_by_id(id)
        .one(db)
        .await
        .context("db: get org")
}

/// Get an organization by name.
pub async fn get_org_by_name<C: ConnectionTrait>(
    db: &C,
    name: &str,
) -> Result<Option<organization::Model>> {
    organization::Entity::find()
        .filter(organization::Column::Name.eq(name))
        .one(db)
        .await
        .context("db: get org by name")
}

/// List all organizations with pagination (admin use).
pub async fn list_all_orgs<C: ConnectionTrait>(
    db: &C,
    offset: u64,
    limit: u64,
) -> Result<(Vec<organization::Model>, i64)> {
    let paginator = organization::Entity::find()
        .order_by_desc(organization::Column::CreatedAt)
        .paginate(db, limit);

    let total = paginator.num_items().await.context("db: count orgs")?;
    let orgs = paginator
        .fetch_page(offset)
        .await
        .context("db: list all orgs")?;

    Ok((orgs, total as i64))
}

/// Organizations this account owns.
pub async fn list_owned_orgs<C: ConnectionTrait>(
    db: &C,
    owner_id: i64,
) -> Result<Vec<organization::Model>> {
    organization::Entity::find()
        .filter(organization::Column::OwnerId.eq(owner_id))
        .all(db)
        .await
        .context("db: list owned organizations")
}
/// List organizations owned by or belonging to a user.
pub async fn list_user_orgs<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
) -> Result<Vec<organization::Model>> {
    // Find org IDs where the user is a member
    let memberships = organization_member::Entity::find()
        .filter(organization_member::Column::UserId.eq(user_id))
        .all(db)
        .await
        .context("db: list user org memberships")?;

    let org_ids: Vec<i64> = memberships.iter().map(|m| m.org_id).collect();
    if org_ids.is_empty() {
        return Ok(Vec::new());
    }

    organization::Entity::find()
        .filter(organization::Column::Id.is_in(org_ids))
        .all(db)
        .await
        .context("db: list user orgs")
}

/// Update an organization.
pub async fn update_org<C: ConnectionTrait>(
    db: &C,
    id: i64,
    display_name: Option<&str>,
    description: Option<&str>,
    visibility: Option<&str>,
) -> Result<organization::Model> {
    let model = organization::Entity::find_by_id(id)
        .one(db)
        .await
        .context("db: find org for update")?
        .ok_or_else(|| anyhow::anyhow!("org {} not found", id))?;

    let mut active: organization::ActiveModel = model.into();
    if let Some(dn) = display_name {
        active.display_name = Set(Some(dn.to_string()));
    }
    if let Some(desc) = description {
        active.description = Set(Some(desc.to_string()));
    }
    if let Some(vis) = visibility {
        active.visibility = Set(vis.to_string());
    }
    active.updated_at = Set(chrono::Utc::now());

    active.update(db).await.context("db: update org")
}

/// Delete an organization.
pub async fn delete_org<C: ConnectionTrait>(db: &C, id: i64) -> Result<()> {
    let model = organization::Entity::find_by_id(id)
        .one(db)
        .await
        .context("db: find org for delete")?
        .ok_or_else(|| anyhow::anyhow!("org {} not found", id))?;

    model.delete(db).await.context("db: delete org")?;
    Ok(())
}

// ── Organization Member ops ──────────────────────────────────

/// Add a member to an organization.
pub async fn add_org_member<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    user_id: i64,
    role: &str,
) -> Result<organization_member::Model> {
    let model = organization_member::ActiveModel {
        org_id: Set(org_id),
        user_id: Set(user_id),
        role: Set(role.to_string()),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    };
    model.insert(db).await.context("db: add org member")
}

/// Remove a member from an organization.
pub async fn remove_org_member<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    user_id: i64,
) -> Result<()> {
    let member = organization_member::Entity::find()
        .filter(organization_member::Column::OrgId.eq(org_id))
        .filter(organization_member::Column::UserId.eq(user_id))
        .one(db)
        .await
        .context("db: find org member")?;

    if let Some(m) = member {
        m.delete(db).await.context("db: remove org member")?;
    }
    Ok(())
}

/// Hand an organization to a new owner.
pub async fn set_owner(db: &DatabaseConnection, org_id: i64, owner_id: i64) -> Result<()> {
    use sea_orm::TransactionTrait;

    let tx = db.begin().await.context("db: begin owner change")?;

    let model = organization::Entity::find_by_id(org_id)
        .one(&tx)
        .await
        .context("db: find organization for owner change")?
        .ok_or_else(|| anyhow::anyhow!("organization {} not found", org_id))?;
    let mut active: organization::ActiveModel = model.into();
    active.owner_id = Set(owner_id);
    active.updated_at = Set(chrono::Utc::now());
    active
        .update(&tx)
        .await
        .context("db: set organization owner")?;

    // A repository an organization owns records the organization's *owner user*
    // in `repositories.owner_id`, and that column cascades on delete. Leaving it
    // on the previous owner means deleting that account silently deletes the
    // organization's repository rows — the directories stay on disk as orphans
    // and every view answers 404. Move them with the ownership, in the same
    // transaction, so the two cannot disagree.
    repository::Entity::update_many()
        .col_expr(repository::Column::OwnerId, Expr::value(owner_id))
        .col_expr(
            repository::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(repository::Column::OrgId.eq(org_id))
        .exec(&tx)
        .await
        .context("db: move organization repositories to the new owner")?;

    tx.commit().await.context("db: commit owner change")?;
    Ok(())
}

/// Remove a membership **unless it is the organization's last owner**, in one
/// statement.
///
/// Same race as the administrator guard: counting owners and then deleting lets
/// two owners remove each other and leaves the organization with none. The
/// condition travels with the `DELETE`, so the database decides.
///
/// Returns `true` when a row was removed. `false` means the guard held (the row
/// is still there) or there was nothing to remove; the caller has already
/// looked the membership up, so it reads as "the guard held".
pub async fn remove_org_member_guarding_last_owner<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    user_id: i64,
) -> Result<bool> {
    let backend = db.get_database_backend();
    // The row may only go when it is not an owner, or another owner remains.
    let sql = "DELETE FROM organization_members \
                 WHERE org_id = ? AND user_id = ? \
                   AND (role <> 'owner' \
                        OR EXISTS (SELECT 1 FROM organization_members AS other \
                                   WHERE other.org_id = ? AND other.role = 'owner' \
                                     AND other.user_id <> ?))";
    let statement = sea_orm::Statement::from_sql_and_values(
        backend,
        crate::prepare_sql(backend, sql),
        [org_id.into(), user_id.into(), org_id.into(), user_id.into()],
    );
    let result = db
        .execute_raw(statement)
        .await
        .context("db: guarded org member delete")?;
    Ok(result.rows_affected() > 0)
}
/// Remove every organization and team membership a user has.
///
/// `organization_members` and `team_members` hold plain user ids with no
/// foreign key to `users`, so deleting an account leaves them behind pointing
/// at nothing unless they are removed first.
pub async fn remove_all_memberships_for_user<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
) -> Result<()> {
    organization_member::Entity::delete_many()
        .filter(organization_member::Column::UserId.eq(user_id))
        .exec(db)
        .await
        .context("db: remove organization memberships")?;
    team_member::Entity::delete_many()
        .filter(team_member::Column::UserId.eq(user_id))
        .exec(db)
        .await
        .context("db: remove team memberships")?;
    Ok(())
}
/// List members of an organization.
pub async fn list_org_members<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
) -> Result<Vec<organization_member::Model>> {
    organization_member::Entity::find()
        .filter(organization_member::Column::OrgId.eq(org_id))
        .all(db)
        .await
        .context("db: list org members")
}

/// Check if a user is a member of an organization.
pub async fn is_org_member<C: ConnectionTrait>(db: &C, org_id: i64, user_id: i64) -> Result<bool> {
    let member = organization_member::Entity::find()
        .filter(organization_member::Column::OrgId.eq(org_id))
        .filter(organization_member::Column::UserId.eq(user_id))
        .one(db)
        .await
        .context("db: check org membership")?;

    Ok(member.is_some())
}

/// Find a specific org member (returns the membership model).
pub async fn find_org_member<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    user_id: i64,
) -> Result<Option<organization_member::Model>> {
    organization_member::Entity::find()
        .filter(organization_member::Column::OrgId.eq(org_id))
        .filter(organization_member::Column::UserId.eq(user_id))
        .one(db)
        .await
        .context("db: find org member")
}

// ── Team ops ────────────────────────────────────────────────

/// Create a team within an organization.
pub async fn create_team<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    name: &str,
    description: Option<&str>,
    permission: &str,
) -> Result<team::Model> {
    let now = chrono::Utc::now();
    let model = team::ActiveModel {
        org_id: Set(org_id),
        name: Set(name.to_string()),
        description: Set(description.map(|s| s.to_string())),
        permission: Set(permission.to_string()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    model.insert(db).await.context("db: create team")
}

/// Get a team by ID.
pub async fn get_team<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<team::Model>> {
    team::Entity::find_by_id(id)
        .one(db)
        .await
        .context("db: get team")
}

pub async fn find_team_by_name<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    name: &str,
) -> Result<Option<team::Model>> {
    team::Entity::find()
        .filter(team::Column::OrgId.eq(org_id))
        .filter(team::Column::Name.eq(name))
        .one(db)
        .await
        .context("db: find team by name")
}

/// List teams for an organization.
pub async fn list_org_teams<C: ConnectionTrait>(db: &C, org_id: i64) -> Result<Vec<team::Model>> {
    team::Entity::find()
        .filter(team::Column::OrgId.eq(org_id))
        .all(db)
        .await
        .context("db: list org teams")
}

/// Delete a team.
pub async fn delete_team<C: ConnectionTrait>(db: &C, id: i64) -> Result<()> {
    let model = team::Entity::find_by_id(id)
        .one(db)
        .await
        .context("db: find team for delete")?
        .ok_or_else(|| anyhow::anyhow!("team {} not found", id))?;

    model.delete(db).await.context("db: delete team")?;
    Ok(())
}

// ── Team Member ops ──────────────────────────────────────────

/// Add a member to a team.
pub async fn add_team_member<C: ConnectionTrait>(
    db: &C,
    team_id: i64,
    user_id: i64,
    role: &str,
) -> Result<team_member::Model> {
    let model = team_member::ActiveModel {
        team_id: Set(team_id),
        user_id: Set(user_id),
        role: Set(role.to_string()),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    };
    model.insert(db).await.context("db: add team member")
}

/// Remove a member from a team.
pub async fn remove_team_member<C: ConnectionTrait>(
    db: &C,
    team_id: i64,
    user_id: i64,
) -> Result<()> {
    let member = team_member::Entity::find()
        .filter(team_member::Column::TeamId.eq(team_id))
        .filter(team_member::Column::UserId.eq(user_id))
        .one(db)
        .await
        .context("db: find team member")?;

    if let Some(m) = member {
        m.delete(db).await.context("db: remove team member")?;
    }
    Ok(())
}

/// List members of a team.
pub async fn list_team_members<C: ConnectionTrait>(
    db: &C,
    team_id: i64,
) -> Result<Vec<team_member::Model>> {
    team_member::Entity::find()
        .filter(team_member::Column::TeamId.eq(team_id))
        .all(db)
        .await
        .context("db: list team members")
}

/// Check if a user is a member of a team.
pub async fn is_team_member<C: ConnectionTrait>(
    db: &C,
    team_id: i64,
    user_id: i64,
) -> Result<bool> {
    let member = team_member::Entity::find()
        .filter(team_member::Column::TeamId.eq(team_id))
        .filter(team_member::Column::UserId.eq(user_id))
        .one(db)
        .await
        .context("db: check team membership")?;

    Ok(member.is_some())
}

/// List teams that a user belongs to (across all orgs).
pub async fn list_user_teams<C: ConnectionTrait>(db: &C, user_id: i64) -> Result<Vec<team::Model>> {
    let memberships = team_member::Entity::find()
        .filter(team_member::Column::UserId.eq(user_id))
        .all(db)
        .await
        .context("db: list user team memberships")?;

    let team_ids: Vec<i64> = memberships.iter().map(|m| m.team_id).collect();
    if team_ids.is_empty() {
        return Ok(Vec::new());
    }

    team::Entity::find()
        .filter(team::Column::Id.is_in(team_ids))
        .all(db)
        .await
        .context("db: list user teams")
}

/// Whether a user's write/admin team grants access to a specific repository.
///
/// The team only counts when it has **no** repo mapping (the historical,
/// org-wide behaviour) or when it is mapped to exactly this repository. A team
/// with `permission = 'read'` never grants write and is not consulted here.
pub async fn is_member_of_write_team_for_repo<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    user_id: i64,
    repo_id: i64,
) -> Result<bool> {
    let backend = db.get_database_backend();
    let result = db
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            crate::prepare_sql(
                backend,
                r#"SELECT COUNT(*) as cnt
               FROM team_members tm
               JOIN teams t ON t.id = tm.team_id
               WHERE t.org_id = ? AND tm.user_id = ? AND t.permission IN ('write', 'admin')
                 AND (NOT EXISTS (SELECT 1 FROM team_repositories tr WHERE tr.team_id = t.id)
                      OR EXISTS (SELECT 1 FROM team_repositories tr2 WHERE tr2.team_id = t.id AND tr2.repo_id = ?))"#,
            ),
            [Value::from(org_id), Value::from(user_id), Value::from(repo_id)],
        ))
        .await
        .context("db: check repo-scoped write team membership")?;

    let count: i64 = result
        .and_then(|row| row.try_get::<i64>("", "cnt").ok())
        .unwrap_or(0);
    Ok(count > 0)
}

// NOTE: there is deliberately no `is_member_of_read_team_for_repo`.
//
// `repo::service::can_read_repo` grants read access to *any* member of the
// owning organization, so team `permission = 'read'` has no effect today.
// A repo-scoped read helper only becomes meaningful once the read model itself
// is narrowed to teams; adding one now would be dead code that looks like an
// enforced boundary. See `can_read_repo` for the current rule.

/// List the repositories a team is mapped to.
pub async fn list_team_repositories<C: ConnectionTrait>(
    db: &C,
    team_id: i64,
) -> Result<Vec<crate::entities::team_repository::Model>> {
    use crate::entities::team_repository::{Column, Entity};
    Entity::find()
        .filter(Column::TeamId.eq(team_id))
        .all(db)
        .await
        .context("db: list team repositories")
}

/// Replace a team's repository mapping.
///
/// Passing an empty list removes every mapping, which restores the org-wide
/// (historical) behaviour for that team.
pub async fn set_team_repositories(
    db: &DatabaseConnection,
    team_id: i64,
    repo_ids: &[i64],
) -> Result<()> {
    use crate::entities::team_repository::{ActiveModel, Column, Entity};
    let txn = db
        .begin()
        .await
        .context("db: begin set team repositories")?;
    Entity::delete_many()
        .filter(Column::TeamId.eq(team_id))
        .exec(&txn)
        .await
        .context("db: clear team repositories")?;
    let now = chrono::Utc::now();
    let mut seen = std::collections::HashSet::new();
    for repo_id in repo_ids {
        if !seen.insert(*repo_id) {
            continue;
        }
        ActiveModel {
            id: NotSet,
            team_id: Set(team_id),
            repo_id: Set(*repo_id),
            created_at: Set(now),
        }
        .insert(&txn)
        .await
        .context("db: insert team repository")?;
    }
    txn.commit().await.context("db: commit team repositories")?;
    Ok(())
}
/// Check whether a user belongs to an admin-permission team in an organization.
pub async fn is_member_of_admin_team<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    user_id: i64,
) -> Result<bool> {
    let backend = db.get_database_backend();
    let result = db
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            crate::prepare_sql(
                backend,
                r#"SELECT COUNT(*) as cnt
               FROM team_members tm
               JOIN teams t ON t.id = tm.team_id
               WHERE t.org_id = ? AND tm.user_id = ? AND t.permission = 'admin'"#,
            ),
            [Value::from(org_id), Value::from(user_id)],
        ))
        .await
        .context("db: check admin team membership")?;
    let count: i64 = result
        .and_then(|row| row.try_get::<i64>("", "cnt").ok())
        .unwrap_or(0);
    Ok(count > 0)
}
