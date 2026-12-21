//! Issue workflow fields: pin/lock flags, transfer provenance, transfer log and
//! development-branch links.
//!
//! Additive only:
//! - `issues.is_pinned` / `issues.is_locked` are NOT NULL booleans with a
//!   `false` default, so existing rows keep their old behaviour;
//! - `issues.original_repo_id` / `original_number` are nullable and record the
//!   first repository/number after a transfer;
//! - `issue_transfers` maps an old `(repo_id, number)` to the transferred issue
//!   so a stale reference can be redirected;
//! - `issue_branches` stores the branches created for an issue through
//!   `issue develop`.
//!
//! `up` is idempotent (`has_table` / `has_column`). `down` drops the two new
//! tables and leaves the additive columns in place: SQLite cannot drop columns
//! portably through the schema builder, and nullable/boolean-default columns are
//! harmless to older code.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261221_000001_add_issue_workflow_fields"
    }
}

#[derive(DeriveIden)]
enum Issues {
    Table,
    IsPinned,
    IsLocked,
    OriginalRepoId,
    OriginalNumber,
}

#[derive(DeriveIden)]
enum IssueTransfers {
    #[sea_orm(iden = "issue_transfers")]
    Table,
    Id,
    IssueId,
    FromRepoId,
    FromNumber,
    ToRepoId,
    ToNumber,
    CreatedAt,
}

