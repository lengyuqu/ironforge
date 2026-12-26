//! Upgrade from the previous schema with a real row and a reserved number.
use rg_db::migrations::{m20261227_410001_issue_lifecycle::Migration, Migrator};
use rg_db::sea_orm::{ActiveModelTrait, ConnectionTrait, Set, Statement};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn upgrade_keeps_existing_issue_number_and_null_type() {
    let url =
        std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| "sqlite::memory:".into());
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let position = Migrator::migrations()
        .iter()
        .position(|m| m.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(position as u32)).await.unwrap();
    let manager = SchemaManager::new(&db);
    assert!(!manager.has_column("issues", "issue_type").await.unwrap());
    let user = rg_db::ops::user_ops::create_user(
        &db,
        "issue_migration",
        "issue-migration@example.invalid",
        "unused",
        "Migration",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = rg_db::ops::repo_ops::create(
        &db,
        rg_db::entities::repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("issue-migration".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let backend = db.get_database_backend();
    let sql = rg_db::prepare_sql(backend,
        "INSERT INTO issues (repo_id, number, title, state, author_id) VALUES (?, 7, 'existing', 'open', ?)",
    );
    db.execute_raw(Statement::from_sql_and_values(
        backend,
        &sql,
        [repo.id.into(), user.id.into()],
    ))
    .await
    .unwrap();
    assert!(rg_db::ops::issue_ops::find_coordinate(&db, repo.id, 7)
        .await
        .is_err());
    Migrator::up(&db, None).await.unwrap();
    Migration.up(&manager).await.unwrap();
    let row = rg_db::ops::issue_ops::find_coordinate(&db, repo.id, 7)
        .await
        .unwrap()
        .unwrap();
    assert!(row.issue_type.is_none());
    let id = row.id;
    assert_eq!(
        rg_db::ops::issue_ops::next_number(&db, repo.id)
            .await
            .unwrap(),
        8
    );
    let mut active: rg_db::entities::issue::ActiveModel = row.into();
    active.issue_type = Set(Some("bug".into()));
    active.update(&db).await.unwrap();
    assert!(Migration.down(&manager).await.is_err());
    let row = rg_db::ops::issue_ops::find_coordinate(&db, repo.id, 7)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, id);
    assert_eq!(row.issue_type.as_deref(), Some("bug"));
}
