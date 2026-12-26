//! MySQL mapped the original unbounded job script to VARCHAR(255).
//! Do not truncate a workflow to make dispatch or a retry succeed.
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DbBackend, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() != DbBackend::MySql {
            return Ok(());
        }

        // MySQL commits DDL separately from recording the migration. A restart
        // between those steps must not rebuild the table again.
        let db = manager.get_connection();
        let sql = "SELECT DATA_TYPE FROM information_schema.columns \
                   WHERE table_schema = DATABASE() AND table_name = 'pipeline_jobs' \
                   AND column_name = 'script'";
        let column = db
            .query_one_raw(Statement::from_string(DbBackend::MySql, sql))
            .await?
            .ok_or_else(|| DbErr::Custom("missing pipeline_jobs.script".into()))?;
        if column.try_get_by_index::<String>(0)? == "longtext" {
            return Ok(());
        }
        manager
            .alter_table(
                Table::alter()
                    .table(Alias::new("pipeline_jobs"))
                    .modify_column(
                        ColumnDef::new(Alias::new("script"))
                            .custom(Alias::new("LONGTEXT"))
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "retain long pipeline scripts on rollback; restore a backup for schema rollback".into(),
        ))
    }
}
