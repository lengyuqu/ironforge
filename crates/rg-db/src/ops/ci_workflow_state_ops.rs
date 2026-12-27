//! Database operations for `ci_workflow_states`.
//!
//! A workflow with no row is enabled: the default is absence, so a new
//! workflow file needs no provisioning. Writes therefore insert-or-update and
//! are guarded by the row's `version`, which is what makes two concurrent
//! updates detectable instead of last-writer-wins.

use sea_orm::sea_query::Expr;
use sea_orm::*;

use crate::entities::ci_workflow_state::{ActiveModel, Column, Entity, Model};

/// A write lost a race: the caller read version N and someone else already
/// wrote N+1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionConflict {
    /// The version currently stored.
    pub current_version: i64,
    /// Whether the stored state says enabled.
    pub current_enabled: bool,
}

impl std::fmt::Display for VersionConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the workflow state changed to version {} (enabled: {}) while this update was in flight",
            self.current_version, self.current_enabled
        )
    }
}

impl std::error::Error for VersionConflict {}

/// The stored state of one workflow, if it was ever written.
pub async fn find<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    workflow_id: &str,
) -> Result<Option<Model>, DbErr> {
    Entity::find()
        .filter(Column::RepoId.eq(repo_id))
        .filter(Column::WorkflowId.eq(workflow_id))
        .one(db)
        .await
}

/// Every stored state of one repository.
pub async fn list_by_repo<C: ConnectionTrait>(db: &C, repo_id: i64) -> Result<Vec<Model>, DbErr> {
    Entity::find()
        .filter(Column::RepoId.eq(repo_id))
        .order_by_asc(Column::WorkflowId)
        .all(db)
        .await
}

/// The ids of the repository's workflows that are switched off.
///
/// This is the only query the trigger path needs, and it must stay cheap: it
/// runs on every push.
pub async fn disabled_ids<C: ConnectionTrait>(db: &C, repo_id: i64) -> Result<Vec<String>, DbErr> {
    let rows = Entity::find()
        .filter(Column::RepoId.eq(repo_id))
        .filter(Column::Enabled.eq(false))
        .all(db)
        .await?;
    Ok(rows.into_iter().map(|row| row.workflow_id).collect())
}

/// Set the enabled flag, creating the row when it does not exist.
///
/// `expected_version` is what the caller last read (`None` for "there was no
/// row"). A mismatch is [`VersionConflict`], never a silent overwrite.
///
/// The insert path relies on the unique index: when a concurrent writer
/// inserted the same `(repo_id, workflow_id)` first, the conflict is turned
/// into a version check instead of a duplicate row.
pub async fn set_enabled(
    db: &DatabaseConnection,
    repo_id: i64,
    workflow_id: &str,
    enabled: bool,
    expected_version: Option<i64>,
    actor_id: Option<i64>,
) -> Result<Model, anyhow::Error> {
    let now = chrono::Utc::now();
    let existing = find(db, repo_id, workflow_id).await?;

    match existing {
        Some(row) => {
            // A caller that names a version must name the current one. A
            // caller that names none is an unconditional write (the CLI sends
            // the version it read, so this is only reachable from tests).
            if expected_version.is_some_and(|expected| expected != row.version) {
                return Err(anyhow::Error::new(VersionConflict {
                    current_version: row.version,
                    current_enabled: row.enabled,
                }));
            }
            let update = Entity::update_many()
                .filter(Column::Id.eq(row.id))
                .filter(Column::Version.eq(row.version))
                .col_expr(Column::Enabled, Expr::value(enabled))
                .col_expr(Column::Version, Expr::value(row.version + 1))
                .col_expr(Column::UpdatedById, Expr::value(actor_id))
                .col_expr(Column::UpdatedAt, Expr::value(now))
                .exec(db)
                .await?;
            if update.rows_affected == 0 {
                // Lost the race between the read and the update.
                let current = find(db, repo_id, workflow_id).await?;
                return Err(anyhow::Error::new(VersionConflict {
                    current_version: current.as_ref().map_or(0, |row| row.version),
                    current_enabled: current.as_ref().is_none_or(|row| row.enabled),
                }));
            }
            find(db, repo_id, workflow_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("workflow state disappeared after update"))
        }
        None => {
            if expected_version.is_some_and(|expected| expected != 0) {
                return Err(anyhow::Error::new(VersionConflict {
                    current_version: 0,
                    current_enabled: true,
                }));
            }
            let insert = Entity::insert(ActiveModel {
                repo_id: Set(repo_id),
                workflow_id: Set(workflow_id.to_string()),
                enabled: Set(enabled),
                version: Set(1),
                updated_by_id: Set(actor_id),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            })
            .exec(db)
            .await;
            match insert {
                Ok(_) => find(db, repo_id, workflow_id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("workflow state missing after insert")),
                // A plain insert works on all backends. A competing first
                // write must surface as a version conflict, not a no-op.
                Err(error)
                    if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) =>
                {
                    let Some(current) = find(db, repo_id, workflow_id).await? else {
                        return Err(error.into());
                    };
                    Err(VersionConflict {
                        current_version: current.version,
                        current_enabled: current.enabled,
                    }
                    .into())
                }
                Err(error) => Err(error.into()),
            }
        }
    }
}
