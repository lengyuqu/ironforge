//! Projects migration: fresh create, upgrade over existing data, explicit
//! rollback target, restart, and account/repository deletion semantics on the
//! configured backend (SQLite by default, or `IRONFORGE_TEST_DATABASE_URL`).
//!
//! ```text
//! IRONFORGE_TEST_DATABASE_URL=postgres://.../dedicated_db \
//!   cargo test -p rg-db --test projects_migration -- --ignored --nocapture
//! ```
//!
//! The rollback mutates the schema, so it requires a dedicated database and is
//! ignored by default. The target migration is located by name, never assumed
//! to be the newest one.

use chrono::Utc;
use rg_db::entities::{project, project_item, repository, user};
use rg_db::migrations::Migrator;
use rg_db::ops::{project_ops, repo_ops};
use rg_db::sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, QueryFilter,
    Statement,
};
use sea_orm::QuerySelect;
use sea_orm_migration::MigratorTrait;

const MIGRATION: &str = "m20261224_120001_create_projects";

fn dedicated_url() -> String {
    std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        let path = std::env::temp_dir().join(format!(
            "ironforge_projects_migration_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        format!("sqlite://{}?mode=rwc", path.display())
    })
}

async fn has_table(db: &rg_db::DatabaseConnection, table: &str) -> bool {
    let backend = db.get_database_backend();
    let sql = match backend {
        DatabaseBackend::Sqlite => {
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'projects'".to_string()
        }
        DatabaseBackend::Postgres => "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = current_schema() AND table_name = 'projects'"
            .to_string(),
        DatabaseBackend::MySql => "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = 'projects'"
            .to_string(),
        _ => panic!("unsupported database backend: {backend:?}"),
    };
    let rows = db
        .query_all_raw(Statement::from_string(backend, sql))
        .await
        .unwrap();
    let found = rows
        .iter()
        .filter_map(|row| row.try_get_by_index::<String>(0).ok())
        .any(|name| name.eq_ignore_ascii_case(table));
    if table == "projects" {
        return found;
    }
    let backend = db.get_database_backend();
    let sql = match backend {
        DatabaseBackend::Sqlite => {
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'project_items'"
                .to_string()
        }
        DatabaseBackend::Postgres => "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = current_schema() AND table_name = 'project_items'"
            .to_string(),
        DatabaseBackend::MySql => "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = 'project_items'"
            .to_string(),
        _ => unreachable!(),
    };
    db.query_all_raw(Statement::from_string(backend, sql))
        .await
        .unwrap()
        .iter()
        .filter_map(|row| row.try_get_by_index::<String>(0).ok())
        .any(|name| name.eq_ignore_ascii_case(table))
}

fn target_index() -> usize {
    Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == MIGRATION)
        .unwrap_or_else(|| panic!("{MIGRATION} is not registered in the migrator"))
}

async fn applied_names(db: &rg_db::DatabaseConnection) -> Vec<String> {
    Migrator::get_applied_migrations(db)
        .await
        .unwrap()
        .iter()
        .map(|migration| migration.name().to_string())
        .collect()
}

async fn seed_user(db: &rg_db::DatabaseConnection, username: &str) -> i64 {
    let now = Utc::now();
    let user = user::ActiveModel {
        username: Set(username.to_string()),
        email: Set(format!("{username}@example.test")),
        password_hash: Set("x".into()),
        display_name: Set(None),
        avatar_url: Set(None),
        bio: Set(None),
        is_admin: Set(false),
        is_active: Set(true),
        auth_provider: Set("local".into()),
        ldap_dn: Set(None),
        ldap_uid: Set(None),
        ldap_provider_id: Set(None),
        totp_secret: Set(None),
        mfa_enabled: Set(false),
        mfa_type: Set(None),
        backup_codes: Set(None),
        last_login_at: Set(None),
        login_attempts: Set(0),
        locked_until: Set(None),
        token_version: Set(1),
        kind: Set("human".into()),
        owner_user_id: Set(None),
        agent_description: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
        ..Default::default()
    };
    user::Entity::insert(user)
        .exec_with_returning(db)
        .await
        .unwrap()
        .id
}

