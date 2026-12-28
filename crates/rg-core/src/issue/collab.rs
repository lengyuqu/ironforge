//! Collaborative issue mutations: atomic creation with assignees and
//! version-guarded PATCH with incremental label/assignee changes.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::{
    ColumnTrait, DatabaseBackend, DatabaseConnection, EntityTrait, QueryFilter, Set,
    TransactionTrait,
};

use crate::error::{CoreError, CoreResult};
use crate::issue::relations::{self, IssueRelationInput, RelationPatch};
use rg_db::entities::issue::{self, Model as Issue};
use rg_db::ops::{
    issue_assignee_ops, issue_label_ops, issue_ops, label_ops, milestone_ops, user_ops,
};

/// PATCH request fields beyond the legacy single-field semantics.
#[derive(Debug, Default, Clone)]
pub struct IssuePatch {
    pub title: Option<String>,
    pub body: Option<String>,
    pub state: Option<String>,
    pub issue_type: Option<Option<String>>,
    /// Replace the full label set. Unknown names stay on the legacy JSON field
    /// for backwards compatibility and are omitted from the junction table.
    pub labels: Option<Vec<String>>,
    pub add_labels: Option<Vec<String>>,
    pub remove_labels: Option<Vec<String>>,
    /// Replace the full assignee set (usernames).
    pub assignees: Option<Vec<String>>,
    pub add_assignees: Option<Vec<String>>,
    pub remove_assignees: Option<Vec<String>>,
    /// Legacy single-assignee column: absent, clear (`Some(None)`), or set.
    pub assignee_id: Option<Option<i64>>,
    /// Milestone tri-state: absent, clear (`Some(None)`), or set.
    pub milestone_id: Option<Option<i64>>,
    /// Optimistic concurrency token from a previous issue response.
    pub expected_updated_at: Option<String>,
    /// Relationship changes applied atomically with the field changes.
    pub relations: RelationPatch,
}

