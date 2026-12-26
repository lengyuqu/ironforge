//! CI configuration storage. Scope replacements and their audit rows commit together.

use anyhow::{Context, Result};
use sea_orm::{
    sea_query::{Expr, Query},
    *,
};
use serde_json::{json, Value};

use crate::entities::{
    audit_log, ci_environment, ci_environment_secret as es, ci_job_secret_mask as mask,
    ci_org_config as cfg, ci_org_config_repository as selection, organization, repository,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Secret,
    Variable,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Variable => "variable",
        }
    }
}

pub struct OrgWrite<'a> {
    pub owner: i64,
    pub actor: i64,
    pub kind: Kind,
    pub name: &'a str,
    pub payload: String,
    pub visibility: &'a str,
    pub repositories: &'a [i64],
}

#[derive(Debug, thiserror::Error)]
pub enum ScopeError {
    #[error("selected repository is not an active repository in this organization")]
    InvalidRepository,
    #[error("CI configuration scope no longer exists")]
    ScopeMissing,
}

fn org_query(org_id: i64, kind: Kind) -> Select<cfg::Entity> {
    cfg::Entity::find()
        .filter(cfg::Column::OrgId.eq(org_id))
        .filter(cfg::Column::Kind.eq(kind.as_str()))
}

pub async fn org_list(db: &DatabaseConnection, org_id: i64, kind: Kind) -> Result<Vec<cfg::Model>> {
    Ok(org_query(org_id, kind)
        .order_by_asc(cfg::Column::Name)
        .all(db)
        .await?)
}

pub async fn org_get<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    kind: Kind,
    name: &str,
) -> Result<Option<cfg::Model>> {
    Ok(org_query(org_id, kind)
        .filter(cfg::Column::Name.eq(name))
        .one(db)
        .await?)
}

pub async fn repository_ids<C: ConnectionTrait>(db: &C, config_id: i64) -> Result<Vec<i64>> {
    Ok(selection::Entity::find()
        .select_only()
        .column(selection::Column::RepoId)
        .filter(selection::Column::ConfigId.eq(config_id))
        .order_by_asc(selection::Column::RepoId)
        .into_tuple()
        .all(db)
        .await?)
}

pub async fn eligible(
    db: &DatabaseConnection,
    repo: &repository::Model,
) -> Result<Vec<cfg::Model>> {
    let Some(org) = repo.org_id else {
        return Ok(Vec::new());
    };
    let selected = Query::select()
        .column(selection::Column::ConfigId)
        .from(selection::Entity)
        .and_where(Expr::col(selection::Column::RepoId).eq(repo.id))
        .take();
    let mut visible = Condition::any().add(cfg::Column::Visibility.eq("all")).add(
        Condition::all()
            .add(cfg::Column::Visibility.eq("selected"))
            .add(cfg::Column::Id.in_subquery(selected)),
    );
    if repo.is_private {
        visible = visible.add(cfg::Column::Visibility.eq("private"));
    }
    Ok(cfg::Entity::find()
        .filter(cfg::Column::OrgId.eq(org))
        .filter(visible)
        .order_by_asc(cfg::Column::Name)
        .all(db)
        .await?)
}

// Lock the owning row before reading other state so SQLite upgrades to a
// writer before its first read, and row-locking backends serialize edits.
pub async fn begin_org_write(db: &DatabaseConnection, org: i64) -> Result<DatabaseTransaction> {
    let txn = db.begin().await?;
    organization::Entity::update_many()
        .filter(organization::Column::Id.eq(org))
        .col_expr(
            organization::Column::Id,
            Expr::col(organization::Column::Id),
        )
        .exec(&txn)
        .await?;
    if organization::Entity::find_by_id(org)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(ScopeError::ScopeMissing.into());
    }
    Ok(txn)
}

