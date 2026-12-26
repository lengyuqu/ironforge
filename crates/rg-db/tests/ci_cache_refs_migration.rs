//! Run only against an isolated disposable database.
use rg_db::migrations::{m20261225_180001_create_ci_cache_refs::Migration, Migrator};
use rg_db::ops::{ci_retention_ops, repo_ops, user_ops};
use rg_db::sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use rg_db::{entities::repository, sea_orm::ActiveValue::Set};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn upgrade_preserves_unknown_refs_and_records_case_sensitive_sharing() {
    let temp = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            temp.path().join("test.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let before = Migrator::migrations()
        .iter()
        .position(|m| m.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(before as u32)).await.unwrap();
    let user = user_ops::create_user(
        &db,
        "cachetest",
        "cachetest@example.invalid",
        "unused",
        "cachetest",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("repo".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let old = ci_retention_ops::upsert_cache_entry(&db, repo.id, "old", "/old", 10, 7)
        .await
        .unwrap();
    Migrator::up(&db, None).await.unwrap();
    Migration.up(&SchemaManager::new(&db)).await.unwrap();
    assert!(ci_retention_ops::cache_refs(&db, old.id)
        .await
        .unwrap()
        .is_empty());
    ci_retention_ops::observe_cache_ref(&db, old.id, "refs/heads/main", false)
        .await
        .unwrap();
    assert!(ci_retention_ops::cache_refs(&db, old.id)
        .await
        .unwrap()
        .is_empty());
    let new = ci_retention_ops::upsert_cache_entry(&db, repo.id, "new", "/new", 10, 7)
        .await
        .unwrap();
    ci_retention_ops::observe_cache_ref(&db, new.id, "refs/heads/main", true)
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for name in ["refs/heads/Main", "refs/tags/main"] {
        let db = db.clone();
        tasks.push(tokio::spawn(async move {
            let _guard = ci_retention_ops::lock_cache_key(repo.id, "new").await;
            ci_retention_ops::observe_cache_ref(&db, new.id, name, false)
                .await
                .unwrap();
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let mut refs = ci_retention_ops::cache_refs(&db, new.id).await.unwrap();
    refs.sort();
    assert_eq!(
        refs,
        vec!["refs/heads/Main", "refs/heads/main", "refs/tags/main"]
    );
    let disposable =
        ci_retention_ops::upsert_cache_entry(&db, repo.id, "disposable", "/disposable", 1, 7)
            .await
            .unwrap();
    ci_retention_ops::observe_cache_ref(&db, disposable.id, "refs/heads/main", true)
        .await
        .unwrap();
    ci_retention_ops::delete_cache_entry(&db, disposable.id)
        .await
        .unwrap();
    assert!(rg_db::entities::ci_cache_entry_ref::Entity::find()
        .filter(rg_db::entities::ci_cache_entry_ref::Column::CacheId.eq(disposable.id))
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(Migration.down(&SchemaManager::new(&db)).await.is_err());
    if std::env::var_os("IRONFORGE_TEST_DATABASE_URL").is_none() {
        db.execute_unprepared("PRAGMA wal_checkpoint(TRUNCATE)")
            .await
            .unwrap();
    }
    db.close().await.unwrap();
    if std::env::var_os("IRONFORGE_TEST_DATABASE_URL").is_none() {
        let restored_path = temp.path().join("restored.db");
        std::fs::copy(temp.path().join("test.db"), &restored_path).unwrap();
        let restored_url = format!("sqlite://{}?mode=rwc", restored_path.display());
        let restored = rg_db::connect_with_pool(&restored_url, 5, 60, 1)
            .await
            .unwrap();
        assert_eq!(
            ci_retention_ops::cache_refs(&restored, new.id)
                .await
                .unwrap()
                .len(),
            3
        );
        restored.close().await.unwrap();
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "restart_reads_provenance_as_unknown",
        ])
        .env("IRONFORGE_TEST_DATABASE_URL", &url)
        .env("P1_CACHE_ID", new.id.to_string())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "fresh process did not fail closed on pre-restart provenance"
    );
    let restarted = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    assert_eq!(
        ci_retention_ops::cache_refs(&restarted, new.id)
            .await
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
#[ignore = "subprocess of the migration restart test"]
async fn restart_reads_provenance_as_unknown() {
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap();
    let id: i64 = std::env::var("P1_CACHE_ID").unwrap().parse().unwrap();
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    assert!(ci_retention_ops::cache_refs(&db, id)
        .await
        .unwrap()
        .is_empty());
}