#[derive(DeriveIden)]
enum IssueBranches {
    #[sea_orm(iden = "issue_branches")]
    Table,
    Id,
    IssueId,
    RepoId,
    BranchName,
    CreatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("issues").await? {
            if !manager.has_column("issues", "is_pinned").await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Issues::Table)
                            .add_column(
                                ColumnDef::new(Issues::IsPinned)
                                    .boolean()
                                    .not_null()
                                    .default(false),
                            )
                            .to_owned(),
                    )
                    .await?;
            }
            if !manager.has_column("issues", "is_locked").await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Issues::Table)
                            .add_column(
                                ColumnDef::new(Issues::IsLocked)
                                    .boolean()
                                    .not_null()
                                    .default(false),
                            )
                            .to_owned(),
                    )
                    .await?;
            }
            if !manager.has_column("issues", "original_repo_id").await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Issues::Table)
                            .add_column(ColumnDef::new(Issues::OriginalRepoId).big_integer().null())
                            .to_owned(),
                    )
                    .await?;
            }
            if !manager.has_column("issues", "original_number").await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Issues::Table)
                            .add_column(ColumnDef::new(Issues::OriginalNumber).big_integer().null())
                            .to_owned(),
                    )
                    .await?;
            }
        }

        if !manager.has_table("issue_transfers").await? {
            manager
                .create_table(
                    Table::create()
                        .table(IssueTransfers::Table)
                        .if_not_exists()
                        .col(
                            ColumnDef::new(IssueTransfers::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(IssueTransfers::IssueId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueTransfers::FromRepoId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueTransfers::FromNumber)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueTransfers::ToRepoId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueTransfers::ToNumber)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueTransfers::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("issue_transfers", "idx_issue_transfers_from")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name("idx_issue_transfers_from")
                        .table(IssueTransfers::Table)
                        .col(IssueTransfers::FromRepoId)
                        .col(IssueTransfers::FromNumber)
                        .to_owned(),
                )
                .await?;
        }

        if !manager.has_table("issue_branches").await? {
            manager
                .create_table(
                    Table::create()
                        .table(IssueBranches::Table)
                        .if_not_exists()
                        .col(
                            ColumnDef::new(IssueBranches::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(IssueBranches::IssueId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueBranches::RepoId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueBranches::BranchName)
                                .string_len(255)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(IssueBranches::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("issue_branches", "idx_issue_branches_issue")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .unique()
                        .name("idx_issue_branches_issue")
                        .table(IssueBranches::Table)
                        .col(IssueBranches::IssueId)
                        .col(IssueBranches::BranchName)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("issue_branches").await? {
            manager
                .drop_table(
                    Table::drop()
                        .table(IssueBranches::Table)
                        .if_exists()
                        .to_owned(),
                )
                .await?;
        }
        if manager.has_table("issue_transfers").await? {
            manager
                .drop_table(
                    Table::drop()
                        .table(IssueTransfers::Table)
                        .if_exists()
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database, Statement};
    use sea_orm_migration::MigratorTrait;

    async fn columns(db: &sea_orm::DatabaseConnection, table: &str) -> Vec<String> {
        let sql = format!("SELECT name FROM pragma_table_info('{table}')");
        db.query_all_raw(Statement::from_string(db.get_database_backend(), sql))
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.try_get_by_index::<String>(0).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn adds_issue_workflow_schema_idempotently() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::Migrator::up(&db, None).await.unwrap();

        let issue_columns = columns(&db, "issues").await;
        for column in [
            "is_pinned",
            "is_locked",
            "original_repo_id",
            "original_number",
        ] {
            assert!(issue_columns.iter().any(|name| name == column), "{column}");
        }
        for table in ["issue_transfers", "issue_branches"] {
            let exists: i64 = db
                .query_one_raw(Statement::from_string(
                    db.get_database_backend(),
                    format!(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{table}'"
                    ),
                ))
                .await
                .unwrap()
                .unwrap()
                .try_get_by_index(0)
                .unwrap();
            assert_eq!(exists, 1, "{table} must exist");
        }

        // Re-applying the migration is a no-op.
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert_eq!(columns(&db, "issues").await, issue_columns);

        // Existing rows get the documented defaults.
        db.execute_raw(Statement::from_string(
            db.get_database_backend(),
            "INSERT INTO users(id, username, email, password_hash, is_admin, is_active, created_at, updated_at) \
             VALUES(1, 'u', 'u@example.com', 'x', 0, 1, '2024-01-01', '2024-01-01')",
        ))
        .await
        .unwrap();
        db.execute_raw(Statement::from_string(
            db.get_database_backend(),
            "INSERT INTO repositories(id, owner_id, name, is_private, default_branch, stars_count, forks_count, created_at, updated_at) \
             VALUES(1, 1, 'r', 0, 'main', 0, 0, '2024-01-01', '2024-01-01')",
        ))
        .await
        .unwrap();
        db.execute_raw(Statement::from_string(
            db.get_database_backend(),
            "INSERT INTO issues(id, repo_id, number, title, state, author_id, created_at, updated_at) \
             VALUES(1, 1, 1, 't', 'open', 1, '2024-01-01', '2024-01-01')",
        ))
        .await
        .unwrap();
        let row = db
            .query_one_raw(Statement::from_string(
                db.get_database_backend(),
                "SELECT is_pinned, is_locked, original_repo_id, original_number FROM issues WHERE id = 1",
            ))
            .await
            .unwrap()
            .unwrap();
        assert!(!row.try_get_by_index::<bool>(0).unwrap());
        assert!(!row.try_get_by_index::<bool>(1).unwrap());
        assert!(row.try_get_by_index::<Option<i64>>(2).unwrap().is_none());
        assert!(row.try_get_by_index::<Option<i64>>(3).unwrap().is_none());
    }

    #[test]
    fn new_columns_and_tables_compile_for_all_three_backends() {
        let alter = Table::alter()
            .table(Issues::Table)
            .add_column(
                ColumnDef::new(Issues::IsPinned)
                    .boolean()
                    .not_null()
                    .default(false),
            )
            .to_owned();
        let create_transfers = Table::create()
            .table(IssueTransfers::Table)
            .if_not_exists()
            .col(
                ColumnDef::new(IssueTransfers::Id)
                    .big_integer()
                    .not_null()
                    .auto_increment()
                    .primary_key(),
            )
            .col(
                ColumnDef::new(IssueTransfers::FromRepoId)
                    .big_integer()
                    .not_null(),
            )
            .to_owned();
        for sql in [
            alter.to_string(sea_orm_migration::sea_query::SqliteQueryBuilder),
            alter.to_string(sea_orm_migration::sea_query::PostgresQueryBuilder),
            alter.to_string(sea_orm_migration::sea_query::MysqlQueryBuilder),
        ] {
            assert!(sql.contains("issues") && sql.contains("is_pinned"), "{sql}");
        }
        for sql in [
            create_transfers.to_string(sea_orm_migration::sea_query::SqliteQueryBuilder),
            create_transfers.to_string(sea_orm_migration::sea_query::PostgresQueryBuilder),
            create_transfers.to_string(sea_orm_migration::sea_query::MysqlQueryBuilder),
        ] {
            assert!(
                sql.contains("issue_transfers") && sql.contains("from_repo_id"),
                "{sql}"
            );
        }
    }
}
