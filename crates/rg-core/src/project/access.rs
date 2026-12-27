//! Project-scoped authorization over current organization membership.

use chrono::Utc;
use rg_db::entities::{organization, organization_member, project, project_member_role, user};
use rg_db::ops::{org_ops, project_ops, token_ops, user_ops};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    DatabaseTransaction, EntityTrait, IsolationLevel, QueryFilter, QuerySelect, Set,
    TransactionTrait,
};
use serde::Serialize;

use super::{ProjectError, ProjectResult, VISIBILITY_ORGANIZATION};

#[derive(Clone, Copy)]
pub struct Actor<'a> {
    pub id: i64,
    pub organization_id: Option<i64>,
    pub token_id: Option<i64>,
    pub allow_repos: Option<&'a [String]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Editor,
    Manager,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Manager => "manager",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "viewer" => Some(Self::Viewer),
            "editor" => Some(Self::Editor),
            "manager" => Some(Self::Manager),
            _ => None,
        }
    }
}

fn denied() -> ProjectError {
    ProjectError::Forbidden("project access denied".into())
}

pub(super) async fn begin(db: &DatabaseConnection) -> ProjectResult<DatabaseTransaction> {
    // A write can wait on an organization, project or source lock before
    // checking a grant again. Use a fresh snapshot for every check after a wait.
    if db.get_database_backend() == DatabaseBackend::MySql {
        Ok(db
            .begin_with_config(Some(IsolationLevel::ReadCommitted), None)
            .await?)
    } else {
        let tx = db.begin().await?;
        if db.get_database_backend() == DatabaseBackend::Sqlite {
            tx.execute_unprepared("UPDATE projects SET id = id WHERE 0")
                .await?;
        }
        Ok(tx)
    }
}

pub(super) async fn current_token<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
) -> ProjectResult<()> {
    if let Some(id) = actor.token_id {
        let token = token_ops::find_by_id(db, id).await?.ok_or_else(denied)?;
        if token.user_id != actor.id
            || token
                .expires_at
                .is_some_and(|expires| expires <= Utc::now())
            || !crate::auth::pat_scope::has_scope(&token.scopes, "repo:write")
        {
            return Err(denied());
        }
    }
    Ok(())
}

fn inherited_manager(org: &organization::Model, member: &organization_member::Model) -> bool {
    member.user_id == org.owner_id || matches!(member.role.as_str(), "owner" | "admin")
}

async fn org_member<C: ConnectionTrait>(
    db: &C,
    org: &organization::Model,
    user: i64,
) -> ProjectResult<Option<organization_member::Model>> {
    Ok(org_ops::find_org_member(db, org.id, user).await?)
}

async fn member_role<C: ConnectionTrait>(
    db: &C,
    org: &organization::Model,
    project_id: i64,
    user: i64,
    organization_viewer: bool,
) -> ProjectResult<Option<Role>> {
    let Some(member) = org_member(db, org, user).await? else {
        return Ok(None);
    };
    if inherited_manager(org, &member) {
        return Ok(Some(Role::Manager));
    }
    let grant = project_member_role::Entity::find_by_id((project_id, member.id))
        .one(db)
        .await?;
    Ok(grant
        .and_then(|row| Role::parse(&row.role))
        .or_else(|| organization_viewer.then_some(Role::Viewer)))
}

pub(super) async fn effective_org<C: ConnectionTrait>(
    db: &C,
    organization_id: i64,
    actor: Actor<'_>,
) -> ProjectResult<organization::Model> {
    let org = org_ops::get_org(db, organization_id)
        .await?
        .filter(|org| org.deleted_at.is_none())
        .ok_or_else(|| ProjectError::NotFound("organization not found".into()))?;
    if org_member(db, &org, actor.id).await?.is_none() {
        return Err(denied());
    }
    match crate::agent::owner_cap(db, actor.id).await? {
        crate::agent::OwnerCap::None => Ok(org),
        crate::agent::OwnerCap::Owner(owner) if org_member(db, &org, owner).await?.is_some() => {
            Ok(org)
        }
        _ => Err(denied()),
    }
}

pub async fn resolve_organization(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    name: &str,
) -> ProjectResult<organization::Model> {
    let org = org_ops::get_org_by_name(db, name)
        .await?
        .ok_or_else(|| ProjectError::NotFound("organization not found".into()))?;
    effective_org(db, org.id, actor).await
}

pub async fn role_for<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    row: &project::Model,
) -> ProjectResult<Option<Role>> {
    role_with_visibility(db, actor, row, true).await
}

