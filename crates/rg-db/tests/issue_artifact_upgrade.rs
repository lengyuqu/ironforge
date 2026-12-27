//! Upgrade a disposable baseline database with an existing issue.
use chrono::Utc;
use rg_db::entities::{issue, repository};
use rg_db::migrations::Migrator;
use rg_db::ops::{issue_ops, repo_ops, user_ops};
use rg_db::sea_orm::{ActiveModelTrait, Set, TransactionTrait};
use sea_orm_migration::{MigratorTrait, SchemaManager};

#[tokio::test]
async fn existing_issue_survives_additive_upgrade_and_reconnect() {
    let local = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            local.path().join("artifacts.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let before = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == "m20261227_520001_issue_artifacts")
        .expect("artifact migration registered");
    Migrator::up(&db, Some(before as u32)).await.unwrap();
    let manager = SchemaManager::new(&db);
    assert!(!manager.has_table("issue_artifacts").await.unwrap());

    let now = Utc::now();
    let user = user_ops::create_user(
        &db,
        "artifact_upgrade",
        "artifact_upgrade@example.invalid",
        "unused",
        "artifact_upgrade",
    )
    .await
    .unwrap();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("before-upgrade".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let issue = issue::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(3),
        title: Set("Pre-existing issue".into()),
        body: Set(Some("Original issue body".into())),
        state: Set("open".into()),
        author_id: Set(user.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let tx = db.begin().await.unwrap();
    issue_ops::claim_number(&tx, &issue).await.unwrap();
    tx.commit().await.unwrap();

    Migrator::up(&db, None).await.unwrap();
    assert!(manager.has_table("issue_artifacts").await.unwrap());
    assert!(manager.has_table("issue_artifact_versions").await.unwrap());
    db.close().await.unwrap();

    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    Migrator::up(&db, None).await.unwrap();
    let reloaded = issue_ops::find_by_repo_and_number(&db, repo.id, 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded, issue);
}
