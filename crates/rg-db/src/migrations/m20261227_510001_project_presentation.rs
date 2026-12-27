//! Add the project README and opt-in organization visibility.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261227_510001_project_presentation"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let table = "projects";
        if !manager.has_column(table, "readme").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .add_column(ColumnDef::new(Alias::new("readme")).text())
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_column(table, "visibility").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(table))
                        .add_column(
                            ColumnDef::new(Alias::new("visibility"))
                                .string_len(16)
                                .not_null()
                                .default("private"),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "retain the project presentation columns or restore the pre-upgrade backup".into(),
        ))
    }
}
