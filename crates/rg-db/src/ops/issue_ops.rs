//! Database operations for issues.

use anyhow::{Context, Result};
use sea_orm::sea_query::{Expr, Func, LikeExpr, Query};
use sea_orm::*;

use crate::entities::issue::{self, ActiveModel, Entity as IssueEntity, Model as Issue};
use crate::entities::{issue_assignee, issue_label, issue_number_claim as claim};

/// A historical URL cannot safely select a single issue.
#[derive(Debug, thiserror::Error)]
#[error("this issue number has conflicting transfer history; refusing to select an issue")]
pub struct AmbiguousIssueNumber;

/// A claimed coordinate always refers to the same stable issue ID.
/// An absent row is possible for fixtures or repositories predating claims.
pub async fn number_owner<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    number: i64,
) -> Result<Option<i64>> {
    match claim::Entity::find_by_id((repo_id, number)).one(db).await? {
        Some(row) => Ok(Some(row.issue_id.ok_or(AmbiguousIssueNumber)?)),
        None => Ok(None),
    }
}

pub async fn claim_number(tx: &DatabaseTransaction, row: &Issue) -> Result<()> {
    claim::ActiveModel {
        repo_id: Set(row.repo_id),
        number: Set(row.number),
        issue_id: Set(Some(row.id)),
    }
    .insert(tx)
    .await
    .context("db: claim issue number")?;
    Ok(())
}

/// Imported issues preserve their source numbers, including gaps. An old
/// redirect may never be reclaimed by an import or an import retry.
pub async fn insert_claimed(tx: &DatabaseTransaction, model: ActiveModel) -> Result<Issue> {
    let row = model.insert(tx).await.context("db: create issue")?;
    claim_number(tx, &row).await?;
    Ok(row)
}

/// Find an issue by (repo_id, number).
pub async fn find_by_repo_and_number<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    number: i64,
) -> Result<Option<Issue>> {
    Ok(find_coordinate(db, repo_id, number)
        .await?
        .filter(|row| row.deleted_at.is_none()))
}

/// Resolve only the current coordinate, including a tombstone. Historical
/// claims protect identity and are never followed by this lookup.
pub async fn find_coordinate<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    number: i64,
) -> Result<Option<Issue>> {
    let owner = number_owner(db, repo_id, number).await?;
    let found = IssueEntity::find()
        .filter(issue::Column::RepoId.eq(repo_id))
        .filter(issue::Column::Number.eq(number))
        .one(db)
        .await
        .context("db: find issue by repo and number")?;
    if let (Some(id), Some(issue)) = (owner, &found) {
        if issue.id != id {
            return Err(AmbiguousIssueNumber.into());
        }
    }
    Ok(found)
}

/// Find an issue by ID.
pub async fn find_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<Issue>> {
    IssueEntity::find_by_id(id)
        .filter(issue::Column::DeletedAt.is_null())
        .one(db)
        .await
        .context("db: find issue by id")
}

/// Find issues by IDs (batch query using IN clause).
/// Returns only existing issues — missing IDs are silently skipped.
pub async fn find_by_ids(db: &DatabaseConnection, ids: &[i64]) -> Result<Vec<Issue>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    IssueEntity::find()
        .filter(issue::Column::Id.is_in(ids.iter().copied()))
        .filter(issue::Column::DeletedAt.is_null())
        .all(db)
        .await
        .context("db: find issues by ids")
}

/// Milestone filter semantics for issue listing (GitHub-compatible subset).
///
/// - `Id(id)` — issue belongs to the milestone with `id`
/// - `Any`    — issue has any milestone (`*`)
/// - `None`   — issue has no milestone (`none`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MilestoneFilter {
    Id(i64),
    Any,
    None,
}

#[derive(Default)]
pub struct IssueFilters<'a> {
    pub state: Option<&'a str>,
    pub milestone: Option<MilestoneFilter>,
    pub label_ids: &'a [i64],
    pub assignee_id: Option<i64>,
    /// Filter by issue author user id.
    pub author_id: Option<i64>,
    pub keyword: Option<&'a str>,
    pub issue_type: Option<&'a str>,
    pub sort: IssueSort,
}

