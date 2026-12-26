//! Nullable type for existing issues. Lifecycle audit entries use audit_logs.
use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261227_410001_issue_lifecycle"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("issues", "issue_type").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("issues"))
                        .add_column(
                            ColumnDef::new(Alias::new("issue_type"))
                                .string_len(16)
                                .null(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "restore a pre-upgrade backup to downgrade issue lifecycle data safely".into(),
        ))
    }
}
