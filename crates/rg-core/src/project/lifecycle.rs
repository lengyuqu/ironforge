//! Explicit associations, templates and recoverable project deletion.

use chrono::Utc;
use rg_db::entities::{project, project_link, repository, team};
use rg_db::ops::{org_ops, project_ops, repo_ops, user_ops};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Select, Set,
};

use super::{
    access::{self, Actor, Role},
    service, ProjectError, ProjectResult,
};

#[derive(Clone, Copy, Debug)]
pub enum LinkKind {
    Repository,
    Team,
}

#[derive(Debug)]
pub struct Link {
    pub kind: LinkKind,
    pub target_id: i64,
    pub target: String,
}

#[derive(Debug)]
pub struct LinkChange {
    pub link: Link,
    pub changed: bool,
}

fn missing_project() -> ProjectError {
    ProjectError::NotFound("project not found".into())
}

fn missing_target() -> ProjectError {
    ProjectError::NotFound("project association target not found".into())
}

fn namespace_projects(actor: Actor<'_>) -> Select<project::Entity> {
    let query = project::Entity::find();
    match actor.organization_id {
        Some(id) => query.filter(project::Column::OrganizationId.eq(id)),
        None => query
            .filter(project::Column::OrganizationId.is_null())
            .filter(project::Column::OwnerId.eq(actor.id)),
    }
}

fn require_unrestricted(actor: Actor<'_>) -> ProjectResult<()> {
    if actor.allow_repos.is_some() {
        return Err(ProjectError::Forbidden(
            "this project operation requires an unrestricted credential".into(),
        ));
    }
    Ok(())
}

async fn visible_project<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    row: &project::Model,
    minimum: Role,
) -> ProjectResult<()> {
    if access::role_for(db, actor, row)
        .await?
        .is_none_or(|role| role < minimum)
    {
        return Err(missing_project());
    }
    Ok(())
}

pub async fn list_deleted(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    id: Option<i64>,
    offset: u64,
    limit: u64,
) -> ProjectResult<(Vec<project::Model>, u64)> {
    require_unrestricted(actor)?;
    if let Some(id) = actor.organization_id {
        access::effective_org(db, id, actor).await?;
    }
    let mut query = namespace_projects(actor).filter(project::Column::DeletedAt.is_not_null());
    if let Some(id) = id {
        query = query.filter(project::Column::Id.eq(id));
    }
    let rows = query
        .order_by_desc(project::Column::DeletedAt)
        .order_by_desc(project::Column::Id)
        .all(db)
        .await?;
    let mut visible = Vec::new();
    for row in rows {
        if access::role_for(db, actor, &row).await? == Some(Role::Manager) {
            visible.push(row);
        }
    }
    let total = visible.len() as u64;
    Ok((
        visible
            .into_iter()
            .skip(offset.min(total) as usize)
            .take(limit as usize)
            .collect(),
        total,
    ))
}

pub async fn set_deleted(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    id: i64,
    deleted: bool,
    expected_version: i64,
) -> ProjectResult<project::Model> {
    require_unrestricted(actor)?;
    let tx = access::begin(db).await?;
    if !deleted {
        access::lock_namespace(&tx, actor).await?;
    }
    let project = project_ops::lock_project_for_item_write(&tx, id)
        .await?
        .ok_or_else(missing_project)?;
    visible_project(&tx, actor, &project, Role::Manager).await?;
    access::authorize_locked(&tx, actor, &project, Role::Manager).await?;
    access::check_version(expected_version, project.version)?;
    if project.deleted_at.is_some() == deleted {
        tx.commit().await?;
        return Ok(project);
    }
    if !deleted {
        let name = project.name.to_lowercase();
        let active = namespace_projects(actor)
            .filter(project::Column::DeletedAt.is_null())
            .select_only()
            .column(project::Column::Name)
            .into_tuple::<String>()
            .all(&tx)
            .await?;
        if active.into_iter().any(|other| other.to_lowercase() == name) {
            return Err(ProjectError::Conflict(
                "an active project in this namespace already has this name".into(),
            ));
        }
    }
    let version = project.version;
    let mut update: project::ActiveModel = project.into();
    let now = Utc::now();
    update.deleted_at = Set(deleted.then_some(now));
    update.version = Set(version + 1);
    update.updated_at = Set(now);
    let result = update.update(&tx).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn set_template(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    id: i64,
    is_template: bool,
    expected_version: i64,
) -> ProjectResult<project::Model> {
    let tx = access::begin(db).await?;
    let row = access::lock(&tx, actor, id, Role::Manager).await?;
    access::check_version(expected_version, row.version)?;
    if row.is_template == is_template {
        tx.commit().await?;
        return Ok(row);
    }
    let version = row.version;
    let mut update: project::ActiveModel = row.into();
    update.is_template = Set(is_template);
    update.version = Set(version + 1);
    update.updated_at = Set(Utc::now());
    let result = update.update(&tx).await?;
    tx.commit().await?;
    Ok(result)
}

async fn visible_repository<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    repo: repository::Model,
) -> ProjectResult<Option<Link>> {
    if repo.deleted_at.is_some() {
        return Ok(None);
    }
    let Some(target) = service::repo_ref(db, &repo).await else {
        return Ok(None);
    };
    if !service::token_allows_repo(actor.allow_repos, &target.owner, &target.name)
        || !crate::repo::service::project_repo_access(db, &repo, actor.id, false).await?
    {
        return Ok(None);
    }
    Ok(Some(Link {
        kind: LinkKind::Repository,
        target_id: target.id,
        target: format!("{}/{}", target.owner, target.name),
    }))
}

