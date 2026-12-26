//! Upgrade and restore checks for an empty, dedicated test database.

use chrono::{NaiveDate, Utc};
use rg_db::entities::{
    project, project_draft, project_field, project_item, project_item_planning, project_iteration,
    project_member_role, repository,
};
use rg_db::migrations::{self, Migrator};
use rg_db::ops::{org_ops, project_ops, repo_ops, user_ops};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sea_orm_migration::{MigrationTrait, MigratorTrait, SchemaManager};
use serde_json::json;

const FIRST: &str = "m20261226_120001_organization_projects";

fn before_first() -> u32 {
    Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == FIRST)
        .expect("organization revision registered") as u32
}

async fn seed(db: &rg_db::DatabaseConnection) -> (i64, i64, i64, i64) {
    Migrator::up(db, Some(before_first())).await.unwrap();
    let owner = user_ops::create_user(
        db,
        "org_migration_owner",
        "owner@example.invalid",
        "unused",
        "Owner",
    )
    .await
    .unwrap();
    let org = org_ops::create_org(db, "migration-org", None, None, owner.id, "private")
        .await
        .unwrap();
    let now = Utc::now();
    let repo = repo_ops::create(
        db,
        repository::ActiveModel {
            owner_id: Set(owner.id),
            name: Set("old-private".into()),
            default_branch: Set("main".into()),
            is_private: Set(true),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let project = project::Entity::insert(project::ActiveModel {
        owner_id: Set(owner.id),
        name: Set("Old plan".into()),
        state: Set("open".into()),
        version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .exec(db)
    .await
    .unwrap()
    .last_insert_id;
    let item = project_item::Entity::insert(project_item::ActiveModel {
        project_id: Set(project),
        source_repo_id: Set(repo.id),
        object_type: Set("issue".into()),
        object_id: Set(91),
        status: Set("done".into()),
        note: Set(Some("personal-only".into())),
        archived: Set(true),
        version: Set(4),
        created_by: Set(owner.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .exec(db)
    .await
    .unwrap()
    .last_insert_id;
    (owner.id, org.id, project, item)
}

#[tokio::test]
#[ignore = "requires an empty disposable database, or an explicitly restored fixture"]
async fn organization_planning_and_draft_migrations() {
    let fallback = tempfile::tempdir().unwrap();
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            fallback.path().join("projects.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 15, 60, 4).await.unwrap();
    let phase = std::env::var("IFG_P2_ORG_MIGRATION_PHASE").unwrap_or_default();
    if phase == "restore" {
        let manager = SchemaManager::new(&db);
        assert!(!manager
            .has_column("projects", "organization_id")
            .await
            .unwrap());
        assert!(!manager.has_table("project_drafts").await.unwrap());
        let items = project_item::Entity::find().all(&db).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].note.as_deref(), Some("personal-only"));
        assert!(items[0].archived);
        return;
    }
    let (owner, org, personal, personal_item) = seed(&db).await;
    if phase == "prepare" {
        return;
    }
    Migrator::up(&db, None).await.unwrap();
    let manager = SchemaManager::new(&db);
    let migrations: [&dyn MigrationTrait; 3] = [
        &migrations::m20261226_120001_organization_projects::Migration,
        &migrations::m20261226_120002_project_planning::Migration,
        &migrations::m20261226_120003_project_drafts::Migration,
    ];
    for migration in migrations {
        migration.up(&manager).await.unwrap();
        assert!(migration.down(&manager).await.is_err());
    }
    let personal_row = project_ops::find_project_by_id(&db, personal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(personal_row.organization_id, None);
    let personal_row = project_ops::find_item_by_id(&db, personal_item)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(personal_row.note.as_deref(), Some("personal-only"));
    assert_eq!(personal_row.version, 4);

    let now = Utc::now();
    let org_project = project::ActiveModel {
        owner_id: Set(owner),
        organization_id: Set(Some(org)),
        name: Set("Shared".into()),
        state: Set("open".into()),
        version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap()
    .id;
    let membership = org_ops::find_org_member(&db, org, owner)
        .await
        .unwrap()
        .unwrap();
    project_member_role::ActiveModel {
        project_id: Set(org_project),
        membership_id: Set(membership.id),
        role: Set("manager".into()),
    }
    .insert(&db)
    .await
    .unwrap();
    project_field::ActiveModel {
        project_id: Set(org_project),
        key: Set("stage".into()),
        name: Set("Stage".into()),
        kind: Set("single_select".into()),
        options: Set(json!(["ready", "done"])),
    }
    .insert(&db)
    .await
    .unwrap();
    let date = NaiveDate::from_ymd_opt(2100, 1, 1).unwrap();
    let iteration_id = project_iteration::ActiveModel {
        project_id: Set(org_project),
        name: Set("Window".into()),
        start_date: Set(date),
        end_date: Set(date),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap()
    .id;
    let new_item = project_item::ActiveModel {
        project_id: Set(org_project),
        source_repo_id: Set(personal_row.source_repo_id),
        object_type: Set("issue".into()),
        object_id: Set(92),
        status: Set("todo".into()),
        archived: Set(false),
        version: Set(1),
        created_by: Set(owner),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap()
    .id;
    project_item_planning::ActiveModel {
        item_id: Set(new_item),
        project_id: Set(org_project),
        iteration_id: Set(Some(iteration_id)),
        field_values: Set(json!({"stage": "ready"})),
    }
    .insert(&db)
    .await
    .unwrap();
    let draft_id = project_draft::ActiveModel {
        project_id: Set(org_project),
        title: Set("Needs a repository".into()),
        status: Set("todo".into()),
        archived: Set(false),
        field_values: Set(json!({"stage":"done"})),
        iteration_id: Set(Some(iteration_id)),
        version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap()
    .id;

    db.close().await.unwrap();
    let db = rg_db::connect_with_pool(&url, 15, 60, 4).await.unwrap();
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(
        project_draft::Entity::find_by_id(draft_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .field_values["stage"],
        "done"
    );
    assert_eq!(
        project_item_planning::Entity::find_by_id(new_item)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .iteration_id,
        Some(iteration_id)
    );
    org_ops::delete_org(&db, org).await.unwrap();
    assert!(project::Entity::find_by_id(org_project)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(
        project_member_role::Entity::find_by_id((org_project, membership.id))
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert!(project_item_planning::Entity::find_by_id(new_item)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(project_draft::Entity::find_by_id(draft_id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(project_iteration::Entity::find()
        .filter(project_iteration::Column::ProjectId.eq(org_project))
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(
        project_field::Entity::find_by_id((org_project, "stage".to_owned()))
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert!(project::Entity::find_by_id(personal)
        .one(&db)
        .await
        .unwrap()
        .is_some());
}
