//! Upgrade existing personal and organization projects in a disposable database.

use chrono::Utc;
use rg_db::entities::project;
use rg_db::migrations::{m20261227_510001_project_presentation::Migration, Migrator};
use rg_db::ops::{org_ops, user_ops};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
#[ignore = "requires an empty disposable database"]
async fn presentation_upgrade_preserves_role_only_access_and_survives_restart() {
    let directory = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            directory.path().join("upgrade.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 15, 60, 4).await.unwrap();
    let old_migrations = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == Migration.name())
        .expect("registered project presentation migration");
    Migrator::up(&db, Some(old_migrations as u32))
        .await
        .unwrap();
    let manager = SchemaManager::new(&db);
    assert!(!manager.has_column("projects", "readme").await.unwrap());
    assert!(!manager.has_column("projects", "visibility").await.unwrap());

    let owner = user_ops::create_user(
        &db,
        "project-upgrade",
        "upgrade@example.invalid",
        "unused",
        "Upgrade",
    )
    .await
    .unwrap();
    let organization =
        org_ops::create_org(&db, "project-upgrade-org", None, None, owner.id, "private")
            .await
            .unwrap();
    let mut ids = Vec::new();
    for organization in [None, Some(organization.id)] {
        let now = Utc::now();
        let project = project::Entity::insert(project::ActiveModel {
            owner_id: Set(owner.id),
            organization_id: Set(organization),
            name: Set("Existing project".into()),
            description: Set(Some("Retained".into())),
            state: Set("closed".into()),
            version: Set(7),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        })
        .exec(&db)
        .await
        .unwrap();
        ids.push(project.last_insert_id);
    }

    Migrator::up(&db, None).await.unwrap();
    Migration.up(&manager).await.unwrap();
    assert!(Migration.down(&manager).await.is_err());
    for id in &ids {
        let row = project::Entity::find_by_id(*id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.visibility, "private");
        assert!(row.readme.is_none());
        assert_eq!(row.description.as_deref(), Some("Retained"));
        assert_eq!((row.state.as_str(), row.version), ("closed", 7));
    }
    let mut organization_project: project::ActiveModel = project::Entity::find_by_id(ids[1])
        .one(&db)
        .await
        .unwrap()
        .unwrap()
        .into();
    organization_project.readme = Set(Some("# Release\n\nKeep details".into()));
    organization_project.visibility = Set("organization".into());
    organization_project.update(&db).await.unwrap();

    db.close().await.unwrap();
    let restarted = rg_db::connect_with_pool(&url, 15, 60, 4).await.unwrap();
    Migrator::up(&restarted, None).await.unwrap();
    let row = project::Entity::find_by_id(ids[1])
        .one(&restarted)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.visibility, "organization");
    assert_eq!(row.readme.as_deref(), Some("# Release\n\nKeep details"));
    let personal = project::Entity::find_by_id(ids[0])
        .one(&restarted)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(personal.visibility, "private");
}
