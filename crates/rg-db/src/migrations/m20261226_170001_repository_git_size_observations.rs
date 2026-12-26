//! Background observations used by default-branch file size search.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261226_170001_repository_git_size_observations"
    }
}

#[derive(DeriveIden)]
enum Observations {
    #[sea_orm(iden = "repository_git_size_observations")]
    Table,
    RepoId,
    DefaultBranch,
    DefaultRefOid,
    ObservedAt,
    Bytes,
}

#[derive(DeriveIden)]
enum Repositories {
    #[sea_orm(iden = "repositories")]
    Table,
    Id,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Observations::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(Observations::RepoId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(Observations::DefaultBranch)
                            .string()
                            .not_null(),
                    )
                    .col(ColumnDef::new(Observations::DefaultRefOid).string_len(64))
                    .col(
                        ColumnDef::new(Observations::ObservedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(ColumnDef::new(Observations::Bytes).big_integer())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_git_size_observation_repo")
                            .from(Observations::Table, Observations::RepoId)
                            .to(Repositories::Table, Repositories::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "retain repository size observations on rollback; restore a backup for schema rollback"
                .into(),
        ))
    }
}
