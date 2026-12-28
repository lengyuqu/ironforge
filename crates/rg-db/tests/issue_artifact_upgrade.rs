//! Upgrade a disposable baseline database with an existing issue and artifact.
use chrono::Utc;
use rg_db::entities::{issue, issue_artifact, issue_artifact_version, repository};
use rg_db::migrations::{m20261228_610001_issue_artifact_lifecycle, Migrator};
use rg_db::ops::{issue_ops, repo_ops, user_ops};
use rg_db::sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set, TransactionTrait};
use sea_orm_migration::{MigrationTrait, MigratorTrait, SchemaManager};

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

    Migrator::up(&db, Some(1)).await.unwrap();
    assert!(!manager
        .has_column("issue_artifacts", "deleted")
        .await
        .unwrap());
    db.execute_unprepared(&format!(
        "INSERT INTO issue_artifacts (id, issue_id, kind, title, version, created_at, updated_at) VALUES (701, {}, 'markdown', 'Old plan', 1, '2026-12-28 12:00:00', '2026-12-28 12:00:00')",
        issue.id,
    ))
    .await
    .unwrap();
    db.execute_unprepared(
        "INSERT INTO issue_artifact_versions (artifact_id, version, title, body, updated_at) VALUES (701, 1, 'Old plan', '# Original', '2026-12-28 12:00:00')",
    )
    .await
    .unwrap();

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
    let metadata = issue_artifact::Entity::find_by_id(701)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(metadata.issue_id, issue.id);
    assert_eq!(metadata.title, "Old plan");
    assert_eq!(metadata.version, 1);
    assert!(!metadata.deleted);
    let version = issue_artifact_version::Entity::find_by_id((701, 1))
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(version.body.as_deref(), Some("# Original"));
    assert!(version.operation.is_none());
    assert!(version.restored_from_version.is_none());
    let down = m20261228_610001_issue_artifact_lifecycle::Migration
        .down(&SchemaManager::new(&db))
        .await
        .unwrap_err();
    assert!(down.to_string().contains("restore the pre-upgrade backup"));
    assert_eq!(
        issue_artifact_version::Entity::find_by_id((701, 1))
            .one(&db)
            .await
            .unwrap(),
        Some(version)
    );
}
