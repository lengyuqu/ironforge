//! Persist which workflow definition a dispatched pipeline ran.
//!
//! Push-triggered pipelines may merge several workflow files, so the column is
//! nullable: `NULL` means the run is not attributable to one stable workflow
//! id. A `workflow_dispatch` run records the definition's repository-relative
//! path (`.gitea/workflows/ci.yml`), which is what `GET /pipelines?workflow=`
//! filters on.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261222_000001_add_pipeline_workflow_id"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("pipelines", "workflow_id").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Pipelines::Table)
                        .add_column(ColumnDef::new(Pipelines::WorkflowId).text().null())
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_column("pipelines", "workflow_id").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Pipelines::Table)
                        .drop_column(Pipelines::WorkflowId)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

#[derive(DeriveIden)]
enum Pipelines {
    Table,
    WorkflowId,
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database, Statement};
    use sea_orm_migration::MigratorTrait;

    #[tokio::test]
    async fn adds_workflow_id_column_idempotently() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        async fn columns(db: &sea_orm::DatabaseConnection) -> Vec<String> {
            db.query_all_raw(Statement::from_string(
                db.get_database_backend(),
                "SELECT name FROM pragma_table_info('pipelines')",
            ))
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.try_get_by_index::<String>(0).unwrap())
            .collect()
        }
        let before = columns(&db).await;
        assert!(before.iter().any(|name| name == "workflow_id"));
        crate::migrations::Migrator::up(&db, None).await.unwrap();
        assert_eq!(columns(&db).await, before);
    }
}
