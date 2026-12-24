//! PR workflow persistence: bound expected head commits for auto-merge and the
//! merge queue, plus pull-request assignees.
//!
//! * `pull_requests.auto_merge_expected_head_sha` — when set, auto-merge may
//!   only merge that exact commit; a moved head cancels it instead of merging
//!   a newer commit.
//! * `merge_queue_entries.expected_head_sha` — the commit the entry was
//!   enqueued for; a moved head fails the entry instead of merging new work.
//! * `pull_request_assignees` — multi-assignee junction for pull requests.
//!
//! All steps are idempotent so the migration can be re-run on every backend.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261224_000002_pr_workflow"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (table, column) in [
            ("pull_requests", "auto_merge_expected_head_sha"),
            ("merge_queue_entries", "expected_head_sha"),
        ] {
            if !manager.has_column(table, column).await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Alias::new(table))
                            .add_column(
                                ColumnDef::new(Alias::new(column))
                                    .string_len(64)
                                    .null()
                                    .to_owned(),
                            )
                            .to_owned(),
                    )
                    .await?;
            }
        }
        if !manager.has_table("pull_request_assignees").await? {
            manager
                .create_table(
                    Table::create()
                        .table(PullRequestAssignees::Table)
                        .if_not_exists()
                        .col(
                            ColumnDef::new(PullRequestAssignees::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(PullRequestAssignees::PrId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(PullRequestAssignees::UserId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(PullRequestAssignees::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(PullRequestAssignees::Table, PullRequestAssignees::PrId)
                                .to(PullRequests::Table, PullRequests::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(PullRequestAssignees::Table, PullRequestAssignees::UserId)
                                .to(Users::Table, Users::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("pull_request_assignees", "uq_pull_request_assignees")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("uq_pull_request_assignees")
                        .table(PullRequestAssignees::Table)
                        .col(PullRequestAssignees::PrId)
                        .col(PullRequestAssignees::UserId)
                        .unique()
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("pull_request_assignees", "idx_pull_request_assignees_user")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_pull_request_assignees_user")
                        .table(PullRequestAssignees::Table)
                        .col(PullRequestAssignees::UserId)
                        .col(PullRequestAssignees::PrId)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("pull_request_assignees").await? {
            manager
                .drop_table(
                    Table::drop()
                        .table(PullRequestAssignees::Table)
                        .if_exists()
                        .to_owned(),
                )
                .await?;
        }
        for (table, column) in [
            ("pull_requests", "auto_merge_expected_head_sha"),
            ("merge_queue_entries", "expected_head_sha"),
        ] {
            if manager.has_column(table, column).await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Alias::new(table))
                            .drop_column(Alias::new(column))
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}

#[derive(DeriveIden)]
enum PullRequestAssignees {
    Table,
    Id,
    PrId,
    UserId,
    CreatedAt,
}

#[derive(DeriveIden)]
enum PullRequests {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database;

    #[tokio::test]
    async fn adds_columns_and_assignees_table_idempotently() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        for sql in [
            "CREATE TABLE users(id INTEGER PRIMARY KEY)",
            "CREATE TABLE pull_requests(id INTEGER PRIMARY KEY, number INTEGER)",
            "CREATE TABLE merge_queue_entries(id INTEGER PRIMARY KEY, pr_id INTEGER)",
        ] {
            db.execute_unprepared(sql).await.unwrap();
        }
        let manager = SchemaManager::new(&db);
        Migration.up(&manager).await.unwrap();
        Migration.up(&manager).await.unwrap();
        assert!(manager
            .has_column("pull_requests", "auto_merge_expected_head_sha")
            .await
            .unwrap());
        assert!(manager
            .has_column("merge_queue_entries", "expected_head_sha")
            .await
            .unwrap());
        assert!(manager.has_table("pull_request_assignees").await.unwrap());
        db.execute_unprepared("INSERT INTO users(id) VALUES (1)")
            .await
            .unwrap();
        db.execute_unprepared("INSERT INTO pull_requests(id,number) VALUES (1,1)")
            .await
            .unwrap();
        db.execute_unprepared(
            "INSERT INTO pull_request_assignees(pr_id,user_id,created_at) \
             VALUES (1,1,'2026-12-24T00:00:00Z')",
        )
        .await
        .unwrap();
        assert!(db
            .execute_unprepared(
                "INSERT INTO pull_request_assignees(pr_id,user_id,created_at) \
                 VALUES (1,1,'2026-12-24T00:00:00Z')"
            )
            .await
            .is_err());
        Migration.down(&manager).await.unwrap();
        assert!(!manager
            .has_column("pull_requests", "auto_merge_expected_head_sha")
            .await
            .unwrap());
        assert!(!manager.has_table("pull_request_assignees").await.unwrap());
    }

    /// Round trip on the PostgreSQL / MySQL database named by the environment.
    #[tokio::test]
    async fn down_and_up_round_trip_on_the_backend_from_the_environment() {
        let Ok(url) = std::env::var("IRONFORGE_TEST_DATABASE_URL") else {
            return;
        };
        let db = crate::connect_with_pool(&url, 5, 60, 4)
            .await
            .expect("connect to IRONFORGE_TEST_DATABASE_URL");
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        let manager = SchemaManager::new(&db);
        assert!(manager
            .has_column("pull_requests", "auto_merge_expected_head_sha")
            .await
            .unwrap());
        assert!(manager
            .has_column("merge_queue_entries", "expected_head_sha")
            .await
            .unwrap());
        assert!(manager.has_table("pull_request_assignees").await.unwrap());
        crate::migrations::Migrator::down(&db, Some(1))
            .await
            .unwrap();
        assert!(!manager.has_table("pull_request_assignees").await.unwrap());
        assert!(!manager
            .has_column("pull_requests", "auto_merge_expected_head_sha")
            .await
            .unwrap());
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert!(manager.has_table("pull_request_assignees").await.unwrap());
    }
}
