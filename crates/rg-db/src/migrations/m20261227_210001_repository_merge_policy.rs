//! Independent repository merge policy; missing rows preserve legacy behavior.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261227_210001_repository_merge_policy"
    }
}

#[derive(DeriveIden)]
enum Policies {
    #[sea_orm(iden = "repository_merge_policies")]
    Table,
    RepoId,
    Version,
    DefaultMergeMethod,
    AllowMerge,
    AllowSquash,
    AllowRebase,
    DeleteBranchOnMerge,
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
                    .table(Policies::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(Policies::RepoId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Policies::Version).big_integer().not_null())
                    .col(
                        ColumnDef::new(Policies::DefaultMergeMethod)
                            .string_len(16)
                            .not_null(),
                    )
                    .col(ColumnDef::new(Policies::AllowMerge).boolean().not_null())
                    .col(ColumnDef::new(Policies::AllowSquash).boolean().not_null())
                    .col(ColumnDef::new(Policies::AllowRebase).boolean().not_null())
                    .col(
                        ColumnDef::new(Policies::DeleteBranchOnMerge)
                            .boolean()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_repository_merge_policy_repo")
                            .from(Policies::Table, Policies::RepoId)
                            .to(Repositories::Table, Repositories::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "retain repository merge policy on rollback; restore a backup for schema rollback"
                .into(),
        ))
    }
}
