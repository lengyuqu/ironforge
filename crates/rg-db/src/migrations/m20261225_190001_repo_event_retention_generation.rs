//! Atomically track repository event deletion, including older binaries.
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use sea_orm_migration::prelude::*;

pub struct Migration;
impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261225_190001_repo_event_retention_generation"
    }
}
#[derive(DeriveIden)]
enum RepoEventRetentionState {
    Table,
    RepoId,
    Generation,
    DeletedThroughId,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table("repo_event_retention_state").await? {
            manager
                .create_table(
                    Table::create()
                        .table(RepoEventRetentionState::Table)
                        .col(
                            ColumnDef::new(RepoEventRetentionState::RepoId)
                                .big_integer()
                                .not_null()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(RepoEventRetentionState::Generation)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(RepoEventRetentionState::DeletedThroughId)
                                .big_integer()
                                .not_null()
                                .default(0),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("repo_event_retention_state", "deleted_through_id")
            .await?
        {
            return Err(DbErr::Custom(
                "incomplete event retention schema; restore a backup before retrying".into(),
            ));
        }
        let db = manager.get_connection();
        let backend = db.get_database_backend();
        let exists_sql = match backend {
            DatabaseBackend::Sqlite => "SELECT name FROM sqlite_master WHERE type='trigger' AND name='rg_event_retention_watermark_v1'",
            DatabaseBackend::Postgres => "SELECT t.tgname FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=current_schema() AND c.relname='repo_events' AND t.tgname='rg_event_retention_watermark_v1' AND NOT t.tgisinternal",
            DatabaseBackend::MySql => "SELECT trigger_name FROM information_schema.triggers WHERE trigger_schema=DATABASE() AND trigger_name='rg_event_retention_watermark_v1'",
            _ => return Err(DbErr::Custom("unsupported database backend for event retention generation".into())),
        };
        if db
            .query_one_raw(Statement::from_string(backend, exists_sql))
            .await?
            .is_some()
        {
            return Ok(());
        }
        match backend {
            DatabaseBackend::Sqlite => db.execute_unprepared("CREATE TRIGGER rg_event_retention_watermark_v1 AFTER DELETE ON repo_events BEGIN INSERT INTO repo_event_retention_state (repo_id, generation, deleted_through_id) VALUES (OLD.repo_id, 1, OLD.id) ON CONFLICT(repo_id) DO UPDATE SET generation = generation + 1, deleted_through_id = MAX(deleted_through_id, OLD.id); END").await?,
            DatabaseBackend::Postgres => {
                db.execute_unprepared("CREATE OR REPLACE FUNCTION rg_event_retention_watermark_v1_fn() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO repo_event_retention_state (repo_id, generation, deleted_through_id) VALUES (OLD.repo_id, 1, OLD.id) ON CONFLICT (repo_id) DO UPDATE SET generation = repo_event_retention_state.generation + 1, deleted_through_id = GREATEST(repo_event_retention_state.deleted_through_id, EXCLUDED.deleted_through_id); RETURN OLD; END $$").await?;
                db.execute_unprepared("CREATE TRIGGER rg_event_retention_watermark_v1 AFTER DELETE ON repo_events FOR EACH ROW EXECUTE FUNCTION rg_event_retention_watermark_v1_fn()").await?
            }
            DatabaseBackend::MySql => db.execute_unprepared("CREATE TRIGGER rg_event_retention_watermark_v1 AFTER DELETE ON repo_events FOR EACH ROW INSERT INTO repo_event_retention_state (repo_id, generation, deleted_through_id) VALUES (OLD.repo_id, 1, OLD.id) ON DUPLICATE KEY UPDATE generation = generation + 1, deleted_through_id = GREATEST(deleted_through_id, OLD.id)").await?,
            _ => return Err(DbErr::Custom("unsupported database backend for event retention generation".into())),
        };
        Ok(())
    }
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "event retention generation cannot be discarded safely; restore a backup instead"
                .into(),
        ))
    }
}
