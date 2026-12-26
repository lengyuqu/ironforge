//! Add organization ownership and grants keyed by current membership records.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261226_120001_organization_projects"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("projects", "organization_id").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new("projects"))
                        .add_column(ColumnDef::new(Alias::new("organization_id")).big_integer())
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("projects", "idx_projects_organization")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_projects_organization")
                        .table(Alias::new("projects"))
                        .col(Alias::new("organization_id"))
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_table("project_member_roles").await? {
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new("project_member_roles"))
                        .col(
                            ColumnDef::new(Alias::new("project_id"))
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("membership_id"))
                                .big_integer()
                                .not_null(),
                        )
                        .col(ColumnDef::new(Alias::new("role")).string_len(16).not_null())
                        .primary_key(
                            Index::create()
                                .col(Alias::new("project_id"))
                                .col(Alias::new("membership_id")),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .name("fk_project_member_roles_project")
                                .from(Alias::new("project_member_roles"), Alias::new("project_id"))
                                .to(Alias::new("projects"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .name("fk_project_member_roles_membership")
                                .from(
                                    Alias::new("project_member_roles"),
                                    Alias::new("membership_id"),
                                )
                                .to(Alias::new("organization_members"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "restore the pre-upgrade backup to downgrade organization projects".into(),
        ))
    }
}
