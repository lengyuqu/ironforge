//! Mark at most one explicitly selected stable default release per repository.
//!
//! `latest_repo_id` holds the repository id on the release chosen as the
//! explicit default and NULL on every other row. A unique index over
//! `latest_repo_id` lets SQLite, PostgreSQL and MySQL all enforce "at most one
//! explicit latest per repository" without partial indexes (MySQL has none).
//! Existing releases stay NULL: automatic ordering is unchanged until someone
//! opts in.
use sea_orm::{ConnectionTrait, Statement};
use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261224_140001_add_release_latest_marker"
    }
}

const TABLE: &str = "releases";
const COLUMN: &str = "latest_repo_id";
const INDEX: &str = "uq_releases_latest_repo_id";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column(TABLE, COLUMN).await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(TABLE))
                        .add_column(ColumnDef::new(Alias::new(COLUMN)).big_integer().null())
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_index(TABLE, INDEX).await? {
            manager
                .create_index(
                    Index::create()
                        .name(INDEX)
                        .table(Alias::new(TABLE))
                        .col(Alias::new(COLUMN))
                        .unique()
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        if manager.has_column(TABLE, COLUMN).await?
            && db
                .query_one_raw(Statement::from_string(
                    db.get_database_backend(),
                    "SELECT id FROM releases WHERE latest_repo_id IS NOT NULL LIMIT 1",
                ))
                .await?
                .is_some()
        {
            return Err(DbErr::Custom(
                "explicit release latest markers cannot be discarded safely; clear them first"
                    .into(),
            ));
        }
        if manager.has_index(TABLE, INDEX).await? {
            manager
                .drop_index(
                    Index::drop()
                        .name(INDEX)
                        .table(Alias::new(TABLE))
                        .to_owned(),
                )
                .await?;
        }
        if manager.has_column(TABLE, COLUMN).await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Alias::new(TABLE))
                        .drop_column(Alias::new(COLUMN))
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
    use sea_orm::Database;

    #[tokio::test]
    async fn unique_marker_allows_one_explicit_latest_per_repo_and_idempotent_upgrade() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        for sql in [
            "CREATE TABLE releases(id INTEGER PRIMARY KEY, repo_id INTEGER NOT NULL, tag_name TEXT)",
            "INSERT INTO releases(repo_id, tag_name) VALUES (1,'a'),(1,'b'),(2,'a')",
        ] {
            db.execute_unprepared(sql).await.unwrap();
        }
        let manager = SchemaManager::new(&db);
        Migration.up(&manager).await.unwrap();
        Migration.up(&manager).await.unwrap();
        db.execute_unprepared("UPDATE releases SET latest_repo_id=1 WHERE id=1")
            .await
            .unwrap();
        assert!(db
            .execute_unprepared("UPDATE releases SET latest_repo_id=1 WHERE id=2")
            .await
            .is_err());
        db.execute_unprepared("UPDATE releases SET latest_repo_id=2 WHERE id=3")
            .await
            .unwrap();
        assert!(Migration.down(&manager).await.is_err());
        db.execute_unprepared("UPDATE releases SET latest_repo_id=NULL")
            .await
            .unwrap();
        Migration.down(&manager).await.unwrap();
        Migration.up(&manager).await.unwrap();
    }
}
