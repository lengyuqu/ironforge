//! Draft items and atomic, idempotent conversion to issues.

use std::collections::BTreeMap;

use chrono::Utc;
use rg_db::entities::{project_draft as draft, project_item};
use rg_db::ops::{project_ops, repo_ops};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, Set,
};
use serde::Serialize;
use serde_json::{json, Value};

use super::{
    access::{self, Actor, Role},
    planning::{self, ItemPlanning},
    service, ProjectError, ProjectResult, VisibleItem,
};

#[derive(Default)]
pub struct EditDraft {
    pub title: Option<String>,
    pub body: Option<Option<String>>,
    pub status: Option<String>,
    pub archived: Option<bool>,
    pub field_values: BTreeMap<String, Option<String>>,
    pub iteration_id: Option<Option<i64>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Conversion {
    pub draft_id: i64,
    pub item_id: i64,
    pub issue_id: i64,
    pub repo_owner: String,
    pub repo_name: String,
    pub number: i64,
    pub draft_version: i64,
}

fn receipt(draft: &draft::Model, item: VisibleItem) -> Conversion {
    Conversion {
        draft_id: draft.id,
        item_id: item.item.id,
        issue_id: item.item.object_id,
        repo_owner: item.repo.owner,
        repo_name: item.repo.name,
        number: item.object_number,
        draft_version: draft.version,
    }
}

fn not_found() -> ProjectError {
    ProjectError::NotFound("project draft not found".into())
}

fn unrestricted(actor: Actor<'_>) -> ProjectResult<()> {
    if actor.allow_repos.is_some() {
        return Err(ProjectError::Forbidden(
            "project drafts require an unrestricted credential".into(),
        ));
    }
    Ok(())
}

async fn find<C: ConnectionTrait>(
    db: &C,
    project_id: i64,
    draft_id: i64,
) -> ProjectResult<draft::Model> {
    draft::Entity::find_by_id(draft_id)
        .one(db)
        .await?
        .filter(|row| row.project_id == project_id)
        .ok_or_else(not_found)
}

async fn conversion_visible(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    row: &draft::Model,
) -> ProjectResult<bool> {
    if let Some(item_id) = row.converted_item_id {
        match service::get_item(db, actor, row.project_id, item_id).await {
            Ok(item) => Ok(Some(item.item.object_id) == row.converted_issue_id),
            Err(ProjectError::NotFound(_) | ProjectError::Forbidden(_)) => Ok(false),
            Err(error) => Err(error),
        }
    } else {
        Ok(row.converted_issue_id.is_none())
    }
}

pub async fn list(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    include_converted: bool,
) -> ProjectResult<Vec<draft::Model>> {
    let project = access::get(db, actor, project_id, Role::Viewer).await?;
    if actor.allow_repos.is_some() || !access::has_explicit_role(db, actor, &project).await? {
        return Ok(Vec::new());
    }
    let mut query = draft::Entity::find().filter(draft::Column::ProjectId.eq(project_id));
    if !include_converted {
        query = query.filter(draft::Column::ConvertedIssueId.is_null());
    }
    let rows = query.order_by_desc(draft::Column::Id).all(db).await?;
    let mut visible = Vec::new();
    for row in rows {
        if conversion_visible(db, actor, &row).await? {
            visible.push(row);
        }
    }
    Ok(visible)
}

pub async fn get(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    draft_id: i64,
) -> ProjectResult<draft::Model> {
    let project = access::get(db, actor, project_id, Role::Viewer).await?;
    if actor.allow_repos.is_some() || !access::has_explicit_role(db, actor, &project).await? {
        return Err(not_found());
    }
    let row = find(db, project_id, draft_id).await?;
    if conversion_visible(db, actor, &row).await? {
        Ok(row)
    } else {
        Err(not_found())
    }
}

pub async fn create(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    title: &str,
    body: Option<&str>,
) -> ProjectResult<draft::Model> {
    unrestricted(actor)?;
    let (tx, _) = service::begin_item_write(db, actor, project_id).await?;
    let now = Utc::now();
    let row = draft::ActiveModel {
        project_id: Set(project_id),
        title: Set(service::validate_name(title)?),
        body: Set(service::validate_note(body)?),
        status: Set("todo".into()),
        archived: Set(false),
        field_values: Set(json!({})),
        iteration_id: Set(None),
        version: Set(1),
        converted_repo_id: Set(None),
        converted_issue_id: Set(None),
        converted_item_id: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn update(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    draft_id: i64,
    expected_version: i64,
    changes: EditDraft,
) -> ProjectResult<draft::Model> {
    unrestricted(actor)?;
    get(db, actor, project_id, draft_id).await?;
    let (tx, _) = service::begin_item_write(db, actor, project_id).await?;
    let row = find(&tx, project_id, draft_id).await?;
    if row.converted_issue_id.is_some() {
        return Err(ProjectError::Conflict(
            "draft has already been converted".into(),
        ));
    }
    access::check_version(expected_version, row.version)?;
    let mut model: draft::ActiveModel = row.clone().into();
    let planning_changed = !changes.field_values.is_empty() || changes.iteration_id.is_some();
    if changes.title.is_none()
        && changes.body.is_none()
        && changes.status.is_none()
        && changes.archived.is_none()
        && !planning_changed
    {
        return Err(ProjectError::InvalidInput("specify a draft change".into()));
    }
    if let Some(title) = changes.title {
        model.title = Set(service::validate_name(&title)?);
    }
    if let Some(body) = changes.body {
        model.body = Set(service::validate_note(body.as_deref())?);
    }
    if let Some(status) = changes.status {
        model.status = Set(service::normalize_status(&status).ok_or_else(|| {
            ProjectError::InvalidInput("status must be todo, in_progress or done".into())
        })?);
    }
    if let Some(archived) = changes.archived {
        model.archived = Set(archived);
    }
    if planning_changed {
        let mut values = draft_planning(row.field_values, row.iteration_id)?;
        planning::apply_values(
            &tx,
            project_id,
            &mut values,
            changes.field_values,
            changes.iteration_id,
        )
        .await?;
        model.field_values = Set(json!(values.field_values));
        model.iteration_id = Set(values.iteration_id);
    }
    model.version = Set(row.version + 1);
    model.updated_at = Set(Utc::now());
    let updated = model.update(&tx).await?;
    tx.commit().await?;
    Ok(updated)
}

fn draft_planning(values: Value, iteration_id: Option<i64>) -> ProjectResult<ItemPlanning> {
    Ok(ItemPlanning {
        field_values: serde_json::from_value(values).map_err(anyhow::Error::from)?,
        iteration_id,
    })
}

/// Retrying a recorded conversion returns the same issue even with the draft's old version.
pub async fn convert(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    draft_id: i64,
    target: (&str, &str),
    expected_version: i64,
) -> ProjectResult<Conversion> {
    unrestricted(actor)?;
    access::get(db, actor, project_id, Role::Editor).await?;
    let initial = crate::repo::service::find_repo_by_owner_name(db, target.0, target.1)
        .await?
        .ok_or_else(|| ProjectError::NotFound("target repository not found".into()))?;
    if !crate::repo::service::project_repo_access(db, &initial, actor.id, true).await? {
        return Err(ProjectError::Forbidden(
            "target repository write access required".into(),
        ));
    }
    let tx = access::begin(db).await?;
    crate::issue::relations::lock_repository(&tx, initial.id).await?;
    let project = access::lock(&tx, actor, project_id, Role::Editor).await?;
    let repo = repo_ops::find_by_id(&tx, initial.id)
        .await?
        .ok_or_else(|| ProjectError::NotFound("target repository not found".into()))?;
    let reference = service::repo_ref(&tx, &repo)
        .await
        .filter(|reference| reference.owner == target.0 && reference.name == target.1)
        .ok_or_else(|| ProjectError::NotFound("target repository path changed".into()))?;
    if !crate::repo::service::project_repo_access(&tx, &repo, actor.id, true).await? {
        return Err(ProjectError::Forbidden(
            "target repository write access required".into(),
        ));
    }
    let row = find(&tx, project_id, draft_id).await?;
    if let Some(existing_issue_id) = row.converted_issue_id {
        if row.converted_repo_id != Some(repo.id) {
            return Err(ProjectError::Conflict(
                "draft was converted with a different target repository".into(),
            ));
        }
        let item_id = row.converted_item_id.ok_or_else(not_found)?;
        let item = service::visible_item_for_write(&tx, actor, &project, item_id).await?;
        if item.item.object_id != existing_issue_id {
            return Err(not_found());
        }
        let receipt = receipt(&row, item);
        tx.commit().await?;
        return Ok(receipt);
    }
    service::require_open(&project)?;
    access::check_version(expected_version, row.version)?;
    if row.archived {
        return Err(ProjectError::Conflict(
            "restore the draft before converting it".into(),
        ));
    }
    let values = draft_planning(row.field_values.clone(), row.iteration_id)?;
    let (issue, event) = crate::issue::service::insert_open_issue(
        &tx,
        repo.id,
        actor.id,
        row.title.clone(),
        row.body.clone(),
        None,
        None,
    )
    .await?;
    let now = Utc::now();
    let item = project_ops::create_item(
        &tx,
        project_item::ActiveModel {
            project_id: Set(project_id),
            source_repo_id: Set(repo.id),
            object_type: Set("issue".into()),
            object_id: Set(issue.id),
            status: Set(row.status.clone()),
            note: Set(None),
            archived: Set(false),
            version: Set(1),
            created_by: Set(actor.id),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await?;
    if !values.field_values.is_empty() || values.iteration_id.is_some() {
        planning::save_item(&tx, project_id, item.id, &values).await?;
    }
    let mut recorded: draft::ActiveModel = row.clone().into();
    recorded.version = Set(row.version + 1);
    recorded.updated_at = Set(now);
    recorded.converted_repo_id = Set(Some(repo.id));
    recorded.converted_issue_id = Set(Some(issue.id));
    recorded.converted_item_id = Set(Some(item.id));
    let recorded = recorded.update(&tx).await?;
    tx.commit().await?;
    if let Err(error) =
        crate::webhook::service::deliver_event(db, repo.id, "issue.opened", &event).await
    {
        tracing::warn!("Failed to deliver converted draft's issue.opened webhook: {error}");
    }
    Ok(receipt(
        &recorded,
        VisibleItem {
            item,
            repo: reference,
            object_number: issue.number,
            object_title: issue.title,
            object_state: issue.state,
        },
    ))
}
