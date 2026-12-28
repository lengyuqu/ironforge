//! Retain deletion state and the audit information for each new artifact revision.
use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261228_610001_issue_artifact_lifecycle"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("issue_artifacts", "deleted").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("issue_artifacts"))
                        .add_column(
                            ColumnDef::new(Alias::new("deleted"))
                                .boolean()
                                .not_null()
                                .default(false),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("issue_artifact_versions", "operation")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("issue_artifact_versions"))
                        .add_column(ColumnDef::new(Alias::new("operation")).string_len(24))
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("issue_artifact_versions", "restored_from_version")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("issue_artifact_versions"))
                        .add_column(
                            ColumnDef::new(Alias::new("restored_from_version")).big_integer(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        // Older binaries would ignore the deletion marker and expose tombstones.
        Err(DbErr::Custom(
            "retain artifact lifecycle data or restore the pre-upgrade backup".into(),
        ))
    }
}
