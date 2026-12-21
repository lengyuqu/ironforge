//! `repositories.archived` — an independent read-only state.
//!
//! Archiving is not deletion and not a visibility change: the repository and
//! its history stay readable, while every write path refuses to change it.
//! Existing rows default to `false`.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261221_000001_add_repo_archived"
    }
}

const REPOSITORIES: &str = "repositories";

#[derive(DeriveIden)]
enum Repositories {
    #[sea_orm(iden = "repositories")]
    Table,
    Archived,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column(REPOSITORIES, "archived").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Repositories::Table)
                        .add_column(
                            ColumnDef::new(Repositories::Archived)
                                .boolean()
                                .not_null()
                                .default(false),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_column(REPOSITORIES, "archived").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Repositories::Table)
                        .drop_column(Repositories::Archived)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database, Statement};
    use sea_orm_migration::MigratorTrait;

    async fn column_exists(db: &sea_orm::DatabaseConnection, table: &str, column: &str) -> bool {
        let sql =
            format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{column}'");
        let row = db
            .query_one_raw(Statement::from_string(db.get_database_backend(), sql))
            .await
            .unwrap()
            .unwrap();
        row.try_get_by_index::<i64>(0).unwrap() == 1
    }

    async fn column_has_default(
        db: &sea_orm::DatabaseConnection,
        table: &str,
        column: &str,
    ) -> bool {
        let sql =
            format!("SELECT dflt_value FROM pragma_table_info('{table}') WHERE name = '{column}'");
        let row = db
            .query_one_raw(Statement::from_string(db.get_database_backend(), sql))
            .await
            .unwrap()
            .unwrap();
        row.try_get_by_index::<Option<String>>(0).unwrap().is_some()
    }

    #[tokio::test]
    async fn the_column_is_added_with_a_false_default() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::Migrator::up(&db, None).await.unwrap();

        assert!(column_exists(&db, REPOSITORIES, "archived").await);
        assert!(
            column_has_default(&db, REPOSITORIES, "archived").await,
            "a NOT NULL column added to a populated table needs a default"
        );

        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert!(column_exists(&db, REPOSITORIES, "archived").await);
    }

    #[tokio::test]
    async fn down_drops_the_column_and_up_puts_it_back() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        let steps = {
            let migrations = crate::migrations::Migrator::migrations();
            let position = migrations
                .iter()
                .rev()
                .position(|migration| migration.name() == "m20261221_000001_add_repo_archived")
                .expect("this migration must be registered");
            (position + 1) as u32
        };

        crate::migrations::Migrator::down(&db, Some(steps))
            .await
            .unwrap();
        assert!(!column_exists(&db, REPOSITORIES, "archived").await);

        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert!(column_exists(&db, REPOSITORIES, "archived").await);
    }
}
