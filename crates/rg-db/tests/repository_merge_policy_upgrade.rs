//! Runs against SQLite or a fresh database from IRONFORGE_MERGE_POLICY_UPGRADE_URL.

use rg_db::entities::{repository, repository_merge_policy, user};
use rg_db::migrations::Migrator;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use sea_orm_migration::{MigratorTrait, SchemaManager};

#[tokio::test]
async fn merge_policy_migration_keeps_existing_repositories_and_persists_across_reconnects() {
    let temp = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_MERGE_POLICY_UPGRADE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            temp.path().join("upgrade.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 5, 30, 2).await.unwrap();
    let baseline = Migrator::migrations()
        .iter()
        .position(|m| m.name() == "m20261227_210001_repository_merge_policy")
        .unwrap();
    Migrator::up(&db, Some(baseline.try_into().unwrap()))
        .await
        .unwrap();
    assert!(!SchemaManager::new(&db)
        .has_table("repository_merge_policies")
        .await
        .unwrap());
    let now = chrono::Utc::now();
    let user = user::ActiveModel {
        username: Set("policy-upgrade-owner".to_string()),
        email: Set("upgrade-owner@example.invalid".to_string()),
        password_hash: Set(String::new()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let legacy = repository::ActiveModel {
        owner_id: Set(user.id),
        name: Set("legacy".to_string()),
        default_branch: Set("main".to_string()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();

    rg_db::run_migrations(&db).await.unwrap();
    assert_eq!(
        repository::Entity::find_by_id(legacy.id)
            .one(&db)
            .await
            .unwrap(),
        Some(legacy.clone())
    );
    assert!(repository_merge_policy::Entity::find_by_id(legacy.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    let policy = repository_merge_policy::ActiveModel {
        repo_id: Set(legacy.id),
        version: Set(1),
        default_merge_method: Set("squash".to_string()),
        allow_merge: Set(false),
        allow_squash: Set(true),
        allow_rebase: Set(true),
        delete_branch_on_merge: Set(true),
    }
    .insert(&db)
    .await
    .unwrap();

    db.close().await.unwrap();
    let db = rg_db::connect_with_pool(&url, 5, 30, 2).await.unwrap();
    rg_db::run_migrations(&db).await.unwrap();
    assert_eq!(
        repository_merge_policy::Entity::find_by_id(legacy.id)
            .one(&db)
            .await
            .unwrap(),
        Some(policy)
    );
}