fn validate_names(kind: &str, values: Option<&Vec<String>>) -> CoreResult<Option<Vec<String>>> {
    let Some(values) = values else {
        return Ok(None);
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(values.len());
    for raw in values {
        let name = raw.trim();
        if name.is_empty() {
            return Err(CoreError::invalid_input(format!(
                "{kind} name cannot be empty"
            )));
        }
        if !seen.insert(name.to_string()) {
            return Err(CoreError::invalid_input(format!(
                "duplicate {kind} name '{name}'"
            )));
        }
        out.push(name.to_string());
    }
    Ok(Some(out))
}

fn parse_current_labels(issue: &Issue) -> Vec<String> {
    issue
        .labels
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default()
}

async fn resolve_usernames(
    db: &DatabaseConnection,
    usernames: &[String],
) -> CoreResult<Vec<(i64, String)>> {
    let mut out = Vec::with_capacity(usernames.len());
    for name in usernames {
        let user = user_ops::find_by_username(db, name)
            .await?
            .ok_or_else(|| CoreError::invalid_input(format!("unknown assignee: {name}")))?;
        out.push((user.id, user.username));
    }
    Ok(out)
}

/// Reject contradictory request combinations before any database write.
pub fn validate_patch_conflicts(patch: &IssuePatch) -> CoreResult<()> {
    if patch.labels.is_some() && (patch.add_labels.is_some() || patch.remove_labels.is_some()) {
        return Err(CoreError::invalid_input(
            "labels cannot be combined with add_labels or remove_labels",
        ));
    }
    let labels = validate_names("label", patch.labels.as_ref())?;
    let add_labels = validate_names("label", patch.add_labels.as_ref())?;
    let remove_labels = validate_names("label", patch.remove_labels.as_ref())?;
    if let (Some(add), Some(remove)) = (&add_labels, &remove_labels) {
        if let Some(common) = add.iter().find(|name| remove.contains(name)) {
            return Err(CoreError::invalid_input(format!(
                "label '{common}' cannot be both added and removed"
            )));
        }
    }
    let _ = labels;

    if patch.assignee_id.is_some()
        && (patch.assignees.is_some()
            || patch.add_assignees.is_some()
            || patch.remove_assignees.is_some())
    {
        return Err(CoreError::invalid_input(
            "assignee_id cannot be combined with assignees, add_assignees or remove_assignees",
        ));
    }
    if patch.assignees.is_some()
        && (patch.add_assignees.is_some() || patch.remove_assignees.is_some())
    {
        return Err(CoreError::invalid_input(
            "assignees cannot be combined with add_assignees or remove_assignees",
        ));
    }
    let assignees = validate_names("assignee", patch.assignees.as_ref())?;
    let add_assignees = validate_names("assignee", patch.add_assignees.as_ref())?;
    let remove_assignees = validate_names("assignee", patch.remove_assignees.as_ref())?;
    if let (Some(add), Some(remove)) = (&add_assignees, &remove_assignees) {
        if let Some(common) = add.iter().find(|name| remove.contains(name)) {
            return Err(CoreError::invalid_input(format!(
                "assignee '{common}' cannot be both added and removed"
            )));
        }
    }
    let _ = (assignees, add_assignees, remove_assignees);
    if let Some(Some(value)) = patch.issue_type.as_ref().map(Option::as_deref) {
        super::lifecycle::validate_issue_type(value, false)?;
    }
    patch.relations.validate()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn create_issue_with_assignees(
    db: &DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    title: String,
    body: Option<String>,
    labels: Option<Vec<String>>,
    milestone_id: Option<i64>,
    assignees: Option<Vec<String>>,
) -> CoreResult<Issue> {
    create_issue_with_relations(
        db,
        repo_id,
        author_id,
        title,
        body,
        labels,
        milestone_id,
        assignees,
        IssueRelationInput::default(),
    )
    .await
}

async fn touch_issue_versions(
    tx: &sea_orm::DatabaseTransaction,
    backend: DatabaseBackend,
    ids: &[i64],
    now: DateTime<Utc>,
) -> CoreResult<()> {
    for id in ids {
        let Some(row) = issue::Entity::find_by_id(*id).one(tx).await? else {
            continue;
        };
        if row.deleted_at.is_some() {
            continue;
        }
        let version = next_version(backend, row.updated_at, now);
        let updated = issue::Entity::update_many()
            .col_expr(
                issue::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(version),
            )
            .filter(issue::Column::Id.eq(*id))
            .filter(issue::Column::UpdatedAt.eq(row.updated_at))
            .exec(tx)
            .await?;
        if updated.rows_affected != 1 {
            return Err(CoreError::coded(
                409,
                "VERSION_CONFLICT",
                "issue changed; reload and retry",
            ));
        }
    }
    Ok(())
}

/// Create an issue together with its parent/child/blocking shortcuts in one
/// transaction. Any invalid target or cycle rolls the whole creation back, so
/// a rejected relationship never leaves a new issue behind.
#[allow(clippy::too_many_arguments)]
pub async fn create_issue_with_relations(
    db: &DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    title: String,
    body: Option<String>,
    labels: Option<Vec<String>>,
    milestone_id: Option<i64>,
    assignees: Option<Vec<String>>,
    relations: IssueRelationInput,
) -> CoreResult<Issue> {
    create_issue_with_receipt(
        db,
        repo_id,
        author_id,
        title,
        body,
        labels,
        milestone_id,
        assignees,
        relations,
        None,
        None,
    )
    .await
}

/// Commit a CLI creation receipt alongside the issue and its events.
#[allow(clippy::too_many_arguments)]
pub async fn create_issue_with_receipt(
    db: &DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    title: String,
    body: Option<String>,
    labels: Option<Vec<String>>,
    milestone_id: Option<i64>,
    assignees: Option<Vec<String>>,
    relations: IssueRelationInput,
    issue_type: Option<String>,
    receipt: Option<&crate::write_receipt::Key>,
) -> CoreResult<Issue> {
    if title.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "issue title cannot be empty".into(),
        ));
    }
    if let Some(mid) = milestone_id {
        match milestone_ops::find_by_id(db, mid).await? {
            Some(m) if m.repo_id == repo_id && m.id == mid => {}
            _ => {
                return Err(CoreError::invalid_input(format!(
                    "milestone {mid} not found in this repository"
                )))
            }
        }
    }

    if let Some(value) = issue_type.as_deref() {
        super::lifecycle::validate_issue_type(value, false)?;
    }

    // Validate assignee names before anything is inserted so a bad name never
    // leaves a half-created issue behind.
    let assignee_ids: Vec<i64> = if let Some(names) = assignees.as_ref() {
        let names = validate_names("assignee", Some(names))?
            .ok_or_else(|| CoreError::invalid_input("invalid assignees"))?;
        let resolved = resolve_usernames(db, &names).await?;
        resolved.into_iter().map(|(id, _)| id).collect()
    } else {
        Vec::new()
    };
    let primary_assignee = assignee_ids.first().copied();

    let labels_json = labels
        .as_ref()
        .map(|l| serde_json::to_string(l).unwrap_or_else(|_| "[]".into()));

    // Resolve known label ids for the junction; unknown names stay on the
    // legacy JSON field (existing create semantics).
    let label_ids: Vec<i64> = if let Some(names) = labels.as_ref() {
        let all = label_ops::list_by_repo(db, repo_id).await?;
        all.iter()
            .filter(|label| names.contains(&label.name))
            .map(|label| label.id)
            .collect()
    } else {
        Vec::new()
    };

    let backend = db.get_database_backend();
    let now = Utc::now();
    let mut attempts = 0u32;
    let (issue, payload) = loop {
        let txn = db.begin().await.map_err(CoreError::from)?;
        match relations::lock_repository(&txn, repo_id).await {
            Ok(()) => {}
            Err(error) if attempts < 50 && is_sqlite_busy_core(&error) => {
                let _ = txn.rollback().await;
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                continue;
            }
            Err(error) => {
                let _ = txn.rollback().await;
                return Err(error);
            }
        }
        crate::repo::features::require(&txn, repo_id, crate::repo::features::Feature::Issues)
            .await?;
        if receipt.is_some() || issue_type.is_some() {
            let writer = crate::repo::service::discussion_access(&txn, repo_id, author_id).await?;
            if !writer
                && (labels.is_some()
                    || milestone_id.is_some()
                    || !assignee_ids.is_empty()
                    || !relations.is_empty()
                    || issue_type.is_some())
            {
                return Err(CoreError::forbidden(
                    "repository write access is required for issue metadata",
                ));
            }
        }
        if let Some(receipt) = receipt {
            if let Some(previous) = receipt.existing(&txn).await? {
                let issue = issue_ops::find_by_id(&txn, previous.object_id)
                    .await?
                    .filter(|issue| {
                        issue.repo_id == repo_id
                            && issue.number == previous.object_number
                            && issue.deleted_at.is_none()
                    })
                    .ok_or_else(|| {
                        CoreError::conflict(
                            "the issue recorded for this recovery ID moved or was deleted",
                        )
                    })?;
                txn.commit().await?;
                return Ok(issue);
            }
        }
        let created = async {
            let number = issue_ops::next_number(&txn, repo_id).await?;
            let model = issue::ActiveModel {
                id: sea_orm::NotSet,
                repo_id: Set(repo_id),
                number: Set(number),
                title: Set(title.clone()),
                body: Set(body.clone()),
                state: Set("open".to_string()),
                author_id: Set(author_id),
                assignee_id: Set(primary_assignee),
                milestone_id: Set(milestone_id),
                labels: Set(labels_json.clone()),
                created_at: Set(now),
                updated_at: Set(now),
                closed_at: Set(None),
                deleted_at: Set(None),
                is_pinned: Set(false),
                is_locked: Set(false),
                lock_reason: Set(None),
                original_repo_id: Set(None),
                original_number: Set(None),
                issue_type: Set(issue_type.clone()),
            };
            let issue = issue_ops::insert_claimed(&txn, model).await?;
            if let Some(receipt) = receipt {
                receipt.record(&txn, issue.id, issue.number).await?;
            }
            if labels.is_some() && !label_ids.is_empty() {
                issue_label_ops::set_labels_in(&txn, issue.id, &label_ids).await?;
            }
            if !assignee_ids.is_empty() {
                issue_assignee_ops::set_assignees(&txn, issue.id, &assignee_ids).await?;
            }
            let affected =
                relations::apply_new_issue_relations(&txn, repo_id, &issue, author_id, &relations)
                    .await?;
            touch_issue_versions(&txn, backend, &affected, now).await?;
            let payload = serde_json::json!({
                "event": "issue.opened",
                "issue": {
                    "id": issue.id,
                    "repo_id": issue.repo_id,
                    "number": issue.number,
                    "title": issue.title,
                    "state": issue.state,
                    "author_id": issue.author_id,
                },
            });
            crate::webhook::service::record_event_in_txn(&txn, repo_id, "issue.opened", &payload)
                .await?;
            Ok::<_, CoreError>((issue, payload))
        }
        .await;
        let (issue, payload) = match created {
            Ok(value) => value,
            Err(error) if attempts < 50 && is_sqlite_busy_core(&error) => {
                let _ = txn.rollback().await;
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                continue;
            }
            Err(error) => {
                let _ = txn.rollback().await;
                return Err(error);
            }
        };
        match txn.commit().await {
            Ok(()) => break (issue, payload),
            Err(error) => {
                let core = CoreError::from(error);
                if attempts < 50 && is_sqlite_busy_core(&core) {
                    attempts += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    continue;
                }
                return Err(core);
            }
        }
    };

    if let Err(e) =
        crate::webhook::service::deliver_event(db, repo_id, "issue.opened", &payload).await
    {
        tracing::warn!("Failed to deliver issue.opened webhook: {e}");
    }

    notify_assignees(db, &issue, author_id, &assignee_ids).await;
    Ok(issue)
}