async fn visible_team<C: ConnectionTrait>(
    db: &C,
    actor: Actor<'_>,
    team: team::Model,
) -> ProjectResult<Option<Link>> {
    if actor.organization_id != Some(team.org_id) || actor.allow_repos.is_some() {
        return Ok(None);
    }
    let org = match access::effective_org(db, team.org_id, actor).await {
        Ok(org) => org,
        Err(ProjectError::Forbidden(_) | ProjectError::NotFound(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(Link {
        kind: LinkKind::Team,
        target_id: team.id,
        target: format!("{}/{}", org.name, team.name),
    }))
}

pub async fn list_links(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<Vec<Link>> {
    let row = project_ops::find_project_by_id(db, project_id)
        .await?
        .ok_or_else(missing_project)?;
    visible_project(db, actor, &row, Role::Viewer).await?;
    let rows = project_link::Entity::find()
        .filter(project_link::Column::ProjectId.eq(project_id))
        .order_by_asc(project_link::Column::Id)
        .all(db)
        .await?;
    let mut links = Vec::new();
    for row in rows {
        let link = if let Some(id) = row.repository_id {
            match repo_ops::find_by_id(db, id).await? {
                Some(repo) => visible_repository(db, actor, repo).await?,
                None => None,
            }
        } else if let Some(id) = row.team_id {
            match org_ops::get_team(db, id).await? {
                Some(team) => visible_team(db, actor, team).await?,
                None => None,
            }
        } else {
            None
        };
        links.extend(link);
    }
    Ok(links)
}

/// Check both target permissions and the current target path after taking its row lock.
async fn link_target(
    tx: &DatabaseTransaction,
    actor: Actor<'_>,
    kind: LinkKind,
    target: &str,
) -> ProjectResult<Link> {
    let (namespace, name) = target
        .split_once('/')
        .filter(|(namespace, name)| {
            !namespace.is_empty()
                && !name.is_empty()
                && (!matches!(kind, LinkKind::Repository) || !name.contains('/'))
        })
        .ok_or_else(|| {
            ProjectError::InvalidInput("association target must be namespace/name".into())
        })?;
    match kind {
        LinkKind::Repository => {
            let candidate = if let Some(user) = user_ops::find_by_username(tx, namespace).await? {
                repo_ops::find_by_owner_and_name(tx, user.id, name).await?
            } else if let Some(org) = org_ops::get_org_by_name(tx, namespace).await? {
                repo_ops::find_by_org_and_name(tx, org.id, name).await?
            } else {
                None
            }
            .ok_or_else(missing_target)?;
            let mut query = repository::Entity::find_by_id(candidate.id);
            if tx.get_database_backend() != DatabaseBackend::Sqlite {
                query = query.lock_shared();
            }
            let repo = query
                .one(tx)
                .await?
                .filter(|row| {
                    row.name == candidate.name
                        && row.owner_id == candidate.owner_id
                        && row.org_id == candidate.org_id
                })
                .ok_or_else(missing_target)?;
            let link = visible_repository(tx, actor, repo.clone())
                .await?
                .ok_or_else(missing_target)?;
            if !crate::repo::service::project_repo_access(tx, &repo, actor.id, true).await? {
                return Err(ProjectError::Forbidden(
                    "repository write access required".into(),
                ));
            }
            Ok(link)
        }
        LinkKind::Team => {
            let org_id = actor.organization_id.ok_or_else(missing_target)?;
            let org = access::effective_org(tx, org_id, actor).await?;
            if !org.name.eq_ignore_ascii_case(namespace) || actor.allow_repos.is_some() {
                return Err(missing_target());
            }
            let mut query = team::Entity::find()
                .filter(team::Column::OrgId.eq(org_id))
                .filter(team::Column::Name.eq(name));
            if tx.get_database_backend() != DatabaseBackend::Sqlite {
                query = query.lock_shared();
            }
            let team = query.one(tx).await?.ok_or_else(missing_target)?;
            let link = visible_team(tx, actor, team)
                .await?
                .ok_or_else(missing_target)?;
            if !crate::org::can_admin_org(tx, org_id, actor.id).await? {
                return Err(ProjectError::Forbidden(
                    "organization administration required".into(),
                ));
            }
            Ok(link)
        }
    }
}

pub async fn set_link(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    id: i64,
    kind: LinkKind,
    target: &str,
    linked: bool,
) -> ProjectResult<LinkChange> {
    let tx = access::begin(db).await?;
    let row = project_ops::lock_project_for_item_write(&tx, id)
        .await?
        .filter(|row| row.deleted_at.is_none())
        .ok_or_else(missing_project)?;
    visible_project(&tx, actor, &row, Role::Viewer).await?;
    access::authorize_locked(&tx, actor, &row, Role::Manager).await?;
    let link = link_target(&tx, actor, kind, target).await?;
    let (column, repository_id, team_id) = match kind {
        LinkKind::Repository => (
            project_link::Column::RepositoryId,
            Some(link.target_id),
            None,
        ),
        LinkKind::Team => (project_link::Column::TeamId, None, Some(link.target_id)),
    };
    let current = project_link::Entity::find()
        .filter(project_link::Column::ProjectId.eq(id))
        .filter(column.eq(link.target_id))
        .one(&tx)
        .await?;
    let changed = match (linked, current) {
        (true, None) => {
            project_link::ActiveModel {
                project_id: Set(id),
                repository_id: Set(repository_id),
                team_id: Set(team_id),
                ..Default::default()
            }
            .insert(&tx)
            .await?;
            true
        }
        (false, Some(current)) => {
            project_link::Entity::delete_by_id(current.id)
                .exec(&tx)
                .await?;
            true
        }
        _ => false,
    };
    if changed {
        access::touch_project(&tx, &row).await?;
    }
    tx.commit().await?;
    Ok(LinkChange { link, changed })
}
