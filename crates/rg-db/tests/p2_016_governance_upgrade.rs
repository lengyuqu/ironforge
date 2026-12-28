//! Exercise an additive upgrade with preexisting repository and issue data.

use chrono::Utc;
use rg_db::{
    entities::{issue, repository},
    migrations::Migrator,
    ops::{issue_ops, repo_ops, user_ops},
    sea_orm::{ActiveModelTrait, Set},
};
use sea_orm_migration::{MigratorTrait, SchemaManager};

#[tokio::test]
async fn additive_governance_migrations_preserve_previous_data() {
    let temporary = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            temporary.path().join("governance.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 10, 60, 4).await.unwrap();
    let previous = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == "m20261228_730001_repository_governance")
        .unwrap();
    Migrator::up(&db, Some(previous as u32)).await.unwrap();
    let manager = SchemaManager::new(&db);
    assert!(!manager.has_table("repository_features").await.unwrap());
    let owner = user_ops::create_user(
        &db,
        "governance-old",
        "old@example.invalid",
        "unused",
        "old",
    )
    .await
    .unwrap();
    let now = Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(owner.id),
            name: Set("before-governance".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let old = issue::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(1),
        title: Set("existing issue".into()),
        state: Set("open".into()),
        author_id: Set(owner.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    Migrator::up(&db, None).await.unwrap();
    Migrator::up(&db, None).await.unwrap();
    for table in [
        "organization_branch_rules",
        "repository_features",
        "fork_pr_edit_grants",
    ] {
        assert!(manager.has_table(table).await.unwrap(), "missing {table}");
    }
    assert_eq!(
        repo_ops::find_by_id(&db, repo.id)
            .await
            .unwrap()
            .unwrap()
            .name,
        repo.name
    );
    assert_eq!(
        issue_ops::find_by_repo_and_number(&db, repo.id, 1)
            .await
            .unwrap()
            .unwrap()
            .id,
        old.id
    );
}
