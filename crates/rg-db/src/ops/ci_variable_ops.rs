use crate::entities::ci_variable::{self, ActiveModel, Entity, Model};
use anyhow::{Context, Result};
use sea_orm::*;
use std::collections::BTreeMap;

pub async fn list_by_repo(db: &DatabaseConnection, repo_id: i64) -> Result<Vec<Model>> {
    Entity::find()
        .filter(ci_variable::Column::RepoId.eq(repo_id))
        .order_by_asc(ci_variable::Column::Name)
        .order_by_asc(ci_variable::Column::Environment)
        .all(db)
        .await
        .context("db: list CI variables")
}

pub async fn find(
    db: &DatabaseConnection,
    repo_id: i64,
    name: &str,
    environment: &str,
) -> Result<Option<Model>> {
    Entity::find()
        .filter(ci_variable::Column::RepoId.eq(repo_id))
        .filter(ci_variable::Column::Name.eq(name))
        .filter(ci_variable::Column::Environment.eq(environment))
        .one(db)
        .await
        .context("db: find CI variable")
}

/// Upsert one variable. The returned flag is true when a row was created.
pub async fn upsert(
    db: &DatabaseConnection,
    repo_id: i64,
    name: &str,
    environment: &str,
    value: &str,
) -> Result<(Model, bool)> {
    let now = chrono::Utc::now();
    if let Some(model) = find(db, repo_id, name, environment).await? {
        let mut active: ActiveModel = model.into();
        active.value = Set(value.to_owned());
        active.updated_at = Set(now);
        let model = active.update(db).await.context("db: update CI variable")?;
        return Ok((model, false));
    }
    let model = ActiveModel {
        id: NotSet,
        repo_id: Set(repo_id),
        name: Set(name.to_owned()),
        value: Set(value.to_owned()),
        environment: Set(environment.to_owned()),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db)
    .await
    .context("db: create CI variable")?;
    Ok((model, true))
}

pub async fn delete(
    db: &DatabaseConnection,
    repo_id: i64,
    name: &str,
    environment: &str,
) -> Result<bool> {
    let result = Entity::delete_many()
        .filter(ci_variable::Column::RepoId.eq(repo_id))
        .filter(ci_variable::Column::Name.eq(name))
        .filter(ci_variable::Column::Environment.eq(environment))
        .exec(db)
        .await
        .context("db: delete CI variable")?;
    Ok(result.rows_affected > 0)
}

/// Variables that apply to a job: repository-wide values overridden by values
/// scoped to `environment_name` (when the job names one).
pub async fn effective_for_job(
    db: &DatabaseConnection,
    repo_id: i64,
    environment_name: Option<&str>,
) -> Result<Vec<(String, String)>> {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    // list_by_repo orders "" before named environments, so a later insert
    // for the job's environment overrides the repository-wide value.
    for variable in list_by_repo(db, repo_id).await? {
        if variable.environment.is_empty()
            || environment_name.is_some_and(|name| variable.environment == name)
        {
            values.insert(variable.name, variable.value);
        }
    }
    Ok(values.into_iter().collect())
}
