//! Durable write receipts, discussion lock reasons and PR review attachments.
use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261226_160001_issue_pr_recovery"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table("write_receipts").await? {
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new("write_receipts"))
                        .col(
                            ColumnDef::new(Alias::new("id"))
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("repo_id"))
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("actor_id"))
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("operation"))
                                .string_len(32)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("operation_id"))
                                .string_len(32)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("fingerprint"))
                                .string_len(64)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("object_id"))
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("object_number"))
                                .big_integer()
                                .not_null(),
                        )
                        .index(
                            Index::create()
                                .name("uq_write_receipts_operation")
                                .col(Alias::new("repo_id"))
                                .col(Alias::new("actor_id"))
                                .col(Alias::new("operation"))
                                .col(Alias::new("operation_id"))
                                .unique(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(Alias::new("write_receipts"), Alias::new("repo_id"))
                                .to(Alias::new("repositories"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(Alias::new("write_receipts"), Alias::new("actor_id"))
                                .to(Alias::new("users"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        for table in ["issues", "pull_discussion_locks"] {
            if !manager.has_column(table, "lock_reason").await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Alias::new(table))
                            .add_column(
                                ColumnDef::new(Alias::new("lock_reason"))
                                    .string_len(32)
                                    .null(),
                            )
                            .to_owned(),
                    )
                    .await?;
            }
        }
        if !manager.has_column("attachments", "pr_review_id").await? {
            use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
            let db = manager.get_connection();
            let backend = db.get_database_backend();
            // MySQL 8 ignores inline REFERENCES on column definitions. All
            // three backends install the FK as part of the column addition.
            let ddl = if backend == DatabaseBackend::MySql {
                "ALTER TABLE attachments ADD COLUMN pr_review_id BIGINT NULL, ADD CONSTRAINT fk_attachments_pr_review FOREIGN KEY (pr_review_id) REFERENCES pr_reviews (id) ON DELETE CASCADE"
            } else {
                "ALTER TABLE attachments ADD COLUMN pr_review_id BIGINT REFERENCES pr_reviews (id) ON DELETE CASCADE"
            };
            db.execute_raw(Statement::from_string(backend, ddl)).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        use sea_orm::{ConnectionTrait, Statement};
        let db = manager.get_connection();
        for sql in [
            "SELECT COUNT(*) FROM write_receipts",
            "SELECT COUNT(*) FROM issues WHERE lock_reason IS NOT NULL",
            "SELECT COUNT(*) FROM pull_discussion_locks WHERE lock_reason IS NOT NULL",
            "SELECT COUNT(*) FROM attachments WHERE pr_review_id IS NOT NULL",
        ] {
            let count = db
                .query_one_raw(Statement::from_string(db.get_database_backend(), sql))
                .await?
                .ok_or_else(|| DbErr::Custom("could not read recovery migration state".into()))?
                .try_get_by_index::<i64>(0)?;
            if count != 0 {
                return Err(DbErr::Custom(
                    "restore an upgrade-time backup to downgrade; write recovery data must be preserved".into(),
                ));
            }
        }
        // Extra nullable columns and an empty table are safe for older
        // binaries. Retain them so a later upgrade can reuse the schema.
        Ok(())
    }
}
