//! Persist pipeline attempt history.
//!
//! A pipeline's attempt timeline spans whole-run retries (which create a new
//! pipeline row) and single-job reruns (which reset a job in place). Before
//! either mutation the current attempt is frozen as a JSON snapshot so
//! `GET …/pipelines/{id}?attempt=N` can show the exact logs, statuses and
//! artifacts of that attempt without mixing results from different attempts.
//!
//! `attempt_history_json` holds an array of past attempt snapshots (empty or
//! `NULL` for pipelines that predate this feature). `attempt_source_json`
//! describes how the *current* attempt came to be (`initial`, `pipeline_retry`
//! or `job_rerun`); `NULL` means the source is unknown (historical rows).
//!
//! Both columns are nullable so existing rows stay valid and no default is
//! required on SQLite/PostgreSQL/MySQL.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261224_000002_add_pipeline_attempt_history"
    }
}

const PIPELINES: &str = "pipelines";

#[derive(DeriveIden)]
enum Pipelines {
    #[sea_orm(iden = "pipelines")]
    Table,
    AttemptHistoryJson,
    AttemptSourceJson,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (column, name) in [
            (Pipelines::AttemptHistoryJson, "attempt_history_json"),
            (Pipelines::AttemptSourceJson, "attempt_source_json"),
        ] {
            if !manager.has_column(PIPELINES, name).await? {
                let mut def = ColumnDef::new(column);
                // A single run can already exceed the MySQL TEXT limit.
                if name == "attempt_history_json"
                    && manager.get_database_backend()
                        == sea_orm_migration::sea_orm::DbBackend::MySql
                {
                    def.custom(Alias::new("LONGTEXT"));
                } else {
                    def.text();
                }
                manager
                    .alter_table(
                        Table::alter()
                            .table(Pipelines::Table)
                            .add_column(def.null())
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (column, name) in [
            (Pipelines::AttemptSourceJson, "attempt_source_json"),
            (Pipelines::AttemptHistoryJson, "attempt_history_json"),
        ] {
            if manager.has_column(PIPELINES, name).await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Pipelines::Table)
                            .drop_column(column)
                            .to_owned(),
                    )
                    .await?;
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

    async fn columns(db: &sea_orm::DatabaseConnection) -> Vec<String> {
        db.query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT name FROM pragma_table_info('pipelines') ORDER BY cid",
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.try_get_by_index::<String>(0).unwrap())
        .collect()
    }

    #[tokio::test]
    async fn adds_attempt_columns_idempotently() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        let before = columns(&db).await;
        assert!(before.iter().any(|name| name == "attempt_history_json"));
        assert!(before.iter().any(|name| name == "attempt_source_json"));
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert_eq!(columns(&db).await, before);
    }
}
