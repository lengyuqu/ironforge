//! Persist project item archive state without changing stable identity.
use sea_orm_migration::prelude::*;

pub struct Migration;
impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261225_130000_project_item_archive"
    }
}
#[derive(DeriveIden)]
enum ProjectItems {
    Table,
    Archived,
}
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("project_items", "archived").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(ProjectItems::Table)
                        .add_column(
                            ColumnDef::new(ProjectItems::Archived)
                                .boolean()
                                .not_null()
                                .default(false),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // Retain the column and its data when rolling back the migration
        // marker. Reapply is idempotent; a full downgrade needs a backup.
        Ok(())
    }
}
