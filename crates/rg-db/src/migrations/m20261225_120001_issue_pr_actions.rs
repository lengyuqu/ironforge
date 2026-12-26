//! Stable issue close metadata and pull request discussion locks.
use sea_orm_migration::prelude::*;

pub struct Migration;
impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261225_120001_issue_pr_actions"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table("issue_close_metadata").await? {
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new("issue_close_metadata"))
                        .col(
                            ColumnDef::new(Alias::new("issue_id"))
                                .big_integer()
                                .not_null()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("reason"))
                                .string_len(32)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("duplicate_issue_id"))
                                .big_integer()
                                .null(),
                        )
                        .col(ColumnDef::new(Alias::new("closed_by")).big_integer().null())
                        .col(
                            ColumnDef::new(Alias::new("closing_comment_id"))
                                .big_integer()
                                .null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(Alias::new("issue_close_metadata"), Alias::new("issue_id"))
                                .to(Alias::new("issues"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_table("pull_discussion_locks").await? {
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new("pull_discussion_locks"))
                        .col(
                            ColumnDef::new(Alias::new("pull_request_id"))
                                .big_integer()
                                .not_null()
                                .primary_key(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(
                                    Alias::new("pull_discussion_locks"),
                                    Alias::new("pull_request_id"),
                                )
                                .to(Alias::new("pull_requests"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        use sea_orm::{ConnectionTrait, Statement};
        let db = manager.get_connection();
        for table in ["issue_close_metadata", "pull_discussion_locks"] {
            if manager.has_table(table).await? {
                let row = db
                    .query_one_raw(Statement::from_string(
                        db.get_database_backend(),
                        format!("SELECT COUNT(*) FROM {table}"),
                    ))
                    .await?
                    .ok_or_else(|| DbErr::Custom("could not count migration data".into()))?;
                if row.try_get_by_index::<i64>(0)? != 0 {
                    return Err(DbErr::Custom("rollback requires restoring a backup: close metadata and discussion locks must be preserved".into()));
                }
            }
        }
        // Keep the empty tables in place. Older schemas ignore them, and a
        // later upgrade can safely reuse them without destructive DDL.
        Ok(())
    }
}
