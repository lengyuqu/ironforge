//! Single-parent trees and dependency DAGs, both local to one repository.
//! The source is the child or blocked issue. All external identifiers are issue numbers.

use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use rg_db::entities::{
    audit_log, issue, issue_dependency as dep, issue_relation as parent, repository, user,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    DatabaseTransaction, EntityTrait, QueryFilter, QuerySelect, Set, TransactionTrait,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Serialize)]
pub struct IssueRef {
    number: i64,
    title: String,
    state: String,
    repo_id: i64,
}

#[derive(Debug, Serialize)]
pub struct Relations {
    pub parent: Option<IssueRef>,
    pub children: Vec<IssueRef>,
    pub blocks: Vec<IssueRef>,
    pub blocked_by: Vec<IssueRef>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug)]
pub enum Change {
    SetParent(i64),
    ClearParent,
    AddDependency(i64),
    RemoveDependency(i64),
}

// Lock one graph per repository, not just the two endpoints. Concurrent
// disjoint edges could otherwise complete a longer cycle. On SQLite take
// the writer lock before the first read, without changing any row.
pub(super) async fn lock_repository(tx: &DatabaseTransaction, repo: i64) -> CoreResult<()> {
    let mut query = repository::Entity::find_by_id(repo)
        .filter(repository::Column::DeletedAt.is_null())
        .select_only()
        .column(repository::Column::Archived);
    if tx.get_database_backend() == DatabaseBackend::Sqlite {
        tx.execute_unprepared("UPDATE issues SET id = id WHERE 0")
            .await?;
    } else {
        query = query.lock_exclusive();
    }
    match query.into_tuple::<bool>().one(tx).await? {
        Some(false) => Ok(()),
        Some(true) => Err(CoreError::forbidden("repository is archived")),
        None => Err(CoreError::not_found("repository not found")),
    }
}

async fn by_number<C: ConnectionTrait>(db: &C, repo: i64, number: i64) -> CoreResult<issue::Model> {
    rg_db::ops::issue_ops::find_by_repo_and_number(db, repo, number)
        .await?
        .filter(|row| row.deleted_at.is_none())
        .ok_or_else(|| CoreError::not_found("issue not found in this repository"))
}

fn family(id: i64) -> Condition {
    Condition::any()
        .add(parent::Column::IssueId.eq(id))
        .add(parent::Column::ParentIssueId.eq(id))
}

fn dependencies(id: i64) -> Condition {
    Condition::any()
        .add(dep::Column::IssueId.eq(id))
        .add(dep::Column::DependsOnIssueId.eq(id))
}

pub(super) async fn has_links(tx: &DatabaseTransaction, item: &issue::Model) -> CoreResult<bool> {
    Ok(parent::Entity::find()
        .filter(family(item.id))
        .one(tx)
        .await?
        .is_some()
        || dep::Entity::find()
            .filter(dependencies(item.id))
            .one(tx)
            .await?
            .is_some())
}

