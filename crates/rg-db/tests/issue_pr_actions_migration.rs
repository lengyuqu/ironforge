//! Exercise the P1 migration on a disposable database, located by name.
use rg_db::migrations::{m20261225_120001_issue_pr_actions::Migration, Migrator};
use rg_db::sea_orm::{ActiveModelTrait, ConnectionTrait, Set, Statement};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn upgrade_is_repeatable_and_keeps_existing_rows() {
    let url =
        std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| "sqlite::memory:".into());
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let position = Migrator::migrations()
        .iter()
        .position(|m| m.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(position as u32)).await.unwrap();
    let backend = db.get_database_backend();
    let user = rg_db::ops::user_ops::create_user(
        &db,
        "p1_action_test",
        "p1-action@example.invalid",
        "unused",
        "P1",
    )
    .await
    .unwrap();
    Migrator::up(&db, None).await.unwrap();
    let manager = SchemaManager::new(&db);
    assert!(manager.has_table("issue_close_metadata").await.unwrap());
    assert!(manager.has_table("pull_discussion_locks").await.unwrap());
    assert!(manager
        .has_column("issue_close_metadata", "closed_by")
        .await
        .unwrap());
    assert!(manager
        .has_column("issue_close_metadata", "closing_comment_id")
        .await
        .unwrap());
    Migration.up(&manager).await.unwrap();
    Migration.down(&manager).await.unwrap();
    let now = chrono::Utc::now();
    let repo = rg_db::ops::repo_ops::create(
        &db,
        rg_db::entities::repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("migration-test".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let issue = rg_db::entities::issue::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(1),
        title: Set("closed".into()),
        state: Set("closed".into()),
        author_id: Set(user.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    rg_db::entities::issue_close_metadata::ActiveModel {
        issue_id: Set(issue.id),
        reason: Set("completed".into()),
        duplicate_issue_id: Set(None),
        closed_by: Set(Some(user.id)),
        closing_comment_id: Set(None),
    }
    .insert(&db)
    .await
    .unwrap();
    assert!(Migration.down(&manager).await.is_err());
    let rows = db
        .query_all_raw(Statement::from_string(
            backend,
            "SELECT username FROM users WHERE username = 'p1_action_test'".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
}
