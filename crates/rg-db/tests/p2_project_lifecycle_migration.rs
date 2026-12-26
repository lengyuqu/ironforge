//! Upgrade and restart using an empty database dedicated to this test.

use chrono::Utc;
use rg_db::entities::{project, project_item, project_link, repository};
use rg_db::migrations::{m20261227_110001_project_lifecycle::Migration, Migrator};
use rg_db::ops::{org_ops, project_ops, repo_ops, user_ops};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
#[ignore = "requires an empty disposable database"]
async fn project_lifecycle_upgrade_and_restart() {
    let path = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            path.path().join("lifecycle.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 15, 60, 4).await.unwrap();
    let old_migrations = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == Migration.name())
        .expect("registered lifecycle migration");
    Migrator::up(&db, Some(old_migrations as u32))
        .await
        .unwrap();
    let manager = SchemaManager::new(&db);
    assert!(!manager.has_column("projects", "is_template").await.unwrap());
    assert!(!manager.has_column("projects", "deleted_at").await.unwrap());

    let user = user_ops::create_user(
        &db,
        "upgrade-owner",
        "upgrade@example.invalid",
        "unused",
        "Owner",
    )
    .await
    .unwrap();
    let org = org_ops::create_org(&db, "upgrade-org", None, None, user.id, "private")
        .await
        .unwrap();
    let team = org_ops::create_team(&db, org.id, "Planning", None, "read")
        .await
        .unwrap();
    let now = Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("upgrade-repo".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let project_id = project::Entity::insert(project::ActiveModel {
        owner_id: Set(user.id),
        organization_id: Set(Some(org.id)),
        name: Set("Before upgrade".into()),
        state: Set("closed".into()),
        version: Set(11),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .exec(&db)
    .await
    .unwrap()
    .last_insert_id;
    let item = project_item::ActiveModel {
        project_id: Set(project_id),
        source_repo_id: Set(repo.id),
        object_type: Set("issue".into()),
        object_id: Set(81),
        created_by: Set(user.id),
        status: Set("done".into()),
        note: Set(Some("Retained history".into())),
        version: Set(5),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();

    Migrator::up(&db, None).await.unwrap();
    Migration.up(&manager).await.unwrap();
    assert!(Migration.down(&manager).await.is_err());
    let row = project_ops::find_project_by_id(&db, project_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.state.as_str(), row.version), ("closed", 11));
    assert!(!row.is_template && row.deleted_at.is_none());
    let repo_link = project_link::ActiveModel {
        project_id: Set(project_id),
        repository_id: Set(Some(repo.id)),
        team_id: Set(None),
        ..Default::default()
    };
    repo_link.clone().insert(&db).await.unwrap();
    assert!(repo_link.insert(&db).await.unwrap_err().sql_err().is_some());
    let team_link = project_link::ActiveModel {
        project_id: Set(project_id),
        repository_id: Set(None),
        team_id: Set(Some(team.id)),
        ..Default::default()
    };
    team_link.clone().insert(&db).await.unwrap();
    assert!(team_link.insert(&db).await.unwrap_err().sql_err().is_some());
    let mut lifecycle: project::ActiveModel = row.into();
    lifecycle.deleted_at = Set(Some(Utc::now()));
    lifecycle.is_template = Set(true);
    lifecycle.update(&db).await.unwrap();

    db.close().await.unwrap();
    let restarted = rg_db::connect_with_pool(&url, 15, 60, 4).await.unwrap();
    Migrator::up(&restarted, None).await.unwrap();
    assert!(project_ops::find_project_by_id(&restarted, project_id)
        .await
        .unwrap()
        .is_none());
    let retained = project::Entity::find_by_id(project_id)
        .one(&restarted)
        .await
        .unwrap()
        .unwrap();
    assert!(retained.is_template && retained.deleted_at.is_some());
    assert_eq!(
        project_link::Entity::find()
            .all(&restarted)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        project_item::Entity::find_by_id(item.id)
            .one(&restarted)
            .await
            .unwrap()
            .unwrap(),
        item
    );
    org_ops::delete_team(&restarted, team.id).await.unwrap();
    assert_eq!(
        project_link::Entity::find()
            .all(&restarted)
            .await
            .unwrap()
            .len(),
        1
    );
}
