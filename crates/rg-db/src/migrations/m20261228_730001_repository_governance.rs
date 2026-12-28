use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261228_730001_repository_governance"
    }
}

#[derive(DeriveIden)]
enum OrgRules {
    #[sea_orm(iden = "organization_branch_rules")]
    Table,
    Id,
    OrgId,
    BranchName,
    RequirePr,
    RequireStatusCheck,
    RequiredStatusChecks,
    RequireApproval,
    RequiredApprovals,
    AllowForcePush,
    RequireSignedCommits,
    AllowedPushUserIds,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Org {
    #[sea_orm(iden = "organizations")]
    Table,
    Id,
}

#[derive(DeriveIden)]
enum RepoFeatures {
    #[sea_orm(iden = "repository_features")]
    Table,
    RepoId,
    Version,
    IssuesEnabled,
    WikiEnabled,
}

#[derive(DeriveIden)]
enum Repo {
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
                    .table(OrgRules::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(OrgRules::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(OrgRules::OrgId).big_integer().not_null())
                    .col(
                        ColumnDef::new(OrgRules::BranchName)
                            .string_len(255)
                            .not_null(),
                    )
                    .col(ColumnDef::new(OrgRules::RequirePr).boolean().not_null())
                    .col(
                        ColumnDef::new(OrgRules::RequireStatusCheck)
                            .boolean()
                            .not_null(),
                    )
                    .col(ColumnDef::new(OrgRules::RequiredStatusChecks).text())
                    .col(
                        ColumnDef::new(OrgRules::RequireApproval)
                            .boolean()
                            .not_null(),
                    )
                    .col(ColumnDef::new(OrgRules::RequiredApprovals).big_integer())
                    .col(
                        ColumnDef::new(OrgRules::AllowForcePush)
                            .boolean()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(OrgRules::RequireSignedCommits)
                            .boolean()
                            .not_null(),
                    )
                    .col(ColumnDef::new(OrgRules::AllowedPushUserIds).text())
                    .col(
                        ColumnDef::new(OrgRules::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(OrgRules::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .index(
                        Index::create()
                            .name("uq_org_branch_rule")
                            .col(OrgRules::OrgId)
                            .col(OrgRules::BranchName)
                            .unique(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_org_branch_rule_org")
                            .from(OrgRules::Table, OrgRules::OrgId)
                            .to(Org::Table, Org::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_table(
                Table::create()
                    .table(RepoFeatures::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RepoFeatures::RepoId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(RepoFeatures::Version)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RepoFeatures::IssuesEnabled)
                            .boolean()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RepoFeatures::WikiEnabled)
                            .boolean()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_repository_features_repo")
                            .from(RepoFeatures::Table, RepoFeatures::RepoId)
                            .to(Repo::Table, Repo::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom("retain organization rules and repository feature settings; restore a compatible backup for schema rollback".into()))
    }
}
