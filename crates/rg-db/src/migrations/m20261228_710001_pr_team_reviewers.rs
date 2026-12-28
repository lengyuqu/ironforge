use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261228_710001_pr_team_reviewers"
    }
}

#[derive(DeriveIden)]
enum Requests {
    #[sea_orm(iden = "pr_team_reviewer_requests")]
    Table,
    PrId,
    TeamId,
    RequestedById,
    CreatedAt,
}

#[derive(DeriveIden)]
enum PullRequests {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Teams {
    Table,
    Id,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Requests::Table)
                    .if_not_exists()
                    .col(ColumnDef::new(Requests::PrId).big_integer().not_null())
                    .col(ColumnDef::new(Requests::TeamId).big_integer().not_null())
                    .col(
                        ColumnDef::new(Requests::RequestedById)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Requests::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .primary_key(Index::create().col(Requests::PrId).col(Requests::TeamId))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_pr_team_reviewer_pull")
                            .from(Requests::Table, Requests::PrId)
                            .to(PullRequests::Table, PullRequests::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_pr_team_reviewer_team")
                            .from(Requests::Table, Requests::TeamId)
                            .to(Teams::Table, Teams::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "retain team review requests on rollback; restore a backup for schema rollback".into(),
        ))
    }
}