// Fetch only the immediate neighbors, never an entire repository on a read.
// Recheck repository identity and soft deletion when resolving each target.
async fn read<C: ConnectionTrait>(db: &C, item: &issue::Model) -> CoreResult<Relations> {
    let mut family_ids = HashSet::new();
    let mut parent_id = None;
    for edge in parent::Entity::find()
        .filter(parent::Column::RepoId.eq(item.repo_id))
        .filter(family(item.id))
        .all(db)
        .await?
    {
        if edge.issue_id == item.id {
            parent_id = Some(edge.parent_issue_id);
        } else {
            family_ids.insert(edge.issue_id);
        }
    }
    let mut blocks = HashSet::new();
    let mut blocked_by = HashSet::new();
    for edge in dep::Entity::find()
        .filter(dep::Column::RepoId.eq(item.repo_id))
        .filter(dependencies(item.id))
        .all(db)
        .await?
    {
        if edge.issue_id == item.id {
            blocked_by.insert(edge.depends_on_issue_id);
        } else {
            blocks.insert(edge.issue_id);
        }
    }
    let ids: HashSet<i64> = family_ids
        .iter()
        .chain(blocks.iter())
        .chain(blocked_by.iter())
        .copied()
        .chain(parent_id)
        .collect();
    let mut neighbors = Vec::new();
    for chunk in ids.into_iter().collect::<Vec<_>>().chunks(500) {
        neighbors.extend(
            issue::Entity::find()
                .filter(issue::Column::RepoId.eq(item.repo_id))
                .filter(issue::Column::DeletedAt.is_null())
                .filter(issue::Column::Id.is_in(chunk.iter().copied()))
                .select_only()
                .columns([
                    issue::Column::Id,
                    issue::Column::Number,
                    issue::Column::Title,
                    issue::Column::State,
                ])
                .into_tuple::<(i64, i64, String, String)>()
                .all(db)
                .await?,
        );
    }
    neighbors.sort_by_key(|row| row.1);
    let refs = |set: &HashSet<i64>| {
        neighbors
            .iter()
            .filter(|row| set.contains(&row.0))
            .map(|(_, number, title, state)| IssueRef {
                number: *number,
                title: title.clone(),
                state: state.clone(),
                repo_id: item.repo_id,
            })
            .collect::<Vec<_>>()
    };
    Ok(Relations {
        parent: refs(&parent_id.into_iter().collect()).pop(),
        children: refs(&family_ids),
        blocks: refs(&blocks),
        blocked_by: refs(&blocked_by),
        updated_at: item.updated_at,
    })
}

pub async fn list(db: &DatabaseConnection, repo: i64, number: i64) -> CoreResult<Relations> {
    let tx = db.begin().await?;
    let item = by_number(&tx, repo, number).await?;
    let relations = read(&tx, &item).await?;
    tx.commit().await?;
    Ok(relations)
}

// Traversal is iterative so a deep chain cannot overflow the stack.
async fn check_cycle(
    tx: &DatabaseTransaction,
    item: &issue::Model,
    target: i64,
    is_parent: bool,
) -> CoreResult<()> {
    let pairs = if is_parent {
        parent::Entity::find()
            .filter(parent::Column::RepoId.eq(item.repo_id))
            .select_only()
            .columns([parent::Column::IssueId, parent::Column::ParentIssueId])
            .into_tuple::<(i64, i64)>()
            .all(tx)
            .await?
    } else {
        dep::Entity::find()
            .filter(dep::Column::RepoId.eq(item.repo_id))
            .select_only()
            .columns([dep::Column::IssueId, dep::Column::DependsOnIssueId])
            .into_tuple::<(i64, i64)>()
            .all(tx)
            .await?
    };
    let mut edges: HashMap<i64, Vec<i64>> = HashMap::new();
    for (a, b) in pairs {
        edges.entry(a).or_default().push(b);
    }
    let mut seen = HashSet::new();
    let mut stack = vec![target];
    while let Some(node) = stack.pop() {
        if node == item.id {
            return Err(CoreError::coded(
                409,
                "ISSUE_RELATION_CYCLE",
                "this relationship would create a cycle",
            ));
        }
        if seen.insert(node) {
            if let Some(next) = edges.get(&node) {
                stack.extend(next);
            }
        }
    }
    Ok(())
}

