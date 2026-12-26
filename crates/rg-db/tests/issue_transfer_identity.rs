//! Exercise the upgrade from a pre-fix database. Only use a disposable backend.
use chrono::Utc;
use rg_db::entities::{issue, issue_transfer, project, project_item, repository};
use rg_db::migrations::{m20261225_000001_issue_transfer_identity::Migration, Migrator};
use rg_db::ops::{issue_ops, project_ops, repo_ops, user_ops};
use rg_db::sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ConnectionTrait, EntityTrait, Statement, TransactionTrait,
};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn historical_ownership_and_project_conflicts_survive_upgrade() {
    let url =
        std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| "sqlite::memory:".into());
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let n = Migrator::migrations()
        .iter()
        .position(|m| m.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(n as u32)).await.unwrap();
    let now = Utc::now();
    let u = user_ops::create_user(&db, "moves", "moves@example.invalid", "unused", "moves")
        .await
        .unwrap();
    let mut repos = Vec::new();
    for name in ["old", "new"] {
        repos.push(
            repo_ops::create(
                &db,
                repository::ActiveModel {
                    owner_id: Set(u.id),
                    name: Set(name.into()),
                    default_branch: Set("main".into()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id,
        );
    }
    let (a, b) = (repos[0], repos[1]);
    let model = |repo, number| issue::ActiveModel {
        repo_id: Set(repo),
        number: Set(number),
        title: Set("legacy".into()),
        state: Set("open".into()),
        author_id: Set(u.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    // Only return IDs here. The legacy issues table predates lock_reason.
    let moved_id = issue::Entity::insert(model(b, 2))
        .exec(&db)
        .await
        .unwrap()
        .last_insert_id;
    let other_id = issue::Entity::insert(model(a, 1))
        .exec(&db)
        .await
        .unwrap()
        .last_insert_id;
    for (number, id) in [(1, moved_id), (3, moved_id), (7, moved_id), (7, other_id)] {
        issue_transfer::ActiveModel {
            from_repo_id: Set(a),
            from_number: Set(number),
            to_repo_id: Set(b),
            to_number: Set(if id == moved_id { 2 } else { 9 }),
            issue_id: Set(id),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
    }
    let project_id = project::Entity::insert(project::ActiveModel {
        owner_id: Set(u.id),
        name: Set("legacy".into()),
        state: Set("closed".into()),
        version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .exec(&db)
    .await
    .unwrap()
    .last_insert_id;
    let link = |repo, kind: &str, note: &str| project_item::ActiveModel {
        project_id: Set(project_id),
        source_repo_id: Set(repo),
        object_id: Set(moved_id),
        object_type: Set(kind.into()),
        note: Set(Some(note.into())),
        status: Set("done".into()),
        version: Set(5),
        created_by: Set(u.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    // The legacy schema does not have later project item columns. Insert
    // without returning the current entity until all migrations have run.
    project_item::Entity::insert(link(b, "issue", "old"))
        .exec(&db)
        .await
        .unwrap();
    let last_id = project_item::Entity::insert(link(a, "issue", "edited"))
        .exec(&db)
        .await
        .unwrap()
        .last_insert_id;
    let pr_id = project_item::Entity::insert(link(a, "pr", "not an issue"))
        .exec(&db)
        .await
        .unwrap()
        .last_insert_id;
    Migrator::up(&db, None).await.unwrap();
    let manager = SchemaManager::new(&db);
    Migration.up(&manager).await.unwrap();
    assert!(issue_ops::find_by_repo_and_number(&db, a, 1)
        .await
        .unwrap_err()
        .is::<issue_ops::AmbiguousIssueNumber>());
    assert!(issue_ops::number_owner(&db, a, 7).await.is_err());
    assert_eq!(
        issue_ops::number_owner(&db, a, 3).await.unwrap(),
        Some(moved_id)
    );
    assert_eq!(issue_ops::next_number(&db, a).await.unwrap(), 8);
    assert_eq!(issue_ops::next_number(&db, b).await.unwrap(), 10);
    let items = project_ops::list_items_by_project(&db, project_id)
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|item| item.id == pr_id
        && item.object_type == "pr"
        && item.note.as_deref() == Some("not an issue")));
    let item = items.iter().find(|i| i.id == last_id).unwrap();
    assert_eq!(item.source_repo_id, b);
    assert_eq!(item.note.as_deref(), Some("edited"));
    assert_eq!(item.version, 6);
    assert!(project_ops::create_item(&db, link(a, "issue", "duplicate"))
        .await
        .is_err());
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT winner_id,note FROM project_item_transfer_conflicts ORDER BY item_id"
                .to_string(),
        ))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    for (row, note) in rows.iter().zip(["old", "edited"]) {
        assert_eq!(row.try_get_by_index::<i64>(0).unwrap(), last_id);
        assert_eq!(row.try_get_by_index::<String>(1).unwrap(), note);
    }
    // A retrying import must not take over the old URL, even for a gap.
    // Ordinary creates and imports use the same transactional reservation.
    assert!(issue_ops::create(&db, model(a, 3)).await.is_err());
    let tx = db.begin().await.unwrap();
    assert!(issue_ops::insert_claimed(&tx, model(a, 3)).await.is_err());
    tx.rollback().await.unwrap();
    assert!(issue_ops::find_by_repo_and_number(&db, a, 3)
        .await
        .unwrap()
        .is_none());
    assert!(Migration.down(&manager).await.is_err());
    repository::Entity::delete_by_id(a).exec(&db).await.unwrap();
    assert!(project_ops::find_item_by_id(&db, last_id)
        .await
        .unwrap()
        .is_some());
    assert_eq!(issue_ops::number_owner(&db, a, 3).await.unwrap(), None);
}
