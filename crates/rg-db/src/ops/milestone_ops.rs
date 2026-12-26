//! Database operations for milestones.

use anyhow::{Context, Result};
use sea_orm::*;

use crate::entities::milestone::{
    self, ActiveModel, Entity as MilestoneEntity, Model as Milestone,
};

/// Find a milestone by id.
pub async fn find_by_id(db: &DatabaseConnection, id: i64) -> Result<Option<Milestone>> {
    MilestoneEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find milestone by id")
}

/// List milestones for a repo.
pub async fn list_by_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    state: Option<&str>,
) -> Result<Vec<Milestone>> {
    let mut query = MilestoneEntity::find().filter(milestone::Column::RepoId.eq(repo_id));
    if let Some(s) = state {
        if !super::state_means_every_state(s) {
            query = query.filter(milestone::Column::State.eq(s));
        }
    }
    query
        .order_by_asc(milestone::Column::CreatedAt)
        .all(db)
        .await
        .context("db: list milestones by repo")
}

#[derive(Debug, FromQueryResult, serde::Serialize)]
pub struct WorkspaceMilestoneRow {
    #[sea_orm(nested)]
    #[serde(flatten)]
    pub milestone: Milestone,
    pub namespace: Option<String>,
    pub repository: String,
}

/// Page milestones in related, readable repositories before resolving counts.
pub async fn list_workspace_milestones(
    db: &DatabaseConnection,
    actor: i64,
    readers: &[i64],
    state: Option<&str>,
    search: Option<&str>,
    offset: u64,
    limit: u64,
) -> Result<(Vec<WorkspaceMilestoneRow>, u64)> {
    use crate::entities::{repo_watch, repository};
    use sea_orm::sea_query::{Expr, Func, LikeExpr, Query, SimpleExpr};

    use milestone::Column as MilestoneColumn;
    use repository::Column as RepoColumn;

    let watched = Query::select()
        .column(repo_watch::Column::RepoId)
        .from(repo_watch::Entity)
        .and_where(repo_watch::Column::UserId.eq(actor))
        .and_where(repo_watch::Column::WatchState.eq("watching"))
        .to_owned();
    let namespace = super::repo_ops::repository_namespace();
    let mut query = MilestoneEntity::find()
        .join(JoinType::InnerJoin, milestone::Relation::Repository.def())
        .join(JoinType::LeftJoin, repository::Relation::Owner.def())
        .join(JoinType::LeftJoin, repository::Relation::Organization.def())
        .filter(RepoColumn::DeletedAt.is_null())
        .filter(super::repo_ops::repository_read_visibility(readers))
        .filter(
            Condition::any()
                .add(super::repo_ops::private_repo_read_grant(actor))
                .add(RepoColumn::Id.in_subquery(watched)),
        );
    if let Some(state) = state {
        query = query.filter(MilestoneColumn::State.eq(state));
    }
    if let Some(search) = search {
        let contains = |value: SimpleExpr, term: &str| {
            Expr::expr(Func::lower(value))
                .like(LikeExpr::new(super::like_pattern(term)).escape('!'))
        };
        let repository_name: SimpleExpr = Expr::col((repository::Entity, RepoColumn::Name));
        let mut matching = Condition::any()
            .add(contains(
                Expr::col((MilestoneEntity, MilestoneColumn::Title)),
                search,
            ))
            .add(contains(repository_name.clone(), search))
            .add(contains(namespace.clone(), search));
        if let Some((owner, repo)) = search.split_once('/') {
            let (owner, repo) = (owner.trim(), repo.trim());
            if !owner.is_empty() && !repo.is_empty() {
                matching = matching.add(
                    Condition::all()
                        .add(contains(namespace.clone(), owner))
                        .add(contains(repository_name, repo)),
                );
            }
        }
        query = query.filter(matching);
    }
    let total = query
        .clone()
        .count(db)
        .await
        .context("db: count workspace milestones")?;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let no_deadline: SimpleExpr = Expr::case(MilestoneColumn::DueDate.is_null(), 1)
        .finally(0)
        .into();
    let entries = query
        .column_as(namespace, "namespace")
        .column_as(RepoColumn::Name, "repository")
        .order_by_asc(no_deadline)
        .order_by_asc(MilestoneColumn::DueDate)
        .order_by_desc(MilestoneColumn::Id)
        .offset(offset)
        .limit(limit)
        .into_model::<WorkspaceMilestoneRow>()
        .all(db)
        .await
        .context("db: list workspace milestones")?;
    Ok((entries, total))
}

/// Create a new milestone.
pub async fn create(db: &DatabaseConnection, model: ActiveModel) -> Result<Milestone> {
    model.insert(db).await.context("db: create milestone")
}

/// Update a milestone.
pub async fn update(db: &DatabaseConnection, model: ActiveModel) -> Result<Milestone> {
    model.update(db).await.context("db: update milestone")
}

