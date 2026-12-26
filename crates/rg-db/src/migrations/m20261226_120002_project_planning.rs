//! Persist project field definitions, calendar iterations and item assignments.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261226_120002_project_planning"
    }
}

fn alias(name: &str) -> Alias {
    Alias::new(name)
}

fn project_fk(table: &str) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .name(format!("fk_{table}_project"))
        .from(alias(table), alias("project_id"))
        .to(alias("projects"), alias("id"))
        .on_delete(ForeignKeyAction::Cascade)
        .to_owned()
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let fields = "project_fields";
        if !manager.has_table(fields).await? {
            manager
                .create_table(
                    Table::create()
                        .table(alias(fields))
                        .col(ColumnDef::new(alias("project_id")).big_integer().not_null())
                        .col(ColumnDef::new(alias("key")).string_len(64).not_null())
                        .col(ColumnDef::new(alias("name")).string_len(200).not_null())
                        .col(ColumnDef::new(alias("kind")).string_len(16).not_null())
                        .col(ColumnDef::new(alias("options")).json().not_null())
                        .primary_key(Index::create().col(alias("project_id")).col(alias("key")))
                        .foreign_key(&mut project_fk(fields))
                        .to_owned(),
                )
                .await?;
        }
        let iterations = "project_iterations";
        if !manager.has_table(iterations).await? {
            manager
                .create_table(
                    Table::create()
                        .table(alias(iterations))
                        .col(
                            ColumnDef::new(alias("id"))
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(ColumnDef::new(alias("project_id")).big_integer().not_null())
                        .col(ColumnDef::new(alias("name")).string_len(200).not_null())
                        .col(ColumnDef::new(alias("start_date")).date().not_null())
                        .col(ColumnDef::new(alias("end_date")).date().not_null())
                        .foreign_key(&mut project_fk(iterations))
                        .to_owned(),
                )
                .await?;
        }
        let planning = "project_item_planning";
        if !manager.has_table(planning).await? {
            manager
                .create_table(
                    Table::create()
                        .table(alias(planning))
                        .col(
                            ColumnDef::new(alias("item_id"))
                                .big_integer()
                                .not_null()
                                .primary_key(),
                        )
                        .col(ColumnDef::new(alias("project_id")).big_integer().not_null())
                        .col(ColumnDef::new(alias("iteration_id")).big_integer())
                        .col(ColumnDef::new(alias("field_values")).json().not_null())
                        .foreign_key(
                            ForeignKey::create()
                                .name("fk_project_item_planning_item")
                                .from(alias(planning), alias("item_id"))
                                .to(alias("project_items"), alias("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .name("fk_project_item_planning_iteration")
                                .from(alias(planning), alias("iteration_id"))
                                .to(alias(iterations), alias("id"))
                                .on_delete(ForeignKeyAction::SetNull),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index(planning, "idx_project_item_planning_project")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_project_item_planning_project")
                        .table(alias(planning))
                        .col(alias("project_id"))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "restore the pre-upgrade backup to downgrade project planning".into(),
        ))
    }
}