/// Drafts have no source repository to authorize until conversion.
pub(super) async fn has_explicit_role<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    row: &project::Model,
) -> ProjectResult<bool> {
    Ok(role_with_visibility(db, actor, row, false).await?.is_some())
}

async fn role_with_visibility<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    row: &project::Model,
    include_organization_viewer: bool,
) -> ProjectResult<Option<Role>> {
    if row.organization_id != actor.organization_id {
        return Ok(None);
    }
    let Some(organization_id) = row.organization_id else {
        return Ok((row.owner_id == actor.id).then_some(Role::Manager));
    };
    let Some(org) = org_ops::get_org(db, organization_id)
        .await?
        .filter(|org| org.deleted_at.is_none())
    else {
        return Ok(None);
    };
    let organization_viewer = include_organization_viewer
        && actor.allow_repos.is_none()
        && row.visibility == VISIBILITY_ORGANIZATION;
    let role = member_role(db, &org, row.id, actor.id, organization_viewer).await?;
    let role = match (role, crate::agent::owner_cap(db, actor.id).await?) {
        (role, crate::agent::OwnerCap::None) => role,
        (Some(role), crate::agent::OwnerCap::Owner(owner)) => {
            member_role(db, &org, row.id, owner, organization_viewer)
                .await?
                .map(|owner_role| role.min(owner_role).min(Role::Editor))
        }
        _ => None,
    };
    Ok(role)
}

pub(super) async fn require<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    row: &project::Model,
    minimum: Role,
) -> ProjectResult<Role> {
    if row.organization_id != actor.organization_id {
        return Err(ProjectError::NotFound(
            "project not found in this namespace".into(),
        ));
    }
    role_for(db, actor, row)
        .await?
        .filter(|role| *role >= minimum)
        .ok_or_else(denied)
}

pub(super) async fn get<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    project_id: i64,
    minimum: Role,
) -> ProjectResult<project::Model> {
    let row = project_ops::find_project_by_id(db, project_id)
        .await?
        .ok_or_else(|| ProjectError::NotFound("project not found".into()))?;
    require(db, actor, &row, minimum).await?;
    Ok(row)
}

async fn lock_personal_namespace(tx: &DatabaseTransaction, id: i64) -> ProjectResult<()> {
    let mut query = user::Entity::find_by_id(id);
    if tx.get_database_backend() != DatabaseBackend::Sqlite {
        query = query.lock_exclusive();
    }
    query
        .one(tx)
        .await?
        .ok_or_else(|| ProjectError::NotFound("project owner not found".into()))?;
    Ok(())
}

/// Every write introducing a name takes the namespace lock before a project lock.
pub(super) async fn lock_namespace(
    tx: &DatabaseTransaction,
    actor: Actor<'_>,
) -> ProjectResult<()> {
    if let Some(id) = actor.organization_id {
        org_ops::lock_org(tx, id)
            .await?
            .filter(|org| org.deleted_at.is_none())
            .ok_or_else(|| ProjectError::NotFound("organization not found".into()))?;
        Ok(())
    } else {
        lock_personal_namespace(tx, actor.id).await
    }
}

pub(super) async fn authorize_create(
    tx: &DatabaseTransaction,
    actor: Actor<'_>,
) -> ProjectResult<i64> {
    if let Some(org_id) = actor.organization_id {
        let org = org_ops::lock_org(tx, org_id)
            .await?
            .filter(|org| org.deleted_at.is_none())
            .ok_or_else(|| ProjectError::NotFound("organization not found".into()))?;
        current_token(tx, actor).await?;
        let member = org_member(tx, &org, actor.id).await?.ok_or_else(denied)?;
        if !inherited_manager(&org, &member)
            || actor.allow_repos.is_some()
            || crate::agent::owner_cap(tx, actor.id).await? != crate::agent::OwnerCap::None
        {
            return Err(denied());
        }
        Ok(org.owner_id)
    } else {
        lock_personal_namespace(tx, actor.id).await?;
        current_token(tx, actor).await?;
        Ok(actor.id)
    }
}

pub(super) async fn lock(
    tx: &DatabaseTransaction,
    actor: Actor<'_>,
    id: i64,
    minimum: Role,
) -> ProjectResult<project::Model> {
    let row = project_ops::lock_project_for_item_write(tx, id)
        .await?
        .filter(|row| row.deleted_at.is_none())
        .ok_or_else(|| ProjectError::NotFound("project not found".into()))?;
    authorize_locked(tx, actor, &row, minimum).await?;
    Ok(row)
}

