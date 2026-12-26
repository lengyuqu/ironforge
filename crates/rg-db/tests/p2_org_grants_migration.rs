//! Forward migration and persistence against a disposable database.

use chrono::{TimeDelta, Utc};
use rg_db::{
    entities::{
        access_token, organization_grant as grant, organization_grant_event as event,
        organization_grant_request as request, organization_grant_session as session,
    },
    migrations::{m20261226_140001_create_organization_grants::Migration, Migrator},
    ops::{org_ops, user_ops},
};
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, QueryFilter, Set,
};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

fn sqlite_url(path: &std::path::Path) -> String {
    format!("sqlite://{}?mode=rwc", path.display())
}

const TABLES: &[&str] = &[
    "organization_grants",
    "organization_grant_requests",
    "organization_grant_events",
    "organization_grant_sessions",
];

async fn open(url: &str) -> DatabaseConnection {
    rg_db::connect_with_pool(url, 5, 60, 1).await.unwrap()
}

#[tokio::test]
async fn fresh_database_has_all_grant_tables() {
    let temp = tempfile::TempDir::new().unwrap();
    let url = std::env::var("ORG_GRANTS_TEST_FRESH_DATABASE_URL")
        .unwrap_or_else(|_| sqlite_url(&temp.path().join("fresh.db")));
    let db = open(&url).await;
    rg_db::run_migrations(&db).await.unwrap();
    let schema = SchemaManager::new(&db);
    for name in TABLES {
        assert!(schema.has_table(*name).await.unwrap(), "{name}");
    }
}

#[tokio::test]
async fn upgrade_restart_concurrent_version_and_delete_cleanup() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("test.db");
    let test_url = std::env::var("ORG_GRANTS_TEST_DATABASE_URL").ok();
    let url = test_url.clone().unwrap_or_else(|| sqlite_url(&path));
    let db = open(&url).await;
    let before = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(before as u32)).await.unwrap();
    assert!(!SchemaManager::new(&db)
        .has_table("organization_grants")
        .await
        .unwrap());

    let owner = user_ops::create_user(&db, "owner", "owner@p2.invalid", "unused", "owner")
        .await
        .unwrap();
    let subject = user_ops::create_user(&db, "member", "member@p2.invalid", "unused", "member")
        .await
        .unwrap();
    let org = org_ops::create_org(&db, "private", None, None, owner.id, "private")
        .await
        .unwrap();
    let member = org_ops::add_org_member(&db, org.id, subject.id, "member")
        .await
        .unwrap();
    let now = Utc::now();
    let pat = access_token::ActiveModel {
        user_id: Set(subject.id),
        name: Set("existing".into()),
        token_hash: Set("a".repeat(64)),
        scopes: Set("repo:read".into()),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    if test_url.is_none() {
        db.execute_unprepared("PRAGMA wal_checkpoint(TRUNCATE)")
            .await
            .unwrap();
        std::fs::copy(&path, temp.path().join("backup.db")).unwrap();
    }
    Migrator::up(&db, None).await.unwrap();
    Migration.up(&SchemaManager::new(&db)).await.unwrap();
    assert_eq!(
        access_token::Entity::find_by_id(pat.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .scopes,
        "repo:read"
    );

    let grant = grant::ActiveModel {
        org_id: Set(org.id),
        user_id: Set(subject.id),
        client_id: Set("ifg".into()),
        version: Set(1),
        membership_id: Set(Some(member.id)),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let pending = request::ActiveModel {
        id: Set(uuid::Uuid::new_v4().to_string()),
        grant_id: Set(grant.id),
        source_pat_id: Set(pat.id),
        base_version: Set(grant.version),
        membership_id: Set(member.id),
        owner_membership_id: Set(None),
        previous_bounds: Set(None),
        requested_bounds: Set("{}".into()),
        state: Set("pending".into()),
        created_at: Set(now),
        review_expires_at: Set(now + TimeDelta::minutes(10)),
    }
    .insert(&db)
    .await
    .unwrap();
    let secret_hash = "b".repeat(64);
    session::ActiveModel {
        token_hash: Set(secret_hash.clone()),
        grant_id: Set(grant.id),
        version: Set(grant.version),
        source_pat_id: Set(pat.id),
        user_token_version: Set(subject.token_version),
        expires_at: Set(now + TimeDelta::minutes(10)),
    }
    .insert(&db)
    .await
    .unwrap();
    event::ActiveModel {
        grant_id: Set(grant.id),
        actor_id: Set(subject.id),
        action: Set("requested".into()),
        approval_reference: Set(Some(pending.id.clone())),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();

    let transition = || async {
        grant::Entity::update_many()
            .col_expr(grant::Column::Version, Expr::value(2_i64))
            .filter(grant::Column::Id.eq(grant.id))
            .filter(grant::Column::Version.eq(1_i64))
            .exec(&db)
            .await
            .unwrap()
            .rows_affected
    };
    let (left, right) = tokio::join!(transition(), transition());
    assert_eq!(left + right, 1);

    db.close().await.unwrap();
    let db = open(&url).await;
    rg_db::run_migrations(&db).await.unwrap();
    assert_eq!(
        grant::Entity::find_by_id(grant.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        2
    );
    assert_eq!(
        session::Entity::find_by_id(&secret_hash)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        1
    );
    access_token::Entity::delete_by_id(pat.id)
        .exec(&db)
        .await
        .unwrap();
    assert!(session::Entity::find_by_id(secret_hash)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(request::Entity::find_by_id(&pending.id)
        .one(&db)
        .await
        .unwrap()
        .is_some());
    user_ops::delete_by_id(&db, subject.id).await.unwrap();
    assert!(grant::Entity::find_by_id(grant.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(request::Entity::find_by_id(pending.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(event::Entity::find()
        .filter(event::Column::GrantId.eq(grant.id))
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(Migration.down(&SchemaManager::new(&db)).await.is_err());
    db.close().await.unwrap();

    if test_url.is_none() {
        let backup = open(&sqlite_url(&temp.path().join("backup.db"))).await;
        assert!(!SchemaManager::new(&backup)
            .has_table("organization_grants")
            .await
            .unwrap());
        assert!(access_token::Entity::find_by_id(pat.id)
            .one(&backup)
            .await
            .unwrap()
            .is_some());
    }
}
