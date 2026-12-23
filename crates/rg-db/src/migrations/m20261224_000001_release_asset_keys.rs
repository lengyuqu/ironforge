//! Pin the pre-upgrade namespace without moving any blob. Existing duplicate
//! names stay addressable by id. Only the first row reserves the name.
//! New writes always reserve it and also check for unclaimed historical rows.
use sea_orm::{ConnectionTrait, Statement};
use sea_orm_migration::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub struct Migration;
const TABLE: &str = "release_assets";
const INDEX: &str = "uq_release_assets_name_key";

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261224_000001_release_asset_keys"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (name, mut column) in [
            (
                "storage_key",
                ColumnDef::new(Alias::new("storage_key")).text().to_owned(),
            ),
            (
                "name_key",
                ColumnDef::new(Alias::new("name_key"))
                    .string_len(64)
                    .to_owned(),
            ),
        ] {
            if !manager.has_column(TABLE, name).await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Alias::new(TABLE))
                            .add_column(column.null())
                            .to_owned(),
                    )
                    .await?;
            }
        }
        let db = manager.get_connection();
        let mut last_release = 0i64;
        let mut last_id = 0i64;
        let mut seen = HashSet::new();
        loop {
            let rows = db.query_all_raw(Statement::from_string(db.get_database_backend(), format!(
                "SELECT a.id, a.release_id, a.filename, a.storage_key, r.name AS repo_name, \
                 CASE WHEN r.org_id IS NULL THEN u.username ELSE o.name END AS namespace_owner \
                 FROM release_assets a JOIN releases rel ON rel.id=a.release_id \
                 JOIN repositories r ON r.id=rel.repo_id LEFT JOIN users u ON u.id=r.owner_id \
                 LEFT JOIN organizations o ON o.id=r.org_id \
                 WHERE a.release_id > {last_release} OR (a.release_id = {last_release} AND a.id > {last_id}) \
                 ORDER BY a.release_id,a.id LIMIT 512"
            ))).await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                let release_id: i64 = row.try_get("", "release_id")?;
                if last_release != release_id {
                    seen.clear();
                }
                last_release = release_id;
                last_id = row.try_get("", "id")?;
                let name: String = row.try_get("", "filename")?;
                let first = seen.insert(name.clone());
                if row.try_get::<Option<String>>("", "storage_key")?.is_some() {
                    continue;
                }
                let owner: String = row.try_get("", "namespace_owner")?;
                let repo: String = row.try_get("", "repo_name")?;
                let mut update = Query::update();
                update
                    .table(Alias::new(TABLE))
                    .value(Alias::new("storage_key"), format!("legacy/{owner}/{repo}"))
                    .and_where(Expr::col(Alias::new("id")).eq(last_id));
                if first {
                    update.value(
                        Alias::new("name_key"),
                        hex::encode(Sha256::digest(name.as_bytes())),
                    );
                }
                manager.exec_stmt(update).await?;
            }
        }
        if !manager.has_index(TABLE, INDEX).await? {
            manager
                .create_index(
                    Index::create()
                        .name(INDEX)
                        .table(Alias::new(TABLE))
                        .col(Alias::new("release_id"))
                        .col(Alias::new("name_key"))
                        .unique()
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        if manager.has_column(TABLE, "storage_key").await?
            && db
                .query_one_raw(Statement::from_string(
                    db.get_database_backend(),
                    "SELECT id FROM release_assets WHERE storage_key IS NOT NULL LIMIT 1",
                ))
                .await?
                .is_some()
        {
            return Err(DbErr::Custom(
                "release asset keys cannot be discarded safely; restore the pre-upgrade backup"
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
        for name in ["name_key", "storage_key"] {
            if manager.has_column(TABLE, name).await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(Alias::new(TABLE))
                            .drop_column(Alias::new(name))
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
    use sea_orm::Database;

    #[tokio::test]
    async fn freeze_personal_and_organization_paths_and_keep_legacy_duplicates() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        for sql in [
            "CREATE TABLE users(id INTEGER PRIMARY KEY, username TEXT)",
            "CREATE TABLE organizations(id INTEGER PRIMARY KEY, name TEXT)",
            "CREATE TABLE repositories(id INTEGER PRIMARY KEY, owner_id INTEGER, org_id INTEGER, name TEXT)",
            "CREATE TABLE releases(id INTEGER PRIMARY KEY, repo_id INTEGER)",
            "CREATE TABLE release_assets(id INTEGER PRIMARY KEY, release_id INTEGER, filename TEXT)",
            "INSERT INTO users VALUES (1,'alice')",
            "INSERT INTO organizations VALUES (2,'acme')",
            "INSERT INTO repositories VALUES (1,1,NULL,'one'),(2,1,2,'two')",
            "INSERT INTO releases VALUES (1,1),(2,2)",
            "INSERT INTO release_assets VALUES (1,1,'a'),(2,1,'a'),(3,2,'a')",
        ] { db.execute_unprepared(sql).await.unwrap(); }
        let manager = SchemaManager::new(&db);
        Migration.up(&manager).await.unwrap();
        db.execute_unprepared("UPDATE repositories SET name='moved'")
            .await
            .unwrap();
        Migration.up(&manager).await.unwrap();
        let rows = db
            .query_all_raw(Statement::from_string(
                db.get_database_backend(),
                "SELECT storage_key,name_key FROM release_assets ORDER BY id",
            ))
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
        for (row, key) in
            rows.iter()
                .zip(["legacy/alice/one", "legacy/alice/one", "legacy/acme/two"])
        {
            assert_eq!(row.try_get::<String>("", "storage_key").unwrap(), key);
        }
        assert_eq!(
            rows[1].try_get::<Option<String>>("", "name_key").unwrap(),
            None
        );
        assert!(db.execute_unprepared("UPDATE release_assets SET name_key=(SELECT name_key FROM release_assets WHERE id=1) WHERE id=2").await.is_err());
        assert!(Migration.down(&manager).await.is_err());
        db.execute_unprepared("DELETE FROM release_assets")
            .await
            .unwrap();
        Migration.down(&manager).await.unwrap();
        Migration.up(&manager).await.unwrap();
    }
}
