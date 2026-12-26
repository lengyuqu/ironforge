//! Explicit project associations, templates and recoverable deletion.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261227_110001_project_lifecycle"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("projects", "is_template").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("projects"))
                        .add_column(
                            ColumnDef::new(Alias::new("is_template"))
                                .boolean()
                                .not_null()
                                .default(false),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_column("projects", "deleted_at").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("projects"))
                        .add_column(
                            ColumnDef::new(Alias::new("deleted_at")).timestamp_with_time_zone(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_table("project_links").await? {
            let project = Alias::new("project_id");
            let repository = Alias::new("repository_id");
            let team = Alias::new("team_id");
            let mut table = Table::create();
            table
                .table(Alias::new("project_links"))
                .col(
                    ColumnDef::new(Alias::new("id"))
                        .big_integer()
                        .not_null()
                        .auto_increment()
                        .primary_key(),
                )
                .col(ColumnDef::new(project.clone()).big_integer().not_null())
                .col(ColumnDef::new(repository.clone()).big_integer())
                // The service sets exactly one target column. MySQL does not allow
                // CHECK constraints on foreign keys with cascading actions.
                .col(ColumnDef::new(team.clone()).big_integer());
            for (name, column, target_table) in [
                ("project", project.clone(), "projects"),
                ("repository", repository.clone(), "repositories"),
                ("team", team.clone(), "teams"),
            ] {
                table.foreign_key(
                    ForeignKey::create()
                        .name(format!("fk_project_links_{name}"))
                        .from(Alias::new("project_links"), column)
                        .to(Alias::new(target_table), Alias::new("id"))
                        .on_delete(ForeignKeyAction::Cascade),
                );
            }
            manager.create_table(table).await?;
        }
        for (name, target) in [
            ("uq_project_links_repository", "repository_id"),
            ("uq_project_links_team", "team_id"),
        ] {
            if !manager.has_index("project_links", name).await? {
                manager
                    .create_index(
                        Index::create()
                            .name(name)
                            .table(Alias::new("project_links"))
                            .unique()
                            .col(Alias::new("project_id"))
                            .col(Alias::new(target))
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "restore the pre-upgrade backup to downgrade project lifecycle".into(),
        ))
    }
}
