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
pub(crate) async fn lock_repository(tx: &DatabaseTransaction, repo: i64) -> CoreResult<()> {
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

/// Acquire the graph lock before any reads, database changes or attachment
/// copies. A deferred SQLite transaction can return BUSY even with a busy
/// timeout. Start a fresh transaction after contention so we see the winner.
pub(crate) async fn begin_graph_write(
    db: &DatabaseConnection,
    repo: i64,
) -> CoreResult<DatabaseTransaction> {
    let mut retries = 0;
    loop {
        let tx = db.begin().await?;
        match lock_repository(&tx, repo).await {
            Ok(()) => return Ok(tx),
            Err(error) if retries < 50 && super::collab::is_sqlite_busy_core(&error) => {
                tx.rollback().await?;
                retries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(error) => return Err(error),
        }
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

/// Relationship shortcuts accepted when creating an issue, expressed in issue
/// numbers local to one repository and using the same directions as the
/// relationship view (`blocks` = issues this one blocks, `blocked_by` = issues
/// blocking this one).
#[derive(Debug, Default, Clone)]
pub struct IssueRelationInput {
    pub parent: Option<i64>,
    pub children: Vec<i64>,
    pub blocks: Vec<i64>,
    pub blocked_by: Vec<i64>,
}

impl IssueRelationInput {
    pub fn is_empty(&self) -> bool {
        self.parent.is_none()
            && self.children.is_empty()
            && self.blocks.is_empty()
            && self.blocked_by.is_empty()
    }
}

/// Incremental relationship changes accepted by `PATCH /issues/{number}`.
#[derive(Debug, Default, Clone)]
pub struct RelationPatch {
    /// Absent: untouched. `Some(Some(number))`: set/replace parent. `Some(None)`: clear.
    pub parent: Option<Option<i64>>,
    pub add_children: Vec<i64>,
    pub remove_children: Vec<i64>,
    pub add_blocked_by: Vec<i64>,
    pub remove_blocked_by: Vec<i64>,
    pub add_blocks: Vec<i64>,
    pub remove_blocks: Vec<i64>,
}

impl RelationPatch {
    pub fn is_empty(&self) -> bool {
        self.parent.is_none()
            && self.add_children.is_empty()
            && self.remove_children.is_empty()
            && self.add_blocked_by.is_empty()
            && self.remove_blocked_by.is_empty()
            && self.add_blocks.is_empty()
            && self.remove_blocks.is_empty()
    }

    pub fn validate(&self) -> CoreResult<()> {
        fn check_list(kind: &str, values: &[i64]) -> CoreResult<()> {
            let mut seen = HashSet::new();
            for number in values {
                if !seen.insert(*number) {
                    return Err(CoreError::invalid_input(format!(
                        "duplicate {kind} issue #{number}"
                    )));
                }
            }
            Ok(())
        }
        fn check_overlap(kind: &str, add: &[i64], remove: &[i64]) -> CoreResult<()> {
            if let Some(common) = add.iter().find(|number| remove.contains(number)) {
                return Err(CoreError::invalid_input(format!(
                    "{kind} #{common} cannot be both added and removed"
                )));
            }
            Ok(())
        }
        check_list("child", &self.add_children)?;
        check_list("child", &self.remove_children)?;
        check_list("blocked-by", &self.add_blocked_by)?;
        check_list("blocked-by", &self.remove_blocked_by)?;
        check_list("blocks", &self.add_blocks)?;
        check_list("blocks", &self.remove_blocks)?;
        check_overlap("child", &self.add_children, &self.remove_children)?;
        check_overlap("blocked-by", &self.add_blocked_by, &self.remove_blocked_by)?;
        check_overlap("blocks", &self.add_blocks, &self.remove_blocks)?;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub(super) struct RelationPatchOutcome {
    /// Issues other than the patched one whose version must advance.
    pub affected: Vec<i64>,
    pub events: Vec<serde_json::Value>,
}

fn reject_self(number: i64, target: i64) -> CoreResult<()> {
    if number == target {
        return Err(CoreError::invalid_input("an issue cannot link to itself"));
    }
    Ok(())
}

fn duplicate_numbers(kind: &str, numbers: &[i64]) -> CoreResult<()> {
    let mut seen = HashSet::new();
    for number in numbers {
        if !seen.insert(*number) {
            return Err(CoreError::invalid_input(format!(
                "duplicate {kind} issue #{number}"
            )));
        }
    }
    Ok(())
}

async fn load_graph(
    tx: &DatabaseTransaction,
    repo: i64,
) -> CoreResult<(HashMap<i64, i64>, HashSet<(i64, i64)>)> {
    let parents: Vec<(i64, i64)> = parent::Entity::find()
        .filter(parent::Column::RepoId.eq(repo))
        .select_only()
        .columns([parent::Column::IssueId, parent::Column::ParentIssueId])
        .into_tuple()
        .all(tx)
        .await?;
    let dependencies: Vec<(i64, i64)> = dep::Entity::find()
        .filter(dep::Column::RepoId.eq(repo))
        .select_only()
        .columns([dep::Column::IssueId, dep::Column::DependsOnIssueId])
        .into_tuple()
        .all(tx)
        .await?;
    Ok((
        parents.into_iter().collect(),
        dependencies.into_iter().collect(),
    ))
}

fn cycle_error() -> CoreError {
    CoreError::coded(
        409,
        "ISSUE_RELATION_CYCLE",
        "this relationship would create a cycle",
    )
}

fn check_parent_cycles(parents: &HashMap<i64, i64>) -> CoreResult<()> {
    for &start in parents.keys() {
        let mut seen = HashSet::new();
        let mut node = start;
        while let Some(parent_id) = parents.get(&node) {
            if !seen.insert(node) {
                return Err(cycle_error());
            }
            node = *parent_id;
        }
    }
    Ok(())
}

fn check_dependency_cycles(dependencies: &HashSet<(i64, i64)>) -> CoreResult<()> {
    use std::collections::VecDeque;
    let mut nodes: HashSet<i64> = HashSet::new();
    let mut adjacency: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut indegree: HashMap<i64, usize> = HashMap::new();
    for (blocked, blocker) in dependencies {
        nodes.insert(*blocked);
        nodes.insert(*blocker);
        adjacency.entry(*blocked).or_default().push(*blocker);
        *indegree.entry(*blocker).or_default() += 1;
        indegree.entry(*blocked).or_default();
    }
    let mut queue: VecDeque<i64> = nodes
        .iter()
        .copied()
        .filter(|node| indegree.get(node).copied().unwrap_or(0) == 0)
        .collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        if let Some(next) = adjacency.get(&node) {
            for target in next {
                let entry = indegree.entry(*target).or_default();
                *entry -= 1;
                if *entry == 0 {
                    queue.push_back(*target);
                }
            }
        }
    }
    if visited != nodes.len() {
        return Err(cycle_error());
    }
    Ok(())
}

async fn replace_parent(
    tx: &DatabaseTransaction,
    repo: i64,
    child_id: i64,
    parent_id: Option<i64>,
    actor: i64,
) -> CoreResult<()> {
    parent::Entity::delete_many()
        .filter(parent::Column::IssueId.eq(child_id))
        .exec(tx)
        .await?;
    if let Some(parent_id) = parent_id {
        parent::ActiveModel {
            repo_id: Set(repo),
            issue_id: Set(child_id),
            parent_issue_id: Set(parent_id),
            created_by: Set(actor),
            created_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}

async fn insert_dependency(
    tx: &DatabaseTransaction,
    repo: i64,
    issue_id: i64,
    depends_on_issue_id: i64,
    actor: i64,
) -> CoreResult<()> {
    let exists = dep::Entity::find()
        .filter(dep::Column::IssueId.eq(issue_id))
        .filter(dep::Column::DependsOnIssueId.eq(depends_on_issue_id))
        .one(tx)
        .await?
        .is_some();
    if exists {
        return Ok(());
    }
    dep::ActiveModel {
        repo_id: Set(repo),
        issue_id: Set(issue_id),
        depends_on_issue_id: Set(depends_on_issue_id),
        created_by: Set(actor),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
    .insert(tx)
    .await?;
    Ok(())
}

async fn delete_dependency(
    tx: &DatabaseTransaction,
    issue_id: i64,
    depends_on_issue_id: i64,
) -> CoreResult<()> {
    dep::Entity::delete_many()
        .filter(dep::Column::IssueId.eq(issue_id))
        .filter(dep::Column::DependsOnIssueId.eq(depends_on_issue_id))
        .exec(tx)
        .await?;
    Ok(())
}

/// Apply the relationship shortcuts of a newly created issue inside the same
/// transaction as its insertion. Returns other issues whose `updated_at` must
/// advance because their children or blocking edges changed.
pub(super) async fn apply_new_issue_relations(
    tx: &DatabaseTransaction,
    repo: i64,
    item: &issue::Model,
    actor: i64,
    input: &IssueRelationInput,
) -> CoreResult<Vec<i64>> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    duplicate_numbers("child", &input.children)?;
    duplicate_numbers("blocks", &input.blocks)?;
    duplicate_numbers("blocked-by", &input.blocked_by)?;

    let mut targets = HashMap::new();
    let mut pending = Vec::new();
    for number in input
        .parent
        .into_iter()
        .chain(input.children.iter().copied())
        .chain(input.blocks.iter().copied())
        .chain(input.blocked_by.iter().copied())
    {
        reject_self(item.number, number)?;
        if !pending.contains(&number) {
            pending.push(number);
        }
    }
    for number in pending {
        let target = by_number(tx, repo, number).await?;
        targets.insert(number, target);
    }
    let (mut parents, mut dependencies) = load_graph(tx, repo).await?;
    let mut parent_changed: Option<(i64, i64, i64)> = None; // (child_id, parent_id, number)
    let mut children_changed: Vec<(i64, i64)> = Vec::new();
    let mut dependencies_to_add: Vec<(i64, i64)> = Vec::new();
    let mut affected: Vec<i64> = Vec::new();

    if let Some(number) = input.parent {
        let target = targets.get(&number).expect("resolved");
        parent_changed = Some((item.id, target.id, number));
        parents.insert(item.id, target.id);
    }
    for number in &input.children {
        let target = targets.get(number).expect("resolved");
        if parents.get(&target.id).copied() == Some(item.id) {
            continue;
        }
        parents.insert(target.id, item.id);
        children_changed.push((target.id, *number));
        if !affected.contains(&target.id) {
            affected.push(target.id);
        }
    }
    for number in &input.blocked_by {
        let target = targets.get(number).expect("resolved");
        if dependencies.insert((item.id, target.id)) {
            dependencies_to_add.push((item.id, target.id));
        }
    }
    for number in &input.blocks {
        let target = targets.get(number).expect("resolved");
        if dependencies.insert((target.id, item.id)) {
            dependencies_to_add.push((target.id, item.id));
            if !affected.contains(&target.id) {
                affected.push(target.id);
            }
        }
    }
    check_parent_cycles(&parents)?;
    check_dependency_cycles(&dependencies)?;

    if let Some((child_id, parent_id, _)) = parent_changed {
        replace_parent(tx, repo, child_id, Some(parent_id), actor).await?;
    }
    for (child_id, _) in &children_changed {
        replace_parent(tx, repo, *child_id, Some(item.id), actor).await?;
    }
    for (issue_id, depends_on) in dependencies_to_add {
        insert_dependency(tx, repo, issue_id, depends_on, actor).await?;
    }
    Ok(affected)
}

/// Apply incremental relationship edits inside the caller's transaction. The
/// caller holds the repository lock, owns the version check and bumps the
/// returned issues in the same transaction.
pub(super) async fn apply_relation_patch(
    tx: &DatabaseTransaction,
    item: &issue::Model,
    actor: i64,
    patch: &RelationPatch,
) -> CoreResult<RelationPatchOutcome> {
    patch.validate()?;
    if patch.is_empty() {
        return Ok(RelationPatchOutcome::default());
    }
    let repo = item.repo_id;
    let mut targets: HashMap<i64, issue::Model> = HashMap::new();
    let mut pending = Vec::new();
    for number in patch
        .parent
        .flatten()
        .into_iter()
        .chain(patch.add_children.iter().copied())
        .chain(patch.remove_children.iter().copied())
        .chain(patch.add_blocked_by.iter().copied())
        .chain(patch.remove_blocked_by.iter().copied())
        .chain(patch.add_blocks.iter().copied())
        .chain(patch.remove_blocks.iter().copied())
    {
        reject_self(item.number, number)?;
        if !pending.contains(&number) {
            pending.push(number);
        }
    }
    for number in pending {
        let target = by_number(tx, repo, number).await?;
        targets.insert(number, target);
    }
    let (mut parents, mut dependencies) = load_graph(tx, repo).await?;
    let mut outcome = RelationPatchOutcome::default();
    let mut parent_changed = false;
    let mut changed_children: Vec<i64> = Vec::new();
    let mut dependency_insert: Vec<(i64, i64)> = Vec::new();
    let mut dependency_remove: Vec<(i64, i64)> = Vec::new();

    match patch.parent {
        Some(Some(number)) => {
            let target = targets.get(&number).expect("resolved");
            let previous = parents.get(&item.id).copied();
            if previous != Some(target.id) {
                parents.insert(item.id, target.id);
                parent_changed = true;
                outcome.events.push(serde_json::json!({
                    "kind": "parent", "previous_id": previous, "parent": number
                }));
            }
        }
        Some(None) => {
            if let Some(previous) = parents.remove(&item.id) {
                parent_changed = true;
                outcome.events.push(serde_json::json!({
                    "kind": "parent", "previous_id": Some(previous), "parent": null
                }));
            }
        }
        None => {}
    }
    for number in &patch.add_children {
        let target = targets.get(number).expect("resolved");
        if parents.get(&target.id).copied() == Some(item.id) {
            continue;
        }
        parents.insert(target.id, item.id);
        if !changed_children.contains(&target.id) {
            changed_children.push(target.id);
        }
        if !outcome.affected.contains(&target.id) {
            outcome.affected.push(target.id);
        }
        outcome.events.push(serde_json::json!({
            "kind": "child", "child": number, "role": "parent", "added": true
        }));
    }
    for number in &patch.remove_children {
        let target = targets.get(number).expect("resolved");
        if parents.get(&target.id).copied() == Some(item.id) {
            parents.remove(&target.id);
            if !changed_children.contains(&target.id) {
                changed_children.push(target.id);
            }
            if !outcome.affected.contains(&target.id) {
                outcome.affected.push(target.id);
            }
            outcome.events.push(serde_json::json!({
                "kind": "child", "child": number, "role": "parent", "added": false
            }));
        }
    }
    for number in &patch.add_blocked_by {
        let target = targets.get(number).expect("resolved");
        if dependencies.insert((item.id, target.id)) {
            dependency_insert.push((item.id, target.id));
            outcome.events.push(serde_json::json!({
                "kind": "dependency", "depends_on": number, "added": true
            }));
        }
    }
    for number in &patch.remove_blocked_by {
        let target = targets.get(number).expect("resolved");
        if dependencies.remove(&(item.id, target.id)) {
            dependency_remove.push((item.id, target.id));
            outcome.events.push(serde_json::json!({
                "kind": "dependency", "depends_on": number, "added": false
            }));
        }
    }
    for number in &patch.add_blocks {
        let target = targets.get(number).expect("resolved");
        if dependencies.insert((target.id, item.id)) {
            dependency_insert.push((target.id, item.id));
            if !outcome.affected.contains(&target.id) {
                outcome.affected.push(target.id);
            }
            outcome.events.push(serde_json::json!({
                "kind": "dependency", "issue": number, "depends_on": item.number, "added": true
            }));
        }
    }
    for number in &patch.remove_blocks {
        let target = targets.get(number).expect("resolved");
        if dependencies.remove(&(target.id, item.id)) {
            dependency_remove.push((target.id, item.id));
            if !outcome.affected.contains(&target.id) {
                outcome.affected.push(target.id);
            }
            outcome.events.push(serde_json::json!({
                "kind": "dependency", "issue": number, "depends_on": item.number, "added": false
            }));
        }
    }
    check_parent_cycles(&parents)?;
    check_dependency_cycles(&dependencies)?;

    if parent_changed {
        replace_parent(tx, repo, item.id, parents.get(&item.id).copied(), actor).await?;
    }
    for child in changed_children {
        replace_parent(tx, repo, child, parents.get(&child).copied(), actor).await?;
    }
    for (issue_id, depends_on) in dependency_insert {
        insert_dependency(tx, repo, issue_id, depends_on, actor).await?;
    }
    for (issue_id, depends_on) in dependency_remove {
        delete_dependency(tx, issue_id, depends_on).await?;
    }
    Ok(outcome)
}

/// Record the audit row and queued webhook event for relationship edits made
/// through PATCH, mirroring the dedicated relation endpoints.
pub(super) async fn record_relation_patch_events(
    tx: &DatabaseTransaction,
    item: &issue::Model,
    updated_at: DateTime<Utc>,
    actor: i64,
    events: &[serde_json::Value],
) -> CoreResult<Option<serde_json::Value>> {
    if events.is_empty() {
        return Ok(None);
    }
    let actor_row = user::Entity::find_by_id(actor)
        .one(tx)
        .await?
        .ok_or_else(|| CoreError::not_found("actor not found"))?;
    let payload = serde_json::json!({
        "event": "issue.updated",
        "actor_id": actor,
        "issue": {
            "id": item.id, "repo_id": item.repo_id, "number": item.number,
            "title": item.title, "state": item.state, "updated_at": updated_at
        },
        "relation": if events.len() == 1 { events[0].clone() } else { serde_json::json!({ "changes": events }) }
    });
    audit_log::ActiveModel {
        user_id: Set(Some(actor)),
        username: Set(Some(actor_row.username)),
        on_behalf_of_user_id: Set(actor_row.owner_user_id),
        action: Set("issue.updated".into()),
        resource_type: Set(Some("issue".into())),
        resource_id: Set(Some(item.id)),
        details: Set(Some(payload.to_string())),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
    .insert(tx)
    .await?;
    crate::webhook::service::record_event_in_txn(tx, item.repo_id, "issue.updated", &payload)
        .await?;
    Ok(Some(payload))
}

pub async fn mutate(
    db: &DatabaseConnection,
    repo: i64,
    number: i64,
    actor: i64,
    change: Change,
    expected: Option<DateTime<Utc>>,
) -> CoreResult<Relations> {
    let tx = begin_graph_write(db, repo).await?;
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
