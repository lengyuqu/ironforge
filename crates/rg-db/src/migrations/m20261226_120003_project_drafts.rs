//! Store project-local drafts and immutable conversion receipts.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261226_120003_project_drafts"
    }
}

#[derive(DeriveIden)]
enum ProjectDrafts {
    Table,
    Id,
    ProjectId,
    Title,
    Body,
    Status,
    Archived,
    FieldValues,
    IterationId,
    Version,
    ConvertedRepoId,
    ConvertedIssueId,
    ConvertedItemId,
    CreatedAt,
    UpdatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        use ProjectDrafts::*;
        if !manager.has_table("project_drafts").await? {
            manager
                .create_table(
                    sea_orm_migration::prelude::Table::create()
                        .table(ProjectDrafts::Table)
                        .col(
                            ColumnDef::new(Id)
                                .big_integer()
                                .not_null()
                                .primary_key()
                                .auto_increment(),
                        )
                        .col(ColumnDef::new(ProjectId).big_integer().not_null())
                        .col(ColumnDef::new(Title).string_len(200).not_null())
                        .col(ColumnDef::new(Body).text())
                        .col(ColumnDef::new(Status).string_len(16).not_null())
                        .col(ColumnDef::new(Archived).boolean().not_null().default(false))
                        .col(ColumnDef::new(FieldValues).json().not_null())
                        .col(ColumnDef::new(IterationId).big_integer())
                        .col(ColumnDef::new(Version).big_integer().not_null())
                        .col(ColumnDef::new(ConvertedRepoId).big_integer())
                        .col(ColumnDef::new(ConvertedIssueId).big_integer())
                        .col(ColumnDef::new(ConvertedItemId).big_integer())
                        .col(
                            ColumnDef::new(CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(UpdatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .name("fk_project_drafts_project")
                                .from(ProjectDrafts::Table, ProjectId)
                                .to(Alias::new("projects"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .name("fk_project_drafts_iteration")
                                .from(ProjectDrafts::Table, IterationId)
                                .to(Alias::new("project_iterations"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::SetNull),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("project_drafts", "idx_project_drafts_project")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_project_drafts_project")
                        .table(ProjectDrafts::Table)
                        .col(ProjectId)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "restore the pre-upgrade backup to downgrade project drafts".into(),
        ))
    }
}
