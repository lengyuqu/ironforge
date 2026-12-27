//! Store issue documents and links with immutable version snapshots.
use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261227_520001_issue_artifacts"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let artifacts = Alias::new("issue_artifacts");
        let versions = Alias::new("issue_artifact_versions");
        if !manager.has_table("issue_artifacts").await? {
            manager
                .create_table(
                    Table::create()
                        .table(artifacts.clone())
                        .col(big("id").not_null().auto_increment().primary_key())
                        .col(big("issue_id").not_null())
                        .col(string("kind", 16).not_null())
                        .col(string("title", 256).not_null())
                        .col(big("version").not_null())
                        .col(big("created_by"))
                        .col(big("updated_by"))
                        .col(timestamp("created_at"))
                        .col(timestamp("updated_at"))
                        .foreign_key(&mut fk(
                            &artifacts,
                            "issue_id",
                            "issues",
                            ForeignKeyAction::Cascade,
                        ))
                        .foreign_key(&mut fk(
                            &artifacts,
                            "created_by",
                            "users",
                            ForeignKeyAction::SetNull,
                        ))
                        .foreign_key(&mut fk(
                            &artifacts,
                            "updated_by",
                            "users",
                            ForeignKeyAction::SetNull,
                        ))
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("issue_artifacts", "idx_issue_artifacts_issue")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_issue_artifacts_issue")
                        .table(artifacts.clone())
                        .col(Alias::new("issue_id"))
                        .col(Alias::new("id"))
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_table("issue_artifact_versions").await? {
            manager
                .create_table(
                    Table::create()
                        .table(versions.clone())
                        .col(big("artifact_id").not_null())
                        .col(big("version").not_null())
                        .col(string("title", 256).not_null())
                        .col(ColumnDef::new(Alias::new("body")).text())
                        .col(ColumnDef::new(Alias::new("url")).text())
                        .col(big("updated_by"))
                        .col(timestamp("updated_at"))
                        .col(string("key_hash", 64))
                        .col(string("request_hash", 64))
                        .primary_key(
                            Index::create()
                                .col(Alias::new("artifact_id"))
                                .col(Alias::new("version")),
                        )
                        .index(
                            Index::create()
                                .name("uq_issue_artifact_versions_key")
                                .col(Alias::new("key_hash"))
                                .unique(),
                        )
                        .foreign_key(&mut fk(
                            &versions,
                            "artifact_id",
                            "issue_artifacts",
                            ForeignKeyAction::Cascade,
                        ))
                        .foreign_key(&mut fk(
                            &versions,
                            "updated_by",
                            "users",
                            ForeignKeyAction::SetNull,
                        ))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "retain the issue artifact tables or restore the pre-upgrade backup".into(),
        ))
    }
}

fn big(column: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(column)).big_integer().take()
}

fn string(column: &str, len: u32) -> ColumnDef {
    ColumnDef::new(Alias::new(column)).string_len(len).take()
}

fn timestamp(column: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(column))
        .timestamp_with_time_zone()
        .not_null()
        .take()
}

fn fk(
    table: &Alias,
    column: &str,
    target: &str,
    action: ForeignKeyAction,
) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .from(table.clone(), Alias::new(column))
        .to(Alias::new(target), Alias::new("id"))
        .on_delete(action)
        .to_owned()
}
