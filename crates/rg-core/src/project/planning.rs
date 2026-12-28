//! Planning definitions and values, serialized with other project writes.

mod number;

pub use number::PlanningNumber;

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{NaiveDate, Utc};
use rg_db::entities::{
    project, project_draft as draft, project_field as field, project_item,
    project_item_planning as item, project_iteration as iteration,
};
use rg_db::ops::project_ops;
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    access::{self, Actor, Role},
    service, ProjectError, ProjectResult, VisibleItem,
};

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    SingleSelect,
    Date,
    Number,
}

impl FieldKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::SingleSelect => "single_select",
            Self::Date => "date",
            Self::Number => "number",
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateField {
    pub key: String,
    pub name: String,
    pub kind: FieldKind,
    pub options: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct EditField {
    pub name: Option<String>,
    pub options: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct EditIteration {
    pub name: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ItemPlanning {
    pub field_values: BTreeMap<String, String>,
    pub iteration_id: Option<i64>,
}

fn invalid(message: &str) -> ProjectError {
    ProjectError::InvalidInput(message.into())
}

fn missing(message: &str) -> ProjectError {
    ProjectError::NotFound(message.into())
}

fn date(raw: &str) -> ProjectResult<NaiveDate> {
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .ok()
        .filter(|date| {
            date.format("%Y-%m-%d").to_string() == raw
                && raw.len() == 10
                && !raw.starts_with("0000")
        })
        .ok_or_else(|| invalid("use a calendar date in YYYY-MM-DD format"))
}

pub(super) fn field_key(key: &str) -> ProjectResult<()> {
    const BUILT_INS: &[&str] = &[
        "id",
        "project_id",
        "source_repo_id",
        "repo_owner",
        "repo_name",
        "object_type",
        "object_id",
        "number",
        "title",
        "object_state",
        "status",
        "note",
        "archived",
        "version",
        "created_by",
        "created_at",
        "updated_at",
        "field_values",
        "iteration_id",
    ];
    if key.len() > 64
        || !key.starts_with(|c: char| c.is_ascii_lowercase())
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || BUILT_INS.contains(&key)
    {
        return Err(invalid("field key must use lower-case ASCII letters, digits or underscores, start with a letter and avoid built-in keys"));
    }
    Ok(())
}

fn options(kind: &str, choices: Vec<String>) -> ProjectResult<serde_json::Value> {
    let valid = if kind == "single_select" {
        let unique: HashSet<_> = choices.iter().collect();
        !choices.is_empty()
            && choices.len() <= 50
            && choices.len() == unique.len()
            && choices
                .iter()
                .all(|value| !value.trim().is_empty() && value.chars().count() <= 100)
    } else {
        choices.is_empty()
    };
    if !valid {
        return Err(invalid("single-select fields require 1 to 50 unique, nonblank options of at most 100 characters; other field types accept no options"));
    }
    Ok(json!(choices))
}

async fn lock_definitions(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    version: i64,
) -> ProjectResult<(DatabaseTransaction, project::Model)> {
    if actor.allow_repos.is_some() {
        return Err(ProjectError::Forbidden(
            "project definitions require an unrestricted credential".into(),
        ));
    }
    access::get(db, actor, project_id, Role::Manager).await?;
    let tx = access::begin(db).await?;
    let row = access::lock(&tx, actor, project_id, Role::Manager).await?;
    access::check_version(version, row.version)?;
    Ok((tx, row))
}

pub(super) async fn fields_in<C: ConnectionTrait>(
    db: &C,
    project_id: i64,
) -> ProjectResult<Vec<field::Model>> {
    Ok(field::Entity::find()
        .filter(field::Column::ProjectId.eq(project_id))
        .order_by_asc(field::Column::Key)
        .all(db)
        .await?)
}

pub async fn list_fields(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<Vec<field::Model>> {
    access::get(db, actor, project_id, Role::Viewer).await?;
    fields_in(db, project_id).await
}

pub async fn create_field(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    version: i64,
    changes: CreateField,
) -> ProjectResult<field::Model> {
    field_key(&changes.key)?;
    let kind = changes.kind.as_str();
    let options = options(kind, changes.options)?;
    let name = service::validate_name(&changes.name)?;
    let (tx, project) = lock_definitions(db, actor, project_id, version).await?;
    if field::Entity::find_by_id((project_id, changes.key.clone()))
        .one(&tx)
        .await?
        .is_some()
    {
        return Err(ProjectError::Conflict(
            "field key already exists in this project".into(),
        ));
    }
    let row = field::ActiveModel {
        project_id: Set(project_id),
        key: Set(changes.key),
        name: Set(name),
        kind: Set(kind.into()),
        options: Set(options),
    }
    .insert(&tx)
    .await?;
    access::touch_project(&tx, &project).await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn edit_field(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    version: i64,
    key: &str,
    changes: EditField,
) -> ProjectResult<field::Model> {
    if changes.name.is_none() && changes.options.is_none() {
        return Err(invalid("specify a field name or new options"));
    }
    let (tx, project) = lock_definitions(db, actor, project_id, version).await?;
    let row = field::Entity::find_by_id((project_id, key.to_owned()))
        .one(&tx)
        .await?
        .filter(|row| row.key == key)
        .ok_or_else(|| missing("project field not found"))?;
    let next_options = changes
        .options
        .map(|choices| options(&row.kind, choices))
        .transpose()?;
    let mut update: field::ActiveModel = row.into();
    if let Some(name) = changes.name {
        update.name = Set(service::validate_name(&name)?);
    }
    if let Some(options) = next_options {
        // Values already assigned to removed options remain readable as history.
        update.options = Set(options);
    }
    let row = update.update(&tx).await?;
    access::touch_project(&tx, &project).await?;
    tx.commit().await?;
    Ok(row)
}

async fn bump_item(tx: &DatabaseTransaction, id: i64) -> ProjectResult<()> {
    project_item::Entity::update_many()
        .filter(project_item::Column::Id.eq(id))
        .col_expr(
            project_item::Column::Version,
            Expr::col(project_item::Column::Version).add(1),
        )
        .col_expr(project_item::Column::UpdatedAt, Expr::value(Utc::now()))
        .exec(tx)
        .await?;
    Ok(())
}

pub async fn remove_field(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    key: &str,
    version: i64,
) -> ProjectResult<()> {
    let (tx, project) = lock_definitions(db, actor, project_id, version).await?;
    field_key(key)?;
    let removed = field::Entity::delete_by_id((project_id, key.to_owned()))
        .exec(&tx)
        .await?;
    if removed.rows_affected == 0 {
        return Err(missing("project field not found"));
    }
    let all = item::Entity::find()
        .filter(item::Column::ProjectId.eq(project_id))
        .all(&tx)
        .await?;
    for mut row in all {
        if row
            .field_values
            .as_object_mut()
            .is_some_and(|values| values.remove(key).is_some())
        {
            let id = row.item_id;
            let mut update: item::ActiveModel = row.clone().into();
            update.field_values = Set(row.field_values);
            update.update(&tx).await?;
            bump_item(&tx, id).await?;
        }
    }
    let drafts = draft::Entity::find()
        .filter(draft::Column::ProjectId.eq(project_id))
        .all(&tx)
        .await?;
    for mut row in drafts {
        if row
            .field_values
            .as_object_mut()
            .is_some_and(|values| values.remove(key).is_some())
        {
            let version = row.version + 1;
            let mut update: draft::ActiveModel = row.clone().into();
            update.field_values = Set(row.field_values);
            update.version = Set(version);
            update.updated_at = Set(Utc::now());
            update.update(&tx).await?;
        }
    }
    access::touch_project(&tx, &project).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn iterations_in<C: ConnectionTrait>(
    db: &C,
    project_id: i64,
) -> ProjectResult<Vec<iteration::Model>> {
    Ok(iteration::Entity::find()
        .filter(iteration::Column::ProjectId.eq(project_id))
        .order_by_asc(iteration::Column::StartDate)
        .order_by_asc(iteration::Column::Id)
        .all(db)
        .await?)
}

pub async fn list_iterations(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
) -> ProjectResult<Vec<iteration::Model>> {
    access::get(db, actor, project_id, Role::Viewer).await?;
    iterations_in(db, project_id).await
}

pub async fn save_iteration(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    version: i64,
    id: Option<i64>,
    changes: EditIteration,
) -> ProjectResult<iteration::Model> {
    if changes.name.is_none() && changes.start_date.is_none() && changes.end_date.is_none() {
        return Err(invalid("specify a name, start date or end date"));
    }
    let (tx, project) = lock_definitions(db, actor, project_id, version).await?;
    let prior = match id {
        Some(id) => Some(
            iteration::Entity::find_by_id(id)
                .one(&tx)
                .await?
                .filter(|row| row.project_id == project_id)
                .ok_or_else(|| missing("iteration not found in this project"))?,
        ),
        None => None,
    };
    let start = changes
        .start_date
        .as_deref()
        .map(date)
        .transpose()?
        .or_else(|| prior.as_ref().map(|row| row.start_date))
        .ok_or_else(|| invalid("start date is required"))?;
    let end = changes
        .end_date
        .as_deref()
        .map(date)
        .transpose()?
        .or_else(|| prior.as_ref().map(|row| row.end_date))
        .ok_or_else(|| invalid("end date is required"))?;
    if end < start {
        return Err(invalid(
            "iteration end date must be on or after the start date",
        ));
    }
    let name = changes
        .name
        .as_deref()
        .map(service::validate_name)
        .transpose()?
        .or_else(|| prior.as_ref().map(|row| row.name.clone()))
        .ok_or_else(|| invalid("iteration name is required"))?;
    let row = match prior {
        Some(prior) => {
            let mut model: iteration::ActiveModel = prior.into();
            model.name = Set(name);
            model.start_date = Set(start);
            model.end_date = Set(end);
            model.update(&tx).await?
        }
        None => {
            iteration::ActiveModel {
                project_id: Set(project_id),
                name: Set(name),
                start_date: Set(start),
                end_date: Set(end),
                ..Default::default()
            }
            .insert(&tx)
            .await?
        }
    };
    access::touch_project(&tx, &project).await?;
    tx.commit().await?;
    Ok(row)
}

pub async fn remove_iteration(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    id: i64,
    version: i64,
) -> ProjectResult<()> {
    let (tx, project) = lock_definitions(db, actor, project_id, version).await?;
    let linked = item::Entity::find()
        .filter(item::Column::IterationId.eq(id))
        .filter(item::Column::ProjectId.eq(project_id))
        .all(&tx)
        .await?;
    draft::Entity::update_many()
        .filter(draft::Column::ProjectId.eq(project_id))
        .filter(draft::Column::IterationId.eq(id))
        .col_expr(draft::Column::IterationId, Expr::value(Option::<i64>::None))
        .col_expr(
            draft::Column::Version,
            Expr::col(draft::Column::Version).add(1),
        )
        .col_expr(draft::Column::UpdatedAt, Expr::value(Utc::now()))
        .exec(&tx)
        .await?;
    let result = iteration::Entity::delete_by_id(id)
        .filter(iteration::Column::ProjectId.eq(project_id))
        .exec(&tx)
        .await?;
    if result.rows_affected == 0 {
        return Err(missing("iteration not found in this project"));
    }
    for row in linked {
        bump_item(&tx, row.item_id).await?;
    }
    access::touch_project(&tx, &project).await?;
    tx.commit().await?;
    Ok(())
}

fn decode(row: item::Model) -> ProjectResult<ItemPlanning> {
    Ok(ItemPlanning {
        field_values: serde_json::from_value(row.field_values).map_err(anyhow::Error::from)?,
        iteration_id: row.iteration_id,
    })
}

/// Load metadata only for item IDs already authorized by the calling service.
pub async fn for_visible_items(
    db: &DatabaseConnection,
    items: &[VisibleItem],
) -> ProjectResult<HashMap<i64, ItemPlanning>> {
    if items.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = item::Entity::find()
        .filter(item::Column::ItemId.is_in(items.iter().map(|entry| entry.item.id)))
        .all(db)
        .await?;
    rows.into_iter()
        .map(|row| Ok((row.item_id, decode(row)?)))
        .collect()
}

pub(super) async fn apply_values(
    tx: &DatabaseTransaction,
    project_id: i64,
    current: &mut ItemPlanning,
    fields: BTreeMap<String, Option<String>>,
    iteration: Option<Option<i64>>,
) -> ProjectResult<()> {
    if fields.is_empty() && iteration.is_none() {
        return Err(invalid("specify a field change or iteration assignment"));
    }
    for (key, value) in fields {
        field_key(&key)?;
        let definition = field::Entity::find_by_id((project_id, key.clone()))
            .one(tx)
            .await?
            .ok_or_else(|| missing("project field not found"))?;
        match value {
            Some(mut value) => {
                match definition.kind.as_str() {
                    "number" => {
                        value = value
                            .parse::<PlanningNumber>()
                            .map_err(invalid)?
                            .to_string();
                    }
                    "text" if value.chars().count() <= 2_000 => {}
                    "date" => {
                        date(&value)?;
                    }
                    "single_select"
                        if definition.options.as_array().is_some_and(|opts| {
                            opts.iter().any(|option| option.as_str() == Some(&value))
                        }) => {}
                    _ => return Err(invalid("value does not match the field definition")),
                }
                current.field_values.insert(key, value);
            }
            None => {
                current.field_values.remove(&key);
            }
        }
    }
    if let Some(id) = iteration {
        if let Some(id) = id {
            let iteration = iteration::Entity::find_by_id(id)
                .one(tx)
                .await?
                .filter(|row| row.project_id == project_id)
                .ok_or_else(|| missing("iteration not found in this project"))?;
            if iteration.end_date < Utc::now().date_naive() && current.iteration_id != Some(id) {
                return Err(ProjectError::Conflict("iteration has ended".into()));
            }
        }
        current.iteration_id = id;
    }
    Ok(())
}

pub(super) async fn save_item(
    tx: &DatabaseTransaction,
    project_id: i64,
    item_id: i64,
    planning: &ItemPlanning,
) -> ProjectResult<()> {
    let existing = item::Entity::find_by_id(item_id).one(tx).await?;
    if let Some(existing) = existing {
        let mut model: item::ActiveModel = existing.into();
        model.field_values = Set(json!(planning.field_values));
        model.iteration_id = Set(planning.iteration_id);
        model.update(tx).await?;
    } else {
        item::ActiveModel {
            item_id: Set(item_id),
            project_id: Set(project_id),
            field_values: Set(json!(planning.field_values)),
            iteration_id: Set(planning.iteration_id),
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}

pub async fn update_item(
    db: &DatabaseConnection,
    actor: Actor<'_>,
    project_id: i64,
    item_id: i64,
    version: i64,
    fields: BTreeMap<String, Option<String>>,
    iteration: Option<Option<i64>>,
) -> ProjectResult<(VisibleItem, ItemPlanning)> {
    let (tx, project) = service::begin_item_write(db, actor, project_id).await?;
    let mut entry = service::visible_item_for_write(&tx, actor, &project, item_id).await?;
    access::check_version(version, entry.item.version)?;
    let mut planning = item::Entity::find_by_id(item_id)
        .one(&tx)
        .await?
        .map(decode)
        .transpose()?
        .unwrap_or_default();
    apply_values(&tx, project_id, &mut planning, fields, iteration).await?;
    save_item(&tx, project_id, item_id, &planning).await?;
    entry.item =
        project_ops::update_item_if_version(&tx, item_id, version, None, None, None, Utc::now())
            .await?
            .ok_or_else(|| missing("project item not found"))?;
    tx.commit().await?;
    Ok((entry, planning))
}

pub struct CopyOptions<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub drafts: bool,
}

/// Copy definitions, and optionally unconverted drafts, in one transaction.
pub async fn copy_structure(
    db: &DatabaseConnection,
    dest: Actor<'_>,
    source_project_id: i64,
    source_organization_id: Option<i64>,
    options: CopyOptions<'_>,
) -> ProjectResult<project::Model> {
    if dest.allow_repos.is_some() {
        return Err(ProjectError::Forbidden(
            "copying project definitions requires an unrestricted credential".into(),
        ));
    }
    let source = Actor {
        organization_id: source_organization_id,
        ..dest
    };
    access::get(db, source, source_project_id, Role::Viewer).await?;
    let tx = access::begin(db).await?;
    let project =
        service::create_in_transaction(&tx, dest, options.name, options.description).await?;
    let source_row = access::lock(&tx, source, source_project_id, Role::Viewer).await?;
    if options.drafts && !access::has_explicit_role(&tx, source, &source_row).await? {
        return Err(ProjectError::Forbidden(
            "copying project drafts requires an explicit project role".into(),
        ));
    }
    let mut field_keys = HashMap::new();
    for row in fields_in(&tx, source_project_id).await? {
        let copied = field::ActiveModel {
            project_id: Set(project.id),
            key: Set(row.key.clone()),
            name: Set(row.name),
            kind: Set(row.kind),
            options: Set(row.options),
        }
        .insert(&tx)
        .await?;
        field_keys.insert(row.key, copied.key);
    }
    let mut iteration_ids = HashMap::new();
    for row in iterations_in(&tx, source_project_id).await? {
        let copied = iteration::ActiveModel {
            project_id: Set(project.id),
            name: Set(row.name),
            start_date: Set(row.start_date),
            end_date: Set(row.end_date),
            ..Default::default()
        }
        .insert(&tx)
        .await?;
        iteration_ids.insert(row.id, copied.id);
    }
    if options.drafts {
        copy_drafts(
            &tx,
            source_project_id,
            project.id,
            &field_keys,
            &iteration_ids,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(project)
}

async fn copy_drafts(
    tx: &DatabaseTransaction,
    source_id: i64,
    dest_id: i64,
    fields: &HashMap<String, String>,
    iterations: &HashMap<i64, i64>,
) -> ProjectResult<()> {
    let drafts = draft::Entity::find()
        .filter(draft::Column::ProjectId.eq(source_id))
        .filter(draft::Column::ConvertedIssueId.is_null())
        .filter(draft::Column::ConvertedItemId.is_null())
        .filter(draft::Column::ConvertedRepoId.is_null())
        .order_by_asc(draft::Column::Id)
        .all(tx)
        .await?;
    let now = Utc::now();
    for row in drafts {
        let values: BTreeMap<String, String> =
            serde_json::from_value(row.field_values).map_err(anyhow::Error::from)?;
        let mut mapped = BTreeMap::new();
        for (key, value) in values {
            let target = fields.get(&key).ok_or_else(|| {
                ProjectError::Conflict("draft references an unknown field".into())
            })?;
            mapped.insert(target, value);
        }
        let iteration_id = row
            .iteration_id
            .map(|id| {
                iterations.get(&id).copied().ok_or_else(|| {
                    ProjectError::Conflict("draft references an unknown iteration".into())
                })
            })
            .transpose()?;
        draft::ActiveModel {
            project_id: Set(dest_id),
            title: Set(row.title),
            body: Set(row.body),
            status: Set(row.status),
            archived: Set(row.archived),
            field_values: Set(json!(mapped)),
            iteration_id: Set(iteration_id),
            version: Set(1),
            converted_repo_id: Set(None),
            converted_issue_id: Set(None),
            converted_item_id: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}