async fn seed_repo(db: &rg_db::DatabaseConnection, owner_id: i64, name: &str) -> i64 {
    let now = Utc::now();
    let repo = repository::ActiveModel {
        owner_id: Set(owner_id),
        name: Set(name.to_string()),
        description: Set(None),
        is_private: Set(true),
        default_branch: Set("main".into()),
        fork_id: Set(None),
        stars_count: Set(0),
        forks_count: Set(0),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
        origin_repo_id: Set(None),
        is_template: Set(false),
        archived: Set(false),
        topics: Set(None),
        site: Set(None),
        license: Set(None),
        org_id: Set(None),
        ..Default::default()
    };
    repo_ops::create(db, repo).await.unwrap().id
}

#[tokio::test]
#[ignore = "mutates the schema; run against a dedicated database"]
async fn projects_migration_round_trip_and_delete_semantics() {
    let url = dedicated_url();
    let db = rg_db::connect_with_pool(&url, 20, 60, 4)
        .await
        .expect("connect");
    let index = target_index();

    // 1. Bring the database to just before this migration: an existing
    // deployment with real users and repositories.
    Migrator::up(&db, Some(index as u32))
        .await
        .expect("migrate to the state before projects");
    assert!(
        !has_table(&db, "projects").await && !has_table(&db, "project_items").await,
        "projects tables must not exist before the target migration"
    );
    let user_id = seed_user(&db, "proj_owner").await;
    let repo_id = seed_repo(&db, user_id, "proj-repo").await;
    let applied_before = applied_names(&db).await;
    assert!(!applied_before.iter().any(|name| name == MIGRATION));

    // 2. Upgrade: the pending target migration runs over existing data.
    Migrator::up(&db, Some(1))
        .await
        .expect("upgrade to projects");
    assert!(has_table(&db, "projects").await);
    assert!(has_table(&db, "project_items").await);
    let applied = applied_names(&db).await;
    assert!(applied.iter().any(|name| name == MIGRATION));
    assert_eq!(applied.len(), index + 1);
    // Existing rows survived.
    assert!(user::Entity::find_by_id(user_id)
        .one(&db)
        .await
        .unwrap()
        .is_some());
    assert!(repo_ops::find_by_id(&db, repo_id).await.unwrap().is_some());

    // 3. Use the new tables: create a project and an item.
    let now = Utc::now();
    let project_id = project::Entity::insert(project::ActiveModel {
        owner_id: Set(user_id),
        name: Set("migration-project".into()),
        description: Set(None),
        state: Set("open".into()),
        version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .exec(&db)
    .await
    .unwrap()
    .last_insert_id;
    // This step exercises the historical schema before later columns exist;
    // do not use a current model's returning query until all upgrades run.
    project_item::Entity::insert(project_item::ActiveModel {
        project_id: Set(project_id),
        source_repo_id: Set(repo_id),
        object_type: Set("issue".into()),
        object_id: Set(42),
        status: Set("todo".into()),
        note: Set(None),
        version: Set(1),
        created_by: Set(user_id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .exec(&db)
    .await
    .unwrap();

    // 4. Restart: close the pool and reconnect; rows remain.
    db.close().await.expect("close");
    let db = rg_db::connect_with_pool(&url, 20, 60, 4)
        .await
        .expect("reconnect");
    let project_name = project::Entity::find_by_id(project_id)
        .select_only()
        .column(project::Column::Name)
        .into_tuple::<String>()
        .one(&db)
        .await
        .unwrap();
    assert_eq!(project_name.as_deref(), Some("migration-project"));
    // Exercise the schema through the archive marker. Later cache and
    // retention migrations are intentionally forward-only.
    let archive_name = "m20261225_130000_project_item_archive";
    let archive_index = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == archive_name)
        .expect("archive migration registered");
    let remaining = archive_index + 1 - applied.len();
    Migrator::up(&db, Some(remaining as u32))
        .await
        .expect("upgrade through archive");
    assert_eq!(applied_names(&db).await.last().unwrap(), archive_name);
    let items = project_ops::list_items_by_project(&db, project_id)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].object_id, 42);
    assert!(!items[0].archived, "historical items default to unarchived");
    let item_id = items[0].id;
    let archived =
        project_ops::update_item_if_version(&db, item_id, 1, None, None, Some(true), Utc::now())
            .await
            .unwrap()
            .unwrap();
    assert!(archived.archived);
    assert_eq!(archived.version, 2);
    Migrator::down(&db, Some(1))
        .await
        .expect("roll back archive migration marker");
    assert!(
        project_ops::find_item_by_id(&db, item_id)
            .await
            .unwrap()
            .unwrap()
            .archived,
        "rollback must retain archive data"
    );
    Migrator::up(&db, Some(1))
        .await
        .expect("reapply archive migration");
    let retained = project_ops::find_item_by_id(&db, item_id)
        .await
        .unwrap()
        .unwrap();
    assert!(retained.archived);
    assert_eq!(retained.version, 2);

    // Replaying the schema operation must preserve the archived item.
    use sea_orm_migration::{MigrationTrait, SchemaManager};
    rg_db::migrations::m20261225_130000_project_item_archive::Migration
        .up(&SchemaManager::new(&db))
        .await
        .unwrap();

    // The unique constraint rejects a duplicate source object.
    let duplicate = project_ops::create_item(
        &db,
        project_item::ActiveModel {
            project_id: Set(project_id),
            source_repo_id: Set(repo_id),
            object_type: Set("issue".into()),
            object_id: Set(42),
            status: Set("todo".into()),
            note: Set(None),
            version: Set(1),
            created_by: Set(user_id),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await;
    assert!(
        duplicate.is_err(),
        "duplicate item must be rejected by the unique index"
    );

    // 5. Hard delete of a repository cascades its items, not blocked by the FK.
    let repo_item = project_ops::create_item(
        &db,
        project_item::ActiveModel {
            project_id: Set(project_id),
            source_repo_id: Set(repo_id),
            object_type: Set("pr".into()),
            object_id: Set(7),
            status: Set("todo".into()),
            note: Set(None),
            version: Set(1),
            created_by: Set(user_id),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    repository::Entity::delete_by_id(repo_id)
        .exec(&db)
        .await
        .expect("repository delete must not be blocked");
    assert!(
        project_ops::find_item_by_id(&db, repo_item.id)
            .await
            .unwrap()
            .is_none(),
        "repository delete cascades its project items"
    );
    assert_eq!(
        project_ops::list_items_by_project(&db, project_id)
            .await
            .unwrap()
            .len(),
        0
    );

    // 6. Hard delete of the account cascades projects and items.
    let repo2 = seed_repo(&db, user_id, "proj-repo-2").await;
    let item2 = project_ops::create_item(
        &db,
        project_item::ActiveModel {
            project_id: Set(project_id),
            source_repo_id: Set(repo2),
            object_type: Set("issue".into()),
            object_id: Set(99),
            status: Set("todo".into()),
            note: Set(None),
            version: Set(1),
            created_by: Set(user_id),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    user::Entity::delete_by_id(user_id)
        .exec(&db)
        .await
        .expect("account delete must not be blocked");
    assert!(project::Entity::find_by_id(project_id)
        .select_only()
        .column(project::Column::Id)
        .into_tuple::<i64>()
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(project_ops::find_item_by_id(&db, item2.id)
        .await
        .unwrap()
        .is_none());
    assert!(repository::Entity::find()
        .filter(repository::Column::OwnerId.eq(user_id))
        .all(&db)
        .await
        .unwrap()
        .is_empty());

    // 7. Explicit rollback of the target migration: compute how many rows to
    // roll back from its located index instead of assuming it is the latest.
    let total = applied_names(&db).await.len();
    let steps_to_target = total.saturating_sub(index + 1) + 1;
    Migrator::down(&db, Some(steps_to_target as u32))
        .await
        .expect("roll back through the projects migration");
    let after_down = applied_names(&db).await;
    assert!(
        !after_down.iter().any(|name| name == MIGRATION),
        "target migration must be rolled back"
    );
    assert!(!has_table(&db, "projects").await);
    assert!(!has_table(&db, "project_items").await);
    // Reapply after rollback.
    Migrator::up(&db, None).await.expect("reapply migrations");
    rg_db::run_migrations(&db)
        .await
        .expect("idempotent migrate");
    assert!(has_table(&db, "projects").await);
    assert!(has_table(&db, "project_items").await);
}
