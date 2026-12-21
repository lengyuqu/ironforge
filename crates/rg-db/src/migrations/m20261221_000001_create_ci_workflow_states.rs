//! `ci_workflow_states`: whether a workflow definition is enabled.
//!
//! A workflow definition lives in the repository (`workflow_defs::catalog`),
//! not in a table: it changes with every commit and has no row of its own. The
//! *decision* to stop it from triggering is a separate fact that must survive
//! a push, so it is stored here, keyed by the definition's stable id — the
//! repository-relative path.
//!
//! `version` makes concurrent updates detectable: two clients that both read
//! version 3 and both write are not both right, so the second write is refused
//! with a conflict instead of silently winning.
//!
//! Only a new table; `up` is idempotent (table, columns and index are each
//! guarded) and `down` drops it. Rows are a decision, not a measurement, so
//! dropping them loses configuration — `down` is only for a rollback of this
//! feature.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261221_000001_create_ci_workflow_states"
    }
}

const TABLE: &str = "ci_workflow_states";
const UNIQUE_INDEX: &str = "uq_ci_workflow_states_repo_workflow";

// Explicit table name, matching the entity's `table_name` (CLAUDE.md pitfall
// 13): a derived `Iden` would produce the singular `ci_workflow_state`.
#[derive(DeriveIden)]
enum CiWorkflowStates {
    #[sea_orm(iden = "ci_workflow_states")]
    Table,
    Id,
    RepoId,
    WorkflowId,
    Enabled,
    Version,
    UpdatedById,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Repositories {
    Table,
    Id,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table(TABLE).await? {
            // Repair a partially applied schema: every column is guarded, so a
            // re-run after a failed create converges.
            self.add_missing_columns(manager).await?;
        } else {
            manager.create_table(table_create()).await?;
        }
        if !manager.has_index(TABLE, UNIQUE_INDEX).await? {
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name(UNIQUE_INDEX)
                        .table(CiWorkflowStates::Table)
                        .col(CiWorkflowStates::RepoId)
                        .col(CiWorkflowStates::WorkflowId)
                        .unique()
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(CiWorkflowStates::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}

impl Migration {
    async fn add_missing_columns(&self, manager: &SchemaManager<'_>) -> Result<(), DbErr> {
        let columns: [(CiWorkflowStates, ColumnDef); 8] = [
            (
                CiWorkflowStates::Id,
                ColumnDef::new(CiWorkflowStates::Id)
                    .big_integer()
                    .not_null()
                    .auto_increment()
                    .primary_key()
                    .to_owned(),
            ),
            (
                CiWorkflowStates::RepoId,
                ColumnDef::new(CiWorkflowStates::RepoId)
                    .big_integer()
                    .not_null()
                    .to_owned(),
            ),
            (
                CiWorkflowStates::WorkflowId,
                ColumnDef::new(CiWorkflowStates::WorkflowId)
                    .string_len(255)
                    .not_null()
                    .to_owned(),
            ),
            (
                CiWorkflowStates::Enabled,
                ColumnDef::new(CiWorkflowStates::Enabled)
                    .boolean()
                    .not_null()
                    .default(true)
                    .to_owned(),
            ),
            (
                CiWorkflowStates::Version,
                ColumnDef::new(CiWorkflowStates::Version)
                    .big_integer()
                    .not_null()
                    .default(1)
                    .to_owned(),
            ),
            (
                CiWorkflowStates::UpdatedById,
                ColumnDef::new(CiWorkflowStates::UpdatedById)
                    .big_integer()
                    .null()
                    .to_owned(),
            ),
            (
                CiWorkflowStates::CreatedAt,
                ColumnDef::new(CiWorkflowStates::CreatedAt)
                    .timestamp_with_time_zone()
                    .not_null()
                    .to_owned(),
            ),
            (
                CiWorkflowStates::UpdatedAt,
                ColumnDef::new(CiWorkflowStates::UpdatedAt)
                    .timestamp_with_time_zone()
                    .not_null()
                    .to_owned(),
            ),
        ];
        for (column, definition) in columns {
            let name = column.to_string();
            if !manager.has_column(TABLE, name.as_str()).await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(CiWorkflowStates::Table)
                            .add_column(definition)
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}

fn table_create() -> TableCreateStatement {
    Table::create()
        .table(CiWorkflowStates::Table)
        .if_not_exists()
        .col(
            ColumnDef::new(CiWorkflowStates::Id)
                .big_integer()
                .not_null()
                .auto_increment()
                .primary_key(),
        )
        .col(
            ColumnDef::new(CiWorkflowStates::RepoId)
                .big_integer()
                .not_null(),
        )
        // The definition's stable id: a repository-relative path such as
        // `.gitea/workflows/ci.yml`. Not a foreign key — there is no table of
        // definitions to point at, because they live in git.
        .col(
            ColumnDef::new(CiWorkflowStates::WorkflowId)
                .string_len(255)
                .not_null(),
        )
        .col(
            ColumnDef::new(CiWorkflowStates::Enabled)
                .boolean()
                .not_null()
                .default(true),
        )
        .col(
            ColumnDef::new(CiWorkflowStates::Version)
                .big_integer()
                .not_null()
                .default(1),
        )
        // `users.id` of the last writer. No foreign key: the decision must
        // outlive the account that made it (same reasoning as
        // `audit_log.on_behalf_of_user_id`).
        .col(
            ColumnDef::new(CiWorkflowStates::UpdatedById)
                .big_integer()
                .null(),
        )
        .col(
            ColumnDef::new(CiWorkflowStates::CreatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        .col(
            ColumnDef::new(CiWorkflowStates::UpdatedAt)
                .timestamp_with_time_zone()
                .not_null(),
        )
        // One row per workflow per repository: the arbiter of concurrent
        // writers, and what makes "enable" idempotent at the storage layer.
        .index(
            Index::create()
                .if_not_exists()
                .name(UNIQUE_INDEX)
                .col(CiWorkflowStates::RepoId)
                .col(CiWorkflowStates::WorkflowId)
                .unique(),
        )
        .foreign_key(
            ForeignKey::create()
                .from(CiWorkflowStates::Table, CiWorkflowStates::RepoId)
                .to(Repositories::Table, Repositories::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database, Statement};
    use sea_orm_migration::sea_query::{
        MysqlQueryBuilder, PostgresQueryBuilder, SqliteQueryBuilder,
    };
    use sea_orm_migration::MigratorTrait;

    async fn count(db: &sea_orm::DatabaseConnection, sql: &str) -> i64 {
        let row = db
            .query_one_raw(Statement::from_string(db.get_database_backend(), sql))
            .await
            .unwrap()
            .unwrap();
        row.try_get_by_index::<i64>(0).unwrap()
    }

    /// How many migrations to roll back so this one (and everything after it)
    /// is undone.
    fn rollback_steps() -> u32 {
        let migrations = crate::migrations::Migrator::migrations();
        let position = migrations
            .iter()
            .rev()
            .position(|migration| migration.name() == "m20261221_000001_create_ci_workflow_states")
            .expect("this migration must be registered");
        (position + 1) as u32
    }

    /// CLAUDE.md pitfall #13: the explicit table name must match the entity, on
    /// every backend, and the unique index must survive each dialect.
    #[test]
    fn ddl_uses_the_plural_table_name_and_unique_index_on_all_backends() {
        for sql in [
            table_create().to_string(SqliteQueryBuilder),
            table_create().to_string(PostgresQueryBuilder),
            table_create().to_string(MysqlQueryBuilder),
        ] {
            assert!(sql.contains(TABLE), "{TABLE} missing in: {sql}");
            assert!(
                !sql.contains("ci_workflow_state "),
                "singular table in: {sql}"
            );
            assert!(
                sql.contains(UNIQUE_INDEX),
                "{UNIQUE_INDEX} missing in: {sql}"
            );
        }
    }

    /// `down` really drops the table, and `up` recreates it.
    #[tokio::test]
    async fn down_drops_the_table_and_up_recreates_it() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'ci_workflow_states'"
            )
            .await,
            1
        );

        let steps = rollback_steps();
        crate::migrations::Migrator::down(&db, Some(steps))
            .await
            .unwrap();
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'ci_workflow_states'"
            )
            .await,
            0,
            "down must drop the table"
        );

        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'ci_workflow_states'"
            )
            .await,
            1
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'uq_ci_workflow_states_repo_workflow'"
            )
            .await,
            1,
            "the unique index must be back after re-apply"
        );
    }
}
