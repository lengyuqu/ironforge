//! Organization CI configuration, environment secrets, and per-assignment masks.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261226_130001_create_ci_scopes"
    }
}

fn id() -> ColumnDef {
    ColumnDef::new(Alias::new("id"))
        .big_integer()
        .auto_increment()
        .primary_key()
        .not_null()
        .take()
}

fn text(manager: &SchemaManager<'_>, name: &'static str) -> ColumnDef {
    let mut column = ColumnDef::new(Alias::new(name));
    if manager.get_database_backend() == sea_orm::DatabaseBackend::MySql {
        column.custom(Alias::new("LONGTEXT"));
    } else {
        column.text();
    }
    column.not_null().take()
}

fn foreign_key(
    table: &'static str,
    column: &'static str,
    parent: &'static str,
) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .from(Alias::new(table), Alias::new(column))
        .to(Alias::new(parent), Alias::new("id"))
        .on_delete(ForeignKeyAction::Cascade)
        .take()
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let config = "ci_org_configs";
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(config))
                    .if_not_exists()
                    .col(id())
                    .col(
                        ColumnDef::new(Alias::new("org_id"))
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(Alias::new("kind")).string_len(8).not_null())
                    .col(
                        ColumnDef::new(Alias::new("name"))
                            .string_len(100)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Alias::new("visibility"))
                            .string_len(8)
                            .not_null(),
                    )
                    .col(text(manager, "payload"))
                    .col(
                        ColumnDef::new(Alias::new("created_at"))
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Alias::new("updated_at"))
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(&mut foreign_key(config, "org_id", "organizations"))
                    .index(
                        Index::create()
                            .unique()
                            .name("uq_ci_org_config")
                            .col(Alias::new("org_id"))
                            .col(Alias::new("kind"))
                            .col(Alias::new("name")),
                    )
                    .to_owned(),
            )
            .await?;

        let selection = "ci_org_config_repositories";
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(selection))
                    .if_not_exists()
                    .col(id())
                    .col(
                        ColumnDef::new(Alias::new("config_id"))
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Alias::new("repo_id"))
                            .big_integer()
                            .not_null(),
                    )
                    .foreign_key(&mut foreign_key(selection, "config_id", config))
                    .foreign_key(&mut foreign_key(selection, "repo_id", "repositories"))
                    .index(
                        Index::create()
                            .unique()
                            .name("uq_ci_org_config_repo")
                            .col(Alias::new("config_id"))
                            .col(Alias::new("repo_id")),
                    )
                    .to_owned(),
            )
            .await?;

        let env = "ci_environment_secrets";
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(env))
                    .if_not_exists()
                    .col(id())
                    .col(
                        ColumnDef::new(Alias::new("environment_id"))
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Alias::new("name"))
                            .string_len(100)
                            .not_null(),
                    )
                    .col(text(manager, "encrypted_value"))
                    .col(
                        ColumnDef::new(Alias::new("created_at"))
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Alias::new("updated_at"))
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(&mut foreign_key(env, "environment_id", "ci_environments"))
                    .index(
                        Index::create()
                            .unique()
                            .name("uq_ci_environment_secret")
                            .col(Alias::new("environment_id"))
                            .col(Alias::new("name")),
                    )
                    .to_owned(),
            )
            .await?;

        let masks = "ci_job_secret_masks";
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(masks))
                    .if_not_exists()
                    // Historical pipeline_jobs.id is INTEGER on PostgreSQL/MySQL.
                    .col(
                        ColumnDef::new(Alias::new("id"))
                            .integer()
                            .primary_key()
                            .not_null(),
                    )
                    .col(text(manager, "encrypted_values"))
                    .foreign_key(&mut foreign_key(masks, "id", "pipeline_jobs"))
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "CI configuration cannot be discarded; restore a pre-upgrade backup".into(),
        ))
    }
}