#[derive(Clone, Copy, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSort {
    #[default]
    Newest,
    Oldest,
    RecentlyUpdated,
    LeastRecentlyUpdated,
}

/// List issues for a repo, optionally filtered by state.
pub async fn list_by_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    state: Option<&str>,
) -> Result<Vec<Issue>> {
    let mut query = IssueEntity::find()
        .filter(issue::Column::RepoId.eq(repo_id))
        .filter(issue::Column::DeletedAt.is_null());
    if let Some(s) = state {
        if !super::state_means_every_state(s) {
            query = query.filter(issue::Column::State.eq(s));
        }
    }
    query
        .order_by_desc(issue::Column::CreatedAt)
        .all(db)
        .await
        .context("db: list issues by repo")
}

/// Paginated list of issues for a repo.
/// Returns (data, total) — SQL LIMIT/OFFSET pushed to the database.
pub async fn list_by_repo_paginated(
    db: &DatabaseConnection,
    repo_id: i64,
    state: Option<&str>,
    milestone: Option<MilestoneFilter>,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Issue>, i64)> {
    list_by_repo_filtered(
        db,
        repo_id,
        IssueFilters {
            state,
            milestone,
            ..Default::default()
        },
        offset,
        limit,
    )
    .await
}

/// Apply all filters before counting and paging the matching repository issues.
pub async fn list_by_repo_filtered(
    db: &DatabaseConnection,
    repo_id: i64,
    filters: IssueFilters<'_>,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Issue>, i64)> {
    let mut base = IssueEntity::find()
        .filter(issue::Column::RepoId.eq(repo_id))
        .filter(issue::Column::DeletedAt.is_null());
    if let Some(s) = filters.state {
        if !super::state_means_every_state(s) {
            base = base.filter(issue::Column::State.eq(s));
        }
    }
    if let Some(m) = filters.milestone {
        base = match m {
            MilestoneFilter::Id(id) => base.filter(issue::Column::MilestoneId.eq(id)),
            MilestoneFilter::Any => base.filter(issue::Column::MilestoneId.is_not_null()),
            MilestoneFilter::None => base.filter(issue::Column::MilestoneId.is_null()),
        };
    }
    for &label in filters.label_ids {
        base = base.filter(
            issue::Column::Id.in_subquery(
                Query::select()
                    .column(issue_label::Column::IssueId)
                    .from(issue_label::Entity)
                    .and_where(issue_label::Column::LabelId.eq(label))
                    .to_owned(),
            ),
        );
    }
    if let Some(assignee) = filters.assignee_id {
        base = base.filter(
            issue::Column::Id.in_subquery(
                Query::select()
                    .column(issue_assignee::Column::IssueId)
                    .from(issue_assignee::Entity)
                    .and_where(issue_assignee::Column::UserId.eq(assignee))
                    .to_owned(),
            ),
        );
    }
    if let Some(issue_type) = filters.issue_type {
        base = base.filter(if issue_type == "none" {
            issue::Column::IssueType.is_null()
        } else {
            issue::Column::IssueType.eq(issue_type)
        });
    }
    if let Some(author) = filters.author_id {
        base = base.filter(issue::Column::AuthorId.eq(author));
    }
    if let Some(keyword) = filters.keyword {
        let pattern = super::like_pattern(keyword);
        let matches = |column| {
            Expr::expr(Func::lower(Expr::col(column))).like(LikeExpr::new(&pattern).escape('!'))
        };
        base = base.filter(
            Condition::any()
                .add(matches(issue::Column::Title))
                .add(matches(issue::Column::Body)),
        );
    }

    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count issues by repo")?;
    if offset >= total {
        return Ok((Vec::new(), total as i64));
    }
    let (column, order) = match filters.sort {
        IssueSort::Newest => (issue::Column::CreatedAt, Order::Desc),
        IssueSort::Oldest => (issue::Column::CreatedAt, Order::Asc),
        IssueSort::RecentlyUpdated => (issue::Column::UpdatedAt, Order::Desc),
        IssueSort::LeastRecentlyUpdated => (issue::Column::UpdatedAt, Order::Asc),
    };
    let issues = base
        .order_by_desc(issue::Column::IsPinned)
        .order_by(column, order.clone())
        .order_by(issue::Column::Id, order)
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list issues by repo (paginated)")?;

    Ok((issues, total as i64))
}

