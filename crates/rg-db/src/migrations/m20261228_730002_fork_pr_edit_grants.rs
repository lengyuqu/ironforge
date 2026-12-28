use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261228_730002_fork_pr_edit_grants"
    }
}

#[derive(DeriveIden)]
enum Grants {
    #[sea_orm(iden = "fork_pr_edit_grants")]
    Table,
    PrId,
    Version,
    Enabled,
    SourceRepoId,
    SourceOwnerId,
    SourceOrgId,
    TargetOwnerId,
    TargetOrgId,
    HeadBranch,
    BaseBranch,
    GrantedBy,
}

#[derive(DeriveIden)]
enum Pulls {
    #[sea_orm(iden = "pull_requests")]
    Table,
    Id,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Grants::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(Grants::PrId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Grants::Version).big_integer().not_null())
                    .col(ColumnDef::new(Grants::Enabled).boolean().not_null())
                    .col(
                        ColumnDef::new(Grants::SourceRepoId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Grants::SourceOwnerId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(Grants::SourceOrgId).big_integer())
                    .col(
                        ColumnDef::new(Grants::TargetOwnerId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(Grants::TargetOrgId).big_integer())
                    .col(ColumnDef::new(Grants::HeadBranch).text().not_null())
                    .col(ColumnDef::new(Grants::BaseBranch).text().not_null())
                    .col(ColumnDef::new(Grants::GrantedBy).big_integer().not_null())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_fork_pr_edit_grant_pr")
                            .from(Grants::Table, Grants::PrId)
                            .to(Pulls::Table, Pulls::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "retain fork edit grant state; restore a compatible backup for schema rollback".into(),
        ))
    }
}
