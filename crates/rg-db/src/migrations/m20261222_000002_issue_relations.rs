//! Repository-local edges. Clearing a parent removes the row.
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const GRAPHS: [(&str, &str); 2] = [
    ("issue_relations", "parent_issue_id"),
    ("issue_dependencies", "depends_on_issue_id"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (table, target) in GRAPHS {
            if !manager.has_table(table).await? {
                let mut schema = Table::create();
                schema
                    .table(Alias::new(table))
                    .col(
                        ColumnDef::new(Alias::new("id"))
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(Alias::new("created_by"))
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Alias::new("created_at"))
                            .timestamp_with_time_zone()
                            .not_null(),
                    );
                for (column, parent) in [
                    ("repo_id", "repositories"),
                    ("issue_id", "issues"),
                    (target, "issues"),
                ] {
                    schema
                        .col(ColumnDef::new(Alias::new(column)).big_integer().not_null())
                        .foreign_key(
                            ForeignKey::create()
                                .from(Alias::new(table), Alias::new(column))
                                .to(Alias::new(parent), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        );
                }
                manager.create_table(schema.to_owned()).await?;
            }
            // The source issue id is globally unique. Only dependency edges
            // may have multiple distinct targets for a single source.
            let unique = format!("uq_{table}_edge");
            if !manager.has_index(table, &unique).await? {
                let mut index = Index::create();
                index
                    .name(&unique)
                    .table(Alias::new(table))
                    .unique()
                    .col(Alias::new("issue_id"));
                if table == "issue_dependencies" {
                    index.col(Alias::new(target));
                }
                manager.create_index(index.to_owned()).await?;
            }
            let reverse = format!("idx_{table}_target");
            if !manager.has_index(table, &reverse).await? {
                manager
                    .create_index(
                        Index::create()
                            .name(&reverse)
                            .table(Alias::new(table))
                            .col(Alias::new(target))
                            .col(Alias::new("repo_id"))
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    // Preserve user data on a binary rollback, like the issue workflow migration.
    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