/// Apply a PATCH atomically with optimistic concurrency.
pub async fn patch_issue(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    patch: &IssuePatch,
    actor_id: i64,
) -> CoreResult<Issue> {
    validate_patch_conflicts(patch)?;

    let existing = super::service::get_issue(db, owner, repo_name, number).await?;
    let repo_id = existing.repo_id;

    if let Some(title) = patch.title.as_ref() {
        if title.trim().is_empty() {
            return Err(CoreError::InvalidInput(
                "issue title cannot be empty".into(),
            ));
        }
    }
    if let Some(state) = patch.state.as_ref() {
        if state != "open" && state != "closed" {
            return Err(CoreError::invalid_input(format!(
                "invalid issue state: {state}, must be open or closed"
            )));
        }
    }
    if let Some(token) = patch.expected_updated_at.as_deref() {
        let expected = DateTime::parse_from_rfc3339(token)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|_| {
                CoreError::invalid_input(format!(
                    "invalid expected_updated_at '{token}': use the updated_at value returned by the server"
                ))
            })?;
        if expected != existing.updated_at {
            return Err(CoreError::coded(
                409,
                "VERSION_CONFLICT",
                format!(
                    "issue was modified concurrently (current updated_at is {}); reload and retry",
                    existing.updated_at.to_rfc3339()
                ),
            ));
        }
    }

    // Validate milestone before touching anything.
    if let Some(Some(mid)) = patch.milestone_id {
        match milestone_ops::find_by_id(db, mid).await? {
            Some(m) if m.repo_id == repo_id && m.id == mid => {}
            _ => {
                return Err(CoreError::invalid_input(format!(
                    "milestone {mid} not found in this repository"
                )))
            }
        }
    }

    // Resolve label changes.
    let repo_labels = label_ops::list_by_repo(db, repo_id)
        .await
        .unwrap_or_default();
    let label_id_by_name: HashMap<String, i64> = repo_labels
        .iter()
        .map(|label| (label.name.clone(), label.id))
        .collect();
    let current_labels = parse_current_labels(&existing);
    let mut new_labels = current_labels.clone();
    let mut labels_touched = false;
    if let Some(replace) = patch.labels.as_ref() {
        let names = validate_names("label", Some(replace))?.unwrap_or_default();
        new_labels = names;
        labels_touched = true;
    }
    if let Some(add) = patch.add_labels.as_ref() {
        let names = validate_names("label", Some(add))?.unwrap_or_default();
        for name in names {
            if !label_id_by_name.contains_key(&name) {
                return Err(CoreError::invalid_input(format!("unknown label: {name}")));
            }
            if !new_labels.contains(&name) {
                new_labels.push(name);
            }
        }
        labels_touched = true;
    }
    if let Some(remove) = patch.remove_labels.as_ref() {
        let names = validate_names("label", Some(remove))?.unwrap_or_default();
        for name in names {
            if !label_id_by_name.contains_key(&name) {
                return Err(CoreError::invalid_input(format!("unknown label: {name}")));
            }
            new_labels.retain(|existing| existing != &name);
        }
        labels_touched = true;
    }
    let labels_changed = labels_touched && new_labels != current_labels;
    let new_label_ids: Vec<i64> = new_labels
        .iter()
        .filter_map(|name| label_id_by_name.get(name).copied())
        .collect();
    // Also resolve label ids again after validation for legacy replace of
    // arbitrary names (only existing repository labels enter the junction).
    let _ = &new_label_ids;

    // Resolve assignee changes.
    let mut current_assignee_ids =
        issue_assignee_ops::list_user_ids_by_issue(db, existing.id).await?;
    if current_assignee_ids.is_empty() {
        if let Some(primary) = existing.assignee_id {
            current_assignee_ids.push(primary);
        }
    }
    let mut new_assignee_ids = current_assignee_ids.clone();
    let mut assignees_touched = false;
    if let Some(replace) = patch.assignees.as_ref() {
        let names = validate_names("assignee", Some(replace))?.unwrap_or_default();
        let resolved = resolve_usernames(db, &names).await?;
        new_assignee_ids = resolved.into_iter().map(|(id, _)| id).collect();
        assignees_touched = true;
    }
    if let Some(add) = patch.add_assignees.as_ref() {
        let names = validate_names("assignee", Some(add))?.unwrap_or_default();
        let resolved = resolve_usernames(db, &names).await?;
        for (id, _) in resolved {
            if !new_assignee_ids.contains(&id) {
                new_assignee_ids.push(id);
            }
        }
        assignees_touched = true;
    }
    if let Some(remove) = patch.remove_assignees.as_ref() {
        let names = validate_names("assignee", Some(remove))?.unwrap_or_default();
        let resolved = resolve_usernames(db, &names).await?;
        for (id, _) in resolved {
            new_assignee_ids.retain(|existing| *existing != id);
        }
        assignees_touched = true;
    }
    if let Some(legacy) = patch.assignee_id {
        match legacy {
            Some(id) => {
                if user_ops::find_by_id(db, id).await?.is_none() {
                    return Err(CoreError::invalid_input(format!("unknown assignee: {id}")));
                }
                new_assignee_ids = vec![id];
            }
            None => new_assignee_ids = Vec::new(),
        }
        assignees_touched = true;
    }
    let assignees_changed = assignees_touched && new_assignee_ids != current_assignee_ids;

    let now = Utc::now();
    let mut desired = existing.clone();
    if let Some(title) = patch.title.clone() {
        desired.title = title;
    }
    if let Some(body) = patch.body.clone() {
        desired.body = Some(body);
    }
    let was_open = existing.state == "open";
    if let Some(state) = patch.state.clone() {
        desired.state = state;
        if desired.state == "closed" {
            desired.closed_at = Some(now);
        } else {
            desired.closed_at = None;
        }
    }
    if labels_changed {
        desired.labels =
            Some(serde_json::to_string(&new_labels).unwrap_or_else(|_| "[]".to_string()));
    }
    if assignees_touched {
        desired.assignee_id = new_assignee_ids.first().copied();
    }
    if let Some(milestone) = patch.milestone_id {
        desired.milestone_id = milestone;
    }
    if let Some(issue_type) = &patch.issue_type {
        desired.issue_type = issue_type.clone();
    }
    desired.updated_at = next_version(db.get_database_backend(), existing.updated_at, now);

    // Apply the row write and both junction writes in one transaction; the
    // CAS predicate on updated_at makes a concurrent edit fail with 409.
    // SQLite may report BUSY before the winner commits: roll back, retry the
    // CAS, and then observe the changed updated_at as a version conflict.
    let mut attempts = 0u32;
    let mut relation_payload: Option<serde_json::Value> = None;
    loop {
        let txn = db.begin().await.map_err(CoreError::from)?;
        let mut relation_outcome = relations::RelationPatchOutcome::default();
        if !patch.relations.is_empty() || patch.issue_type.is_some() {
            match relations::lock_repository(&txn, repo_id).await {
                Ok(()) => {}
                Err(error) if attempts < 50 && is_sqlite_busy_core(&error) => {
                    let _ = txn.rollback().await;
                    attempts += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    continue;
                }
                Err(error) => {
                    let _ = txn.rollback().await;
                    return Err(error);
                }
            }
        }
        if patch.issue_type.is_some()
            && !crate::repo::service::discussion_access(&txn, repo_id, actor_id).await?
        {
            return Err(CoreError::forbidden(
                "repository write access is required for issue type",
            ));
        }
        if !patch.relations.is_empty() {
            match relations::apply_relation_patch(&txn, &existing, actor_id, &patch.relations).await
            {
                Ok(outcome) => relation_outcome = outcome,
                Err(error) if attempts < 50 && is_sqlite_busy_core(&error) => {
                    let _ = txn.rollback().await;
                    attempts += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    continue;
                }
                Err(error) => {
                    let _ = txn.rollback().await;
                    return Err(error);
                }
            }
            match touch_issue_versions(
                &txn,
                db.get_database_backend(),
                &relation_outcome.affected,
                now,
            )
            .await
            {
                Ok(()) => {}
                Err(error) if attempts < 50 && is_sqlite_busy_core(&error) => {
                    let _ = txn.rollback().await;
                    attempts += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    continue;
                }
                Err(error) => {
                    let _ = txn.rollback().await;
                    return Err(error);
                }
            }
        }
        let swapped =
            match issue_ops::update_if_unchanged(&txn, &desired, existing.updated_at).await {
                Ok(swapped) => swapped,
                Err(error) if attempts < 50 && is_sqlite_busy_anyhow(&error) => {
                    let _ = txn.rollback().await;
                    attempts += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    continue;
                }
                Err(error) => return Err(CoreError::from(error)),
            };
        if !swapped {
            let _ = txn.rollback().await;
            return Err(CoreError::coded(
                409,
                "VERSION_CONFLICT",
                "issue was modified concurrently; reload and retry",
            ));
        }
        if !was_open && desired.state == "open" {
            rg_db::entities::issue_close_metadata::Entity::delete_by_id(desired.id)
                .exec(&txn)
                .await?;
        }
        if labels_changed {
            if let Err(error) =
                issue_label_ops::set_labels_in(&txn, desired.id, &new_label_ids).await
            {
                let _ = txn.rollback().await;
                return Err(CoreError::from(error));
            }
        }
        if assignees_changed {
            if let Err(error) =
                issue_assignee_ops::set_assignees(&txn, desired.id, &new_assignee_ids).await
            {
                let _ = txn.rollback().await;
                return Err(CoreError::from(error));
            }
        }
        if !relation_outcome.events.is_empty() {
            match relations::record_relation_patch_events(
                &txn,
                &desired,
                desired.updated_at,
                actor_id,
                &relation_outcome.events,
            )
            .await
            {
                Ok(payload) => relation_payload = payload,
                Err(error) => {
                    let _ = txn.rollback().await;
                    return Err(error);
                }
            }
        }
        if let Err(error) = txn.commit().await {
            if attempts < 50 && is_sqlite_busy_anyhow(&anyhow::Error::new(error.clone())) {
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                continue;
            }
            return Err(CoreError::from(error));
        }
        break;
    }
    if let Some(payload) = relation_payload {
        if let Err(error) =
            crate::webhook::service::deliver_event(db, repo_id, "issue.updated", &payload).await
        {
            tracing::warn!(%error, "could not deliver issue relationship event");
        }
    }

    // Notify only users newly added to the assignee set.
    let added: Vec<i64> = new_assignee_ids
        .iter()
        .copied()
        .filter(|id| !current_assignee_ids.contains(id))
        .collect();
    if !added.is_empty() {
        notify_assignees(db, &desired, actor_id, &added).await;
    }

    // Post-update side effects (non-fatal), mirroring update_issue.
    if was_open && desired.state == "closed" {
        let close_payload = serde_json::json!({
            "id": desired.id,
            "repo_id": repo_id,
            "number": desired.number,
            "title": desired.title,
            "state": "closed",
        });
        if let Err(e) =
            crate::webhook::service::trigger_issue_closed(db, repo_id, &close_payload).await
        {
            tracing::warn!("Failed to trigger issue.closed webhook: {e}");
        }
        if let Some(mid) = existing.milestone_id {
            if let Ok(remaining) = milestone_ops::count_open_by_milestone(db, mid).await {
                if remaining == 0 {
                    if let Err(e) = super::service::notify_milestone_closed(db, repo_id, mid).await
                    {
                        tracing::warn!("Failed to notify milestone {mid} closed: {e}");
                    }
                }
            }
        }
    }

    Ok(desired)
}