async fn change_edge(
    tx: &DatabaseTransaction,
    item: &issue::Model,
    actor: i64,
    change: Change,
) -> CoreResult<Option<serde_json::Value>> {
    let repo = item.repo_id;
    let target = match change {
        Change::SetParent(n) | Change::AddDependency(n) | Change::RemoveDependency(n) => {
            if n == item.number {
                return Err(CoreError::invalid_input("an issue cannot link to itself"));
            }
            Some(by_number(tx, repo, n).await?)
        }
        Change::ClearParent => None,
    };
    match change {
        Change::SetParent(_) | Change::ClearParent => {
            let current = parent::Entity::find()
                .filter(parent::Column::IssueId.eq(item.id))
                .one(tx)
                .await?;
            if current.as_ref().map(|r| r.parent_issue_id) == target.as_ref().map(|i| i.id) {
                return Ok(None);
            }
            if let Some(new) = &target {
                check_cycle(tx, item, new.id, true).await?;
            }
            let previous = current.map(|r| r.parent_issue_id);
            parent::Entity::delete_many()
                .filter(parent::Column::IssueId.eq(item.id))
                .exec(tx)
                .await?;
            if let Some(new) = &target {
                parent::ActiveModel {
                    repo_id: Set(repo),
                    issue_id: Set(item.id),
                    parent_issue_id: Set(new.id),
                    created_by: Set(actor),
                    created_at: Set(Utc::now()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
            }
            Ok(Some(
                serde_json::json!({"kind":"parent","previous_id":previous,"parent":target.map(|i|i.number)}),
            ))
        }
        Change::AddDependency(n) | Change::RemoveDependency(n) => {
            let target = target.expect("dependency always specifies a target");
            let filter = Condition::all()
                .add(dep::Column::IssueId.eq(item.id))
                .add(dep::Column::DependsOnIssueId.eq(target.id));
            let add = matches!(change, Change::AddDependency(_));
            if add {
                if dep::Entity::find().filter(filter).one(tx).await?.is_some() {
                    return Ok(None);
                }
                check_cycle(tx, item, target.id, false).await?;
                dep::ActiveModel {
                    repo_id: Set(repo),
                    issue_id: Set(item.id),
                    depends_on_issue_id: Set(target.id),
                    created_by: Set(actor),
                    created_at: Set(Utc::now()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
            } else if dep::Entity::delete_many()
                .filter(filter)
                .exec(tx)
                .await?
                .rows_affected
                == 0
            {
                return Ok(None);
            }
            Ok(Some(
                serde_json::json!({"kind":"dependency","depends_on":n,"added":add}),
            ))
        }
    }
}

pub async fn mutate(
    db: &DatabaseConnection,
    repo: i64,
    number: i64,
    actor: i64,
    change: Change,
    expected: Option<DateTime<Utc>>,
) -> CoreResult<Relations> {
    let tx = db.begin().await?;
    lock_repository(&tx, repo).await?;
    let mut item = by_number(&tx, repo, number).await?;
    let conflict = || CoreError::coded(409, "VERSION_CONFLICT", "issue changed; reload and retry");
    if expected.is_some_and(|v| v != item.updated_at) {
        return Err(conflict());
    }
    let Some(detail) = change_edge(&tx, &item, actor, change).await? else {
        let result = read(&tx, &item).await?;
        tx.commit().await?;
        return Ok(result);
    };
    let now = Utc::now();
    let version = super::collab::next_version(db.get_database_backend(), item.updated_at, now);
    let updated = issue::Entity::update_many()
        .col_expr(
            issue::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(version),
        )
        .filter(issue::Column::Id.eq(item.id))
        .filter(issue::Column::RepoId.eq(repo))
        .filter(issue::Column::DeletedAt.is_null())
        .filter(issue::Column::UpdatedAt.eq(item.updated_at))
        .exec(&tx)
        .await?;
    if updated.rows_affected != 1 {
        return Err(conflict());
    }
    item.updated_at = version;
    let actor_row = user::Entity::find_by_id(actor)
        .one(&tx)
        .await?
        .ok_or_else(|| CoreError::not_found("actor not found"))?;
    let payload = serde_json::json!({
        "event": "issue.updated",
        "actor_id": actor,
        "issue": {
            "id": item.id, "repo_id": repo, "number": number,
            "title": item.title, "state": item.state, "updated_at": version
        },
        "relation": detail
    });
    audit_log::ActiveModel {
        user_id: Set(Some(actor)),
        username: Set(Some(actor_row.username)),
        on_behalf_of_user_id: Set(actor_row.owner_user_id),
        action: Set("issue.updated".into()),
        resource_type: Set(Some("issue".into())),
        resource_id: Set(Some(item.id)),
        details: Set(Some(payload.to_string())),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&tx)
    .await?;
    crate::webhook::service::record_event_in_txn(&tx, repo, "issue.updated", &payload).await?;
    let result = read(&tx, &item).await?;
    tx.commit().await?;
    if let Err(error) =
        crate::webhook::service::deliver_event(db, repo, "issue.updated", &payload).await
    {
        tracing::warn!(%error,"could not deliver issue relationship event");
    }
    Ok(result)
}
