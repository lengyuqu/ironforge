//! Run once per disposable SQLite, PostgreSQL or MySQL database.
use rg_db::entities::{issue, repository, write_receipt};
use rg_db::migrations::{m20261226_160001_issue_pr_recovery::Migration, Migrator};
use rg_db::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set, Statement};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn upgrade_reconnect_and_reject_concurrent_duplicate_receipt() {
    let tmp = tempfile::tempdir().unwrap();
    let url = std::env::var("RECOVERY_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            tmp.path().join("recovery.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let position = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(position as u32)).await.unwrap();
    let user = rg_db::ops::user_ops::create_user(
        &db,
        "recovery-test",
        "recovery@example.invalid",
        "unused",
        "Recovery",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = rg_db::ops::repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("legacy".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let old_issue = format!(
        "INSERT INTO issues (repo_id, number, title, state, author_id, created_at, updated_at) VALUES ({}, 1, 'legacy', 'open', {}, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        repo.id, user.id,
    );
    db.execute_raw(Statement::from_string(db.get_database_backend(), old_issue))
        .await
        .unwrap();
    Migrator::up(&db, None).await.unwrap();
    let manager = SchemaManager::new(&db);
    Migration.up(&manager).await.unwrap();
    Migration.down(&manager).await.unwrap();
    let issue = rg_db::ops::issue_ops::find_by_repo_and_number(&db, repo.id, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(issue.title, "legacy");
    assert!(issue.lock_reason.is_none());
    let write = write_receipt::ActiveModel {
        repo_id: Set(repo.id),
        actor_id: Set(user.id),
        operation: Set("issue-create".into()),
        operation_id: Set("dca0ac3518884f0e8100ee26613ed617".into()),
        fingerprint: Set("1".repeat(64)),
        object_id: Set(issue.id),
        object_number: Set(issue.number),
        ..Default::default()
    };
    let (first, second) = tokio::join!(write.clone().insert(&db), write.insert(&db));
    let receipt = match (first, second) {
        (Ok(row), Err(_)) | (Err(_), Ok(row)) => row,
        results => panic!("expected exactly one durable receipt, got {results:?}"),
    };
    assert!(Migration.down(&manager).await.is_err());
    db.close().await.unwrap();

    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    Migrator::up(&db, None).await.unwrap();
    let stored = write_receipt::Entity::find_by_id(receipt.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored, receipt);
    assert_eq!(
        issue::Entity::find_by_id(stored.object_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .title,
        "legacy"
    );
}