pub(super) async fn authorize_locked(
    tx: &DatabaseTransaction,
    actor: Actor<'_>,
    row: &project::Model,
    minimum: Role,
) -> ProjectResult<()> {
    current_token(tx, actor).await?;
    require(tx, actor, row, minimum).await?;
    if minimum == Role::Manager && actor.organization_id.is_some() && actor.allow_repos.is_some() {
        return Err(denied());
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct MemberRole {
    pub username: String,
    pub role: Role,
    pub inherited: bool,
}

pub async fn roles(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<Vec<MemberRole>> {
    let org_id = actor.organization_id.ok_or_else(denied)?;
    if actor.allow_repos.is_some() {
        return Err(denied());
    }
    get(db, actor, project_id, Role::Manager).await?;
    let org = effective_org(db, org_id, actor).await?;
    let mut roles = Vec::new();
    for member in org_ops::list_org_members(db, org.id).await? {
        let inherited = inherited_manager(&org, &member);
        if let Some(role) = member_role(db, &org, project_id, member.user_id, false).await? {
            if let Some(user) = user_ops::find_by_id(db, member.user_id).await? {
                roles.push(MemberRole {
                    username: user.username,
                    role,
                    inherited,
                });
            }
        }
    }
    roles.sort_by(|a, b| a.username.cmp(&b.username));
    Ok(roles)
}

pub async fn set_role(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    username: &str,
    role: Option<&str>,
    expected_version: i64,
) -> ProjectResult<Option<MemberRole>> {
    let org_id = actor.organization_id.ok_or_else(denied)?;
    let role = role
        .map(|value| {
            Role::parse(value).ok_or_else(|| {
                ProjectError::InvalidInput("role must be viewer, editor or manager".into())
            })
        })
        .transpose()?;
    get(db, actor, project_id, Role::Manager).await?;
    let tx = begin(db).await?;
    let project = lock(&tx, actor, project_id, Role::Manager).await?;
    let org = effective_org(&tx, org_id, actor).await?;
    let user = user_ops::find_by_username(&tx, username)
        .await?
        .ok_or_else(|| ProjectError::NotFound("organization member not found".into()))?;
    let mut member_query = organization_member::Entity::find()
        .filter(organization_member::Column::OrgId.eq(org_id))
        .filter(organization_member::Column::UserId.eq(user.id));
    if tx.get_database_backend() != DatabaseBackend::Sqlite {
        member_query = member_query.lock_shared();
    }
    let member = member_query
        .one(&tx)
        .await?
        .ok_or_else(|| ProjectError::NotFound("organization member not found".into()))?;
    current_token(&tx, actor).await?;
    require(&tx, actor, &project, Role::Manager).await?;
    if inherited_manager(&org, &member) {
        return Err(ProjectError::Conflict(
            "organization managers inherit project management".into(),
        ));
    }
    check_version(expected_version, project.version)?;
    let key = (project_id, member.id);
    let result = match role {
        Some(role) => {
            let current = project_member_role::Entity::find_by_id(key)
                .one(&tx)
                .await?;
            if let Some(current) = current {
                let mut update: project_member_role::ActiveModel = current.into();
                update.role = Set(role.as_str().into());
                update.update(&tx).await?;
            } else {
                project_member_role::ActiveModel {
                    project_id: Set(project_id),
                    membership_id: Set(member.id),
                    role: Set(role.as_str().into()),
                }
                .insert(&tx)
                .await?;
            }
            Some(MemberRole {
                username: user.username,
                role,
                inherited: false,
            })
        }
        None => {
            project_member_role::Entity::delete_by_id(key)
                .exec(&tx)
                .await?;
            None
        }
    };
    touch_project(&tx, &project).await?;
    tx.commit().await?;
    Ok(result)
}

pub(super) fn check_version(expected: i64, current: i64) -> ProjectResult<()> {
    if expected == current {
        Ok(())
    } else {
        Err(ProjectError::VersionConflict {
            current_version: current,
        })
    }
}

pub(super) async fn touch_project(
    tx: &DatabaseTransaction,
    project: &project::Model,
) -> ProjectResult<()> {
    project_ops::update_project_if_version(
        tx,
        project.id,
        project.version,
        project_ops::ProjectChanges::default(),
        Utc::now(),
    )
    .await?
    .ok_or(ProjectError::VersionConflict {
        current_version: project.version,
    })?;
    Ok(())
}
