//! Disposable backend only. Exercises retention generation through old delete paths.
use rg_db::entities::{repo_event, repository};
use rg_db::migrations::{m20261225_190001_repo_event_retention_generation::Migration, Migrator};
use rg_db::ops::{repo_event_ops, repo_ops, user_ops};
use rg_db::sea_orm::{ActiveValue::Set, ConnectionTrait, EntityTrait, TransactionTrait};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn generation_survives_upgrade_rollback_restart_and_concurrent_deletes() {
    let temp = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            temp.path().join("test.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 5, 60, 5).await.unwrap();
    let before = Migrator::migrations()
        .iter()
        .position(|m| m.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(before as u32)).await.unwrap();
    let user = user_ops::create_user(
        &db,
        "eventtest",
        "eventtest@example.invalid",
        "unused",
        "eventtest",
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
    let other_repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("other".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let one = repo_event_ops::append(&db, repo.id, "push", None)
        .await
        .unwrap();
    let two = repo_event_ops::append(&db, repo.id, "push", None)
        .await
        .unwrap();
    Migrator::up(&db, None).await.unwrap();
    Migration.up(&SchemaManager::new(&db)).await.unwrap();
    assert_eq!(
        repo_event_ops::retention_generation(&db, repo.id)
            .await
            .unwrap(),
        0
    );
    let txn = db.begin().await.unwrap();
    repo_event::Entity::delete_by_id(one)
        .exec(&txn)
        .await
        .unwrap();
    txn.rollback().await.unwrap();
    assert_eq!(
        repo_event_ops::retention_generation(&db, repo.id)
            .await
            .unwrap(),
        0
    );
    let db1 = db.clone();
    let db2 = db.clone();
    let (a, b) = tokio::join!(
        repo_event::Entity::delete_by_id(one).exec(&db1),
        repo_event::Entity::delete_by_id(two).exec(&db2)
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(
        repo_event_ops::retention_generation(&db, repo.id)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        repo_event_ops::retention_state(&db, repo.id).await.unwrap(),
        (2, one.max(two))
    );
    assert_eq!(
        repo_event_ops::retention_generation(&db, other_repo.id)
            .await
            .unwrap(),
        0
    );
    // The second transaction must not allocate its cursor until the first
    // transaction commits; otherwise an observer can skip a late commit.
    let first = db.begin().await.unwrap();
    repo_event_ops::lock_event_stream(&first, repo.id)
        .await
        .unwrap();
    let first_id = repo_event_ops::append(&first, repo.id, "push", None)
        .await
        .unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let other_db = db.clone();
    let repo_id = repo.id;
    let second = tokio::spawn(async move {
        let txn = other_db.begin().await.unwrap();
        started_tx.send(()).unwrap();
        repo_event_ops::lock_event_stream(&txn, repo_id)
            .await
            .unwrap();
        let id = repo_event_ops::append(&txn, repo_id, "push", None)
            .await
            .unwrap();
        txn.commit().await.unwrap();
        id
    });
    started_rx.await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !second.is_finished(),
        "a later event overtook the open transaction"
    );
    first.commit().await.unwrap();
    let second_id = second.await.unwrap();
    assert!(first_id < second_id);
    assert!(Migration.down(&SchemaManager::new(&db)).await.is_err());
    if std::env::var_os("IRONFORGE_TEST_DATABASE_URL").is_none() {
        db.execute_unprepared("PRAGMA wal_checkpoint(TRUNCATE)")
            .await
            .unwrap();
    }
    db.close().await.unwrap();
    if std::env::var_os("IRONFORGE_TEST_DATABASE_URL").is_none() {
        let restored = temp.path().join("restored.db");
        std::fs::copy(temp.path().join("test.db"), &restored).unwrap();
        let db = rg_db::connect_with_pool(
            &format!("sqlite://{}?mode=rwc", restored.display()),
            5,
            60,
            1,
        )
        .await
        .unwrap();
        assert_eq!(
            repo_event_ops::retention_generation(&db, repo.id)
                .await
                .unwrap(),
            2
        );
        let restored_event = repo_event_ops::append(&db, repo.id, "push", None)
            .await
            .unwrap();
        repo_event::Entity::delete_by_id(restored_event)
            .exec(&db)
            .await
            .unwrap();
        assert_eq!(
            repo_event_ops::retention_generation(&db, repo.id)
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            repo_event_ops::retention_state(&db, repo.id).await.unwrap(),
            (3, restored_event)
        );
        db.close().await.unwrap();
    }
    let reopened = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    assert_eq!(
        repo_event_ops::retention_generation(&reopened, repo.id)
            .await
            .unwrap(),
        2
    );
    let after_restart = repo_event_ops::append(&reopened, repo.id, "push", None)
        .await
        .unwrap();
    repo_event::Entity::delete_by_id(after_restart)
        .exec(&reopened)
        .await
        .unwrap();
    assert_eq!(
        repo_event_ops::retention_generation(&reopened, repo.id)
            .await
            .unwrap(),
        3
    );
}