/// Delete a milestone by id.
pub async fn delete_by_id(db: &DatabaseConnection, id: i64) -> Result<()> {
    MilestoneEntity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete milestone")?;
    Ok(())
}

/// Count open (non-closed) issues in a milestone.
pub async fn count_open_by_milestone(db: &DatabaseConnection, milestone_id: i64) -> Result<i64> {
    use crate::entities::issue;
    let count = issue::Entity::find()
        .filter(issue::Column::MilestoneId.eq(milestone_id))
        .filter(issue::Column::DeletedAt.is_null())
        .filter(issue::Column::State.ne("closed"))
        .count(db)
        .await
        .context("db: count open issues by milestone")?;
    Ok(count as i64)
}

/// Batch-count (open, closed) issues for a set of milestones (A2 enrich).
///
/// Returns a map keyed by milestone id. Milestones without any matching
/// issues are present with `(0, 0)`.
pub async fn counts_by_milestones(
    db: &DatabaseConnection,
    milestone_ids: &[i64],
) -> Result<std::collections::HashMap<i64, (i64, i64)>> {
    use crate::entities::issue;
    use std::collections::HashMap;

    let mut out: HashMap<i64, (i64, i64)> = milestone_ids
        .iter()
        .map(|id| (*id, (0_i64, 0_i64)))
        .collect();
    if milestone_ids.is_empty() {
        return Ok(out);
    }

    let ids = milestone_ids.iter().copied();

    // open issues = state != closed
    let open: Vec<(Option<i64>, i64)> = issue::Entity::find()
        .select_only()
        .column(issue::Column::MilestoneId)
        .column_as(issue::Column::Id.count(), "cnt")
        .filter(issue::Column::MilestoneId.is_in(ids.clone()))
        .filter(issue::Column::DeletedAt.is_null())
        .filter(issue::Column::State.ne("closed"))
        .group_by(issue::Column::MilestoneId)
        .into_tuple()
        .all(db)
        .await
        .context("db: count open issues by milestones")?;
    for (mid, cnt) in open {
        if let Some(mid) = mid {
            out.entry(mid).or_insert((0, 0)).0 = cnt;
        }
    }

    // closed issues = state == closed
    let closed: Vec<(Option<i64>, i64)> = issue::Entity::find()
        .select_only()
        .column(issue::Column::MilestoneId)
        .column_as(issue::Column::Id.count(), "cnt")
        .filter(issue::Column::MilestoneId.is_in(ids))
        .filter(issue::Column::DeletedAt.is_null())
        .filter(issue::Column::State.eq("closed"))
        .group_by(issue::Column::MilestoneId)
        .into_tuple()
        .all(db)
        .await
        .context("db: count closed issues by milestones")?;
    for (mid, cnt) in closed {
        if let Some(mid) = mid {
            out.entry(mid).or_insert((0, 0)).1 = cnt;
        }
    }

    Ok(out)
}

/// Batch-fetch milestone titles by ids (A3 enrich for issue responses).
pub async fn titles_by_ids(
    db: &DatabaseConnection,
    milestone_ids: &[i64],
) -> Result<std::collections::HashMap<i64, String>> {
    use std::collections::HashMap;

    let mut out = HashMap::new();
    if milestone_ids.is_empty() {
        return Ok(out);
    }
    let rows = MilestoneEntity::find()
        .filter(milestone::Column::Id.is_in(milestone_ids.iter().copied()))
        .select_only()
        .column(milestone::Column::Id)
        .column(milestone::Column::Title)
        .into_tuple()
        .all(db)
        .await
        .context("db: fetch milestone titles")?;
    for (id, title) in rows {
        out.insert(id, title);
    }
    Ok(out)
}

/// Delete a milestone and detach every issue / pull request referencing it.
///
/// GitHub semantics: deleting a milestone clears the association on linked
/// issues rather than deleting them (A5). Runs in one transaction.
pub async fn delete_cascade(db: &DatabaseConnection, milestone_id: i64) -> Result<()> {
    use crate::entities::{issue, pull_request};
    use sea_orm::sea_query::Expr;
    use sea_orm::TransactionTrait;

    let txn = db
        .begin()
        .await
        .context("db: begin delete-milestone transaction")?;

    issue::Entity::update_many()
        .col_expr(issue::Column::MilestoneId, Expr::value(Option::<i64>::None))
        .filter(issue::Column::MilestoneId.eq(milestone_id))
        .exec(&txn)
        .await
        .context("db: detach issues from milestone")?;

    pull_request::Entity::update_many()
        .col_expr(
            pull_request::Column::MilestoneId,
            Expr::value(Option::<i64>::None),
        )
        .filter(pull_request::Column::MilestoneId.eq(milestone_id))
        .exec(&txn)
        .await
        .context("db: detach pull requests from milestone")?;

    MilestoneEntity::delete_by_id(milestone_id)
        .exec(&txn)
        .await
        .context("db: delete milestone")?;

    txn.commit()
        .await
        .context("db: commit delete-milestone transaction")?;
    Ok(())
}
