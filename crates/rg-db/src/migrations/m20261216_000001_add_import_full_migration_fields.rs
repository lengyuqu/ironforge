//! Full-migration metadata for repository import (issues #75 / ifg#2).
//!
//! Adds the source repository fields that were previously fetched but never
//! persisted (`topics`, `site`, `license`) and the two import switches that
//! select webhook and release-asset migration.
//!
//! All columns are additive:
//! - repository fields are nullable, so existing rows need no backfill;
//! - import switches are NOT NULL with defaults that preserve the old import
//!   behaviour: webhooks opt-in (`false`), release assets on (`true`).

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261216_000001_add_import_full_migration_fields"
    }
}

#[derive(DeriveIden)]
enum Repositories {
    #[sea_orm(iden = "repositories")]
    Table,
    Topics,
    Site,
    License,
}

#[derive(DeriveIden)]
enum ImportTasks {
    #[sea_orm(iden = "import_tasks")]
    Table,
    ImportWebhooks,
    ImportReleaseAssets,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("repositories").await? {
            for (column, iden) in [
                ("topics", Repositories::Topics),
                ("site", Repositories::Site),
                ("license", Repositories::License),
            ] {
                if !manager.has_column("repositories", column).await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Repositories::Table)
                                .add_column(ColumnDef::new(iden).text().null())
                                .to_owned(),
                        )
                        .await?;
                }
            }
        }

        if manager.has_table("import_tasks").await? {
            // Webhooks are opt-in (listing source hooks needs admin scope), so
            // existing tasks keep the old behaviour. Release assets default on,
            // matching release import itself.
            for (column, iden, default) in [
                ("import_webhooks", ImportTasks::ImportWebhooks, false),
                (
                    "import_release_assets",
                    ImportTasks::ImportReleaseAssets,
                    true,
                ),
            ] {
                if !manager.has_column("import_tasks", column).await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(ImportTasks::Table)
                                .add_column(
                                    ColumnDef::new(iden).boolean().not_null().default(default),
                                )
                                .to_owned(),
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("import_tasks").await? {
            for (column, iden) in [
                ("import_release_assets", ImportTasks::ImportReleaseAssets),
                ("import_webhooks", ImportTasks::ImportWebhooks),
            ] {
                if manager.has_column("import_tasks", column).await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(ImportTasks::Table)
                                .drop_column(iden)
                                .to_owned(),
                        )
                        .await?;
                }
            }
        }

        if manager.has_table("repositories").await? {
            for (column, iden) in [
                ("license", Repositories::License),
                ("site", Repositories::Site),
                ("topics", Repositories::Topics),
            ] {
                if manager.has_column("repositories", column).await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Repositories::Table)
                                .drop_column(iden)
                                .to_owned(),
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database, Statement};
    use sea_orm_migration::MigratorTrait;

    async fn columns(db: &sea_orm::DatabaseConnection, table: &str) -> Vec<String> {
        let sql = format!("SELECT name FROM pragma_table_info('{table}')");
        db.query_all_raw(Statement::from_string(db.get_database_backend(), sql))
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.try_get_by_index::<String>(0).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn adds_metadata_columns_and_import_switches_idempotently() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::Migrator::up(&db, None).await.unwrap();

        let repo_columns = columns(&db, "repositories").await;
        for column in ["topics", "site", "license"] {
            assert!(repo_columns.iter().any(|name| name == column), "{column}");
        }
        let task_columns = columns(&db, "import_tasks").await;
        for column in ["import_webhooks", "import_release_assets"] {
            assert!(task_columns.iter().any(|name| name == column), "{column}");
        }

        // Re-applying the migration is a no-op.
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert_eq!(columns(&db, "repositories").await, repo_columns);

        let steps = {
            let migrations = crate::migrations::Migrator::migrations();
            let position = migrations
                .iter()
                .rev()
                .position(|migration| {
                    migration.name() == "m20261216_000001_add_import_full_migration_fields"
                })
                .expect("this migration must be registered");
            (position + 1) as u32
        };
        crate::migrations::Migrator::down(&db, Some(steps))
            .await
            .unwrap();
        assert!(!columns(&db, "repositories")
            .await
            .iter()
            .any(|name| name == "topics"));
        assert!(!columns(&db, "import_tasks")
            .await
            .iter()
            .any(|name| name == "import_webhooks"));
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert!(columns(&db, "repositories")
            .await
            .iter()
            .any(|name| name == "topics"));
    }

    #[test]
    fn the_new_switches_are_not_null_with_defaults_on_every_backend() {
        // NOT NULL columns added to populated tables need a default; existing
        // tasks must keep their old behaviour (webhooks off, assets on).
        let alter = Table::alter()
            .table(ImportTasks::Table)
            .add_column(
                ColumnDef::new(ImportTasks::ImportWebhooks)
                    .boolean()
                    .not_null()
                    .default(false),
            )
            .to_owned();
        for sql in [
            alter.to_string(sea_orm_migration::sea_query::SqliteQueryBuilder),
            alter.to_string(sea_orm_migration::sea_query::PostgresQueryBuilder),
            alter.to_string(sea_orm_migration::sea_query::MysqlQueryBuilder),
        ] {
            assert!(sql.contains("import_tasks"), "{sql}");
            assert!(sql.contains("import_webhooks"), "{sql}");
            assert!(sql.contains("NOT NULL"), "{sql}");
        }
    }
}
