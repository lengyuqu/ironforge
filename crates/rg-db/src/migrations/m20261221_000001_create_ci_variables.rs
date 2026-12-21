//! CI variables: plain configuration injected into pipeline jobs, scoped to a
//! repository or to one deployment environment.
//!
//! A unique index over (repo_id, name, environment) keys each variable. The
//! repository scope is stored as an empty string rather than NULL so the
//! unique index also holds on SQLite, PostgreSQL and MySQL.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261221_000001_create_ci_variables"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("ci_variables").await? {
            return Ok(());
        }
        manager
            .create_table(
                Table::create()
                    .table(CiVariables::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(CiVariables::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(CiVariables::RepoId).big_integer().not_null())
                    .col(ColumnDef::new(CiVariables::Name).string_len(255).not_null())
                    .col(ColumnDef::new(CiVariables::Value).text().not_null())
                    .col(
                        ColumnDef::new(CiVariables::Environment)
                            .string_len(255)
                            .not_null()
                            .default(""),
                    )
                    .col(
                        ColumnDef::new(CiVariables::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(CiVariables::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(CiVariables::Table, CiVariables::RepoId)
                            .to(Repositories::Table, Repositories::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("uq_ci_variables_repo_name_env")
                    .table(CiVariables::Table)
                    .col(CiVariables::RepoId)
                    .col(CiVariables::Name)
                    .col(CiVariables::Environment)
                    .unique()
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(CiVariables::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum CiVariables {
    Table,
    Id,
    RepoId,
    Name,
    Value,
    Environment,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Repositories {
    Table,
    Id,
}