pub async fn begin_environment_write(
    db: &DatabaseConnection,
    env: i64,
) -> Result<DatabaseTransaction> {
    let txn = db.begin().await?;
    ci_environment::Entity::update_many()
        .filter(ci_environment::Column::Id.eq(env))
        .col_expr(
            ci_environment::Column::Id,
            Expr::col(ci_environment::Column::Id),
        )
        .exec(&txn)
        .await?;
    if ci_environment::Entity::find_by_id(env)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(ScopeError::ScopeMissing.into());
    }
    Ok(txn)
}

pub async fn org_set(db: &DatabaseConnection, write: OrgWrite<'_>) -> Result<cfg::Model> {
    let txn = begin_org_write(db, write.owner).await?;
    org_set_locked(txn, write).await
}

/// Use the same transaction for authorization and the configuration change.
pub async fn org_set_locked(txn: DatabaseTransaction, write: OrgWrite<'_>) -> Result<cfg::Model> {
    if !write.repositories.is_empty() {
        let count = repository::Entity::find()
            .filter(repository::Column::OrgId.eq(write.owner))
            .filter(repository::Column::DeletedAt.is_null())
            .filter(repository::Column::Id.is_in(write.repositories.iter().copied()))
            .count(&txn)
            .await?;
        if count != write.repositories.len() as u64 {
            return Err(ScopeError::InvalidRepository.into());
        }
    }
    let now = chrono::Utc::now();
    let (model, action, scope_changed) =
        match org_get(&txn, write.owner, write.kind, write.name).await? {
            Some(old) => {
                let changed = old.visibility != write.visibility
                    || repository_ids(&txn, old.id).await? != write.repositories;
                let mut active: cfg::ActiveModel = old.into();
                active.payload = Set(write.payload);
                active.visibility = Set(write.visibility.into());
                active.updated_at = Set(now);
                (active.update(&txn).await?, "ci.config.update", changed)
            }
            None => {
                let model = cfg::ActiveModel {
                    org_id: Set(write.owner),
                    kind: Set(write.kind.as_str().into()),
                    name: Set(write.name.into()),
                    visibility: Set(write.visibility.into()),
                    payload: Set(write.payload),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(&txn)
                .await?;
                (model, "ci.config.create", false)
            }
        };
    selection::Entity::delete_many()
        .filter(selection::Column::ConfigId.eq(model.id))
        .exec(&txn)
        .await?;
    if !write.repositories.is_empty() {
        selection::Entity::insert_many(write.repositories.iter().map(|repo_id| {
            selection::ActiveModel {
                config_id: Set(model.id),
                repo_id: Set(*repo_id),
                ..Default::default()
            }
        }))
        .exec(&txn)
        .await?;
    }
    audit(
        &txn,
        write.actor,
        action,
        "organization",
        write.owner,
        write.name,
        json!({
            "kind": write.kind.as_str(),
            "visibility": write.visibility,
            "repository_ids": write.repositories,
            "scope_changed": scope_changed,
        }),
    )
    .await?;
    txn.commit().await?;
    Ok(model)
}

pub async fn org_delete(
    db: &DatabaseConnection,
    org: i64,
    actor: i64,
    kind: Kind,
    name: &str,
) -> Result<bool> {
    let txn = begin_org_write(db, org).await?;
    org_delete_locked(txn, org, actor, kind, name).await
}

/// Use the same transaction for authorization and the configuration change.
pub async fn org_delete_locked(
    txn: DatabaseTransaction,
    org: i64,
    actor: i64,
    kind: Kind,
    name: &str,
) -> Result<bool> {
    let Some(model) = org_get(&txn, org, kind, name).await? else {
        return Ok(false);
    };
    cfg::Entity::delete_by_id(model.id).exec(&txn).await?;
    audit(
        &txn,
        actor,
        "ci.config.delete",
        "organization",
        org,
        name,
        json!({
            "kind": kind.as_str(),
            "visibility": model.visibility,
        }),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

pub async fn env_list(db: &DatabaseConnection, id: i64) -> Result<Vec<es::Model>> {
    Ok(es::Entity::find()
        .filter(es::Column::EnvironmentId.eq(id))
        .order_by_asc(es::Column::Name)
        .all(db)
        .await?)
}

fn env_query(environment_id: i64, name: &str) -> Select<es::Entity> {
    es::Entity::find()
        .filter(es::Column::EnvironmentId.eq(environment_id))
        .filter(es::Column::Name.eq(name))
}

pub async fn env_set(
    db: &DatabaseConnection,
    id: i64,
    actor: i64,
    name: &str,
    encrypted: String,
) -> Result<es::Model> {
    let txn = begin_environment_write(db, id).await?;
    env_set_locked(txn, id, actor, name, encrypted).await
}

/// Use the same transaction for authorization and the configuration change.
pub async fn env_set_locked(
    txn: DatabaseTransaction,
    id: i64,
    actor: i64,
    name: &str,
    encrypted: String,
) -> Result<es::Model> {
    let now = chrono::Utc::now();
    let (model, action) = match env_query(id, name).one(&txn).await? {
        Some(old) => {
            let mut active: es::ActiveModel = old.into();
            active.encrypted_value = Set(encrypted);
            active.updated_at = Set(now);
            (active.update(&txn).await?, "ci.config.update")
        }
        None => {
            let model = es::ActiveModel {
                environment_id: Set(id),
                name: Set(name.into()),
                encrypted_value: Set(encrypted),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
            (model, "ci.config.create")
        }
    };
    audit(
        &txn,
        actor,
        action,
        "environment",
        id,
        name,
        json!({"kind": "secret"}),
    )
    .await?;
    txn.commit().await?;
    Ok(model)
}

pub async fn env_delete(db: &DatabaseConnection, id: i64, actor: i64, name: &str) -> Result<bool> {
    let txn = begin_environment_write(db, id).await?;
    env_delete_locked(txn, id, actor, name).await
}

/// Use the same transaction for authorization and the configuration change.
pub async fn env_delete_locked(
    txn: DatabaseTransaction,
    id: i64,
    actor: i64,
    name: &str,
) -> Result<bool> {
    let Some(model) = env_query(id, name).one(&txn).await? else {
        return Ok(false);
    };
    es::Entity::delete_by_id(model.id).exec(&txn).await?;
    audit(
        &txn,
        actor,
        "ci.config.delete",
        "environment",
        id,
        name,
        json!({"kind": "secret"}),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

pub async fn save_mask(
    db: &DatabaseConnection,
    job_id: i64,
    encrypted_values: String,
) -> Result<()> {
    let row = mask::ActiveModel {
        id: Set(i32::try_from(job_id)?),
        encrypted_values: Set(encrypted_values),
    };
    mask::Entity::insert(row)
        .on_conflict(
            sea_query::OnConflict::column(mask::Column::Id)
                .update_column(mask::Column::EncryptedValues)
                .to_owned(),
        )
        .exec_without_returning(db)
        .await
        .context("db: save external job redaction mask")?;
    Ok(())
}

pub async fn load_mask(db: &DatabaseConnection, job_id: i64) -> Result<Option<String>> {
    Ok(mask::Entity::find_by_id(i32::try_from(job_id)?)
        .one(db)
        .await?
        .map(|row| row.encrypted_values))
}

async fn audit(
    txn: &DatabaseTransaction,
    actor: i64,
    action: &str,
    resource_type: &str,
    id: i64,
    name: &str,
    details: Value,
) -> Result<()> {
    audit_log::Entity::insert(audit_log::ActiveModel {
        user_id: Set(Some(actor)),
        action: Set(action.into()),
        resource_type: Set(Some(resource_type.into())),
        resource_id: Set(Some(id)),
        resource_name: Set(Some(name.into())),
        details: Set(Some(details.to_string())),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    })
    .exec_without_returning(txn)
    .await
    .context("db: audit CI configuration change")?;
    Ok(())
}