/// Call under the repository lock held through insert and commit. Deleted
/// issues and historical claims both contribute to the high water mark.
pub async fn next_number<C: ConnectionTrait>(db: &C, repo_id: i64) -> Result<i64> {
    let live = IssueEntity::find()
        .filter(issue::Column::RepoId.eq(repo_id))
        .order_by_desc(issue::Column::Number)
        .select_only()
        .column(issue::Column::Number)
        .into_tuple::<i64>()
        .one(db)
        .await?
        .unwrap_or_default();
    let used = claim::Entity::find()
        .filter(claim::Column::RepoId.eq(repo_id))
        .order_by_desc(claim::Column::Number)
        .one(db)
        .await?
        .map_or(0, |row| row.number);
    std::cmp::max(live, used)
        .checked_add(1)
        .context("issue number range exhausted")
}

/// Create a new issue.
pub async fn create<C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>>(
    db: &C,
    model: ActiveModel,
) -> Result<Issue> {
    let tx = db.begin().await?;
    let row = insert_claimed(&tx, model).await?;
    tx.commit().await?;
    Ok(row)
}

/// Update an issue.
pub async fn update(db: &DatabaseConnection, model: ActiveModel) -> Result<Issue> {
    model.update(db).await.context("db: update issue")
}

/// Compare-and-swap update of an issue row.
///
/// Writes every mutable field of `desired` only when the stored `updated_at`
/// still equals `expected_updated_at`. Returns `false` when another writer
/// changed the row first, so callers can surface a version conflict instead of
/// overwriting the other change.
pub async fn update_if_unchanged<C: ConnectionTrait>(
    db: &C,
    desired: &Issue,
    expected_updated_at: chrono::DateTime<chrono::Utc>,
) -> Result<bool> {
    use sea_orm::sea_query::Expr;

    let result = IssueEntity::update_many()
        .col_expr(issue::Column::Title, Expr::value(desired.title.clone()))
        .col_expr(issue::Column::Body, Expr::value(desired.body.clone()))
        .col_expr(issue::Column::State, Expr::value(desired.state.clone()))
        .col_expr(
            issue::Column::IssueType,
            Expr::value(desired.issue_type.clone()),
        )
        .col_expr(issue::Column::Labels, Expr::value(desired.labels.clone()))
        .col_expr(issue::Column::AssigneeId, Expr::value(desired.assignee_id))
        .col_expr(
            issue::Column::MilestoneId,
            Expr::value(desired.milestone_id),
        )
        .col_expr(issue::Column::ClosedAt, Expr::value(desired.closed_at))
        .col_expr(issue::Column::UpdatedAt, Expr::value(desired.updated_at))
        .filter(issue::Column::Id.eq(desired.id))
        .filter(issue::Column::RepoId.eq(desired.repo_id))
        .filter(issue::Column::Number.eq(desired.number))
        .filter(issue::Column::DeletedAt.is_null())
        .filter(issue::Column::UpdatedAt.eq(expected_updated_at))
        .exec(db)
        .await
        .context("db: update issue with version guard")?;
    Ok(result.rows_affected == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::issue::ActiveModel;
    use chrono::Utc;
    use sea_orm::Set;

    async fn setup_test_db() -> DatabaseConnection {
        use sea_orm::{ConnectOptions, Database, Statement};
        let mut opt = ConnectOptions::new("sqlite::memory:");
        opt.max_connections(1);
        let db = Database::connect(opt)
            .await
            .expect("connect to in-memory db");
        crate::run_migrations(&db).await.expect("run migrations");
        // Insert minimal user + repos to satisfy FK constraints
        db.execute_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "INSERT INTO users(id, username, email, password_hash, is_admin, is_active, created_at, updated_at) VALUES(1, 'test', 'test@test.com', 'x', 0, 1, '2024-01-01', '2024-01-01')",
        )).await.expect("insert test user");
        db.execute_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "INSERT INTO repositories(id, owner_id, name, is_private, default_branch, stars_count, forks_count, created_at, updated_at) VALUES(1, 1, 'testrepo', 0, 'main', 0, 0, '2024-01-01', '2024-01-01')",
        )).await.expect("insert test repo 1");
        db.execute_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "INSERT INTO repositories(id, owner_id, name, is_private, default_branch, stars_count, forks_count, created_at, updated_at) VALUES(2, 1, 'testrepo2', 0, 'main', 0, 0, '2024-01-01', '2024-01-01')",
        )).await.expect("insert test repo 2");
        db
    }

    async fn create_test_issue(
        db: &DatabaseConnection,
        repo_id: i64,
        number: i64,
        title: &str,
    ) -> Issue {
        let model = ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id),
            number: Set(number),
            title: Set(title.to_string()),
            body: Set(None),
            state: Set("open".to_string()),
            author_id: Set(1),
            assignee_id: Set(None),
            milestone_id: Set(None),
            labels: Set(None),
            created_at: Set(Utc::now()),
            updated_at: Set(Utc::now()),
            closed_at: Set(None),
            deleted_at: Set(None),
            is_pinned: Set(false),
            is_locked: Set(false),
            lock_reason: Set(None),
            original_repo_id: Set(None),
            original_number: Set(None),
            issue_type: Set(None),
        };
        create(db, model).await.expect("create test issue")
    }

    #[tokio::test]
    async fn test_find_by_ids_empty() {
        let db = setup_test_db().await;
        let result = find_by_ids(&db, &[]).await.unwrap();
        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn test_find_by_ids_single() {
        let db = setup_test_db().await;
        let issue = create_test_issue(&db, 1, 1, "test issue").await;

        let result = find_by_ids(&db, &[issue.id]).await.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, issue.id);
        assert_eq!(result[0].title, "test issue");
    }

    #[tokio::test]
    async fn test_find_by_ids_multiple() {
        let db = setup_test_db().await;
        let i1 = create_test_issue(&db, 1, 1, "issue 1").await;
        let _i2 = create_test_issue(&db, 1, 2, "issue 2").await;
        let i3 = create_test_issue(&db, 2, 1, "other repo").await;

        // Query i1 and i3, skip i2
        let result = find_by_ids(&db, &[i1.id, i3.id]).await.unwrap();
        assert_eq!(result.len(), 2);
        let titles: Vec<&str> = result.iter().map(|i| i.title.as_str()).collect();
        assert!(titles.contains(&"issue 1"));
        assert!(titles.contains(&"other repo"));
    }

    #[tokio::test]
    async fn test_find_by_ids_nonexistent() {
        let db = setup_test_db().await;
        let issue = create_test_issue(&db, 1, 1, "exists").await;

        // Query existing + non-existing IDs
        let result = find_by_ids(&db, &[issue.id, 99999]).await.unwrap();
        assert_eq!(result.len(), 1); // only existing returned
        assert_eq!(result[0].id, issue.id);
    }

    #[tokio::test]
    async fn test_find_by_repo_and_number() {
        let db = setup_test_db().await;
        create_test_issue(&db, 1, 5, "repo 1 #5").await;
        create_test_issue(&db, 2, 5, "repo 2 #5").await;

        let r1 = find_by_repo_and_number(&db, 1, 5).await.unwrap();
        assert!(r1.is_some());
        assert_eq!(r1.unwrap().title, "repo 1 #5");

        let r2 = find_by_repo_and_number(&db, 2, 5).await.unwrap();
        assert!(r2.is_some());
        assert_eq!(r2.unwrap().title, "repo 2 #5");

        let none = find_by_repo_and_number(&db, 1, 99).await.unwrap();
        assert!(none.is_none());
    }
}