fn is_sqlite_busy_anyhow(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<sea_orm::DbErr>()
            .is_some_and(rg_db::is_sqlite_busy)
    })
}

pub(super) fn is_sqlite_busy_core(error: &CoreError) -> bool {
    match error {
        CoreError::Internal(error) => is_sqlite_busy_anyhow(error),
        _ => false,
    }
}

async fn notify_assignees(db: &DatabaseConnection, issue: &Issue, actor_id: i64, user_ids: &[i64]) {
    if user_ids.is_empty() {
        return;
    }
    let actor = user_ops::find_by_id(db, actor_id)
        .await
        .ok()
        .flatten()
        .map(|u| u.username)
        .unwrap_or_else(|| actor_id.to_string());
    for user_id in user_ids {
        if *user_id == actor_id {
            continue;
        }
        let outcome = crate::notification::dispatch::dispatch(
            db,
            None,
            crate::notification::dispatch::NotifyRequest {
                recipients: vec![*user_id],
                event_type: "issue_assigned".to_string(),
                repo_id: Some(issue.repo_id),
                title: format!(
                    "{actor} assigned you to issue #{}: {}",
                    issue.number, issue.title
                ),
                body: Some(issue.title.clone()),
                action_url: None,
            },
        )
        .await;
        if outcome.failed > 0 {
            tracing::warn!(
                "Failed to notify assignee {user_id}: {} failure(s)",
                outcome.failed
            );
        }
    }
}

pub(crate) fn next_version(
    backend: DatabaseBackend,
    previous: DateTime<Utc>,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    // The value returned to the client must survive the database round trip,
    // and must change even for two writes in the same database clock tick.
    // MySQL's existing issues table stores whole seconds, PostgreSQL stores
    // microseconds. Only advance the version, not the wall-clock closed_at.
    let (precision, tick) = match backend {
        DatabaseBackend::MySql => (0, chrono::Duration::seconds(1)),
        DatabaseBackend::Postgres => (6, chrono::Duration::microseconds(1)),
        _ => (9, chrono::Duration::nanoseconds(1)),
    };
    now.trunc_subsecs(precision).max(previous + tick)
}
