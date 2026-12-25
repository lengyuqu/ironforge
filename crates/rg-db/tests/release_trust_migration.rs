//! Upgrade, restart and concurrency check for the P2 B migrations
//! `m20261224_140001_add_release_latest_marker` and
//! `m20261224_140002_create_release_attestations`.
//!
//! Rolls the schema back, so it runs against a dedicated database:
//! `IRONFORGE_TEST_DATABASE_URL=... cargo test -p rg-db --test release_trust_migration -- --ignored`
//! Without the variable it uses a throw-away SQLite file.

use rg_db::entities::release::{ActiveModel as ReleaseActiveModel, Model as Release};
use rg_db::entities::release_attestation::ActiveModel as AttestationActiveModel;
use rg_db::migrations::{
    m20261224_140001_add_release_latest_marker as latest_migration,
    m20261224_140002_create_release_attestations as attestation_migration, Migrator,
};
use rg_db::ops::{release_attestation_ops, release_ops, repo_ops, user_ops};
use rg_db::sea_orm::{ActiveValue::Set, ConnectionTrait, EntityTrait, Statement};
use sea_orm_migration::{MigrationTrait, MigratorTrait, SchemaManager};

const LATEST: &str = "m20261224_140001_add_release_latest_marker";
const ATT: &str = "m20261224_140002_create_release_attestations";

fn test_url() -> String {
    std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        let path = std::env::temp_dir().join(format!(
            "ironforge_release_trust_migration_{}.db",
            std::process::id()
        ));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
        format!("sqlite://{}?mode=rwc", path.display())
    })
}

async fn count(db: &rg_db::DatabaseConnection, sql: &str) -> i64 {
    db.query_one_raw(Statement::from_string(
        db.get_database_backend(),
        sql.to_string(),
    ))
    .await
    .expect("scalar query")
    .expect("one row")
    .try_get_by_index::<i64>(0)
    .expect("integer")
}

async fn release_insert(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    user_id: i64,
    tag: &str,
) -> Release {
    let now = chrono::Utc::now();
    release_ops::create(
        db,
        ReleaseActiveModel {
            repo_id: Set(repo_id),
            author_id: Set(user_id),
            tag_name: Set(tag.to_string()),
            title: Set(tag.to_string()),
            target_commitish: Set("0123456789abcdef0123456789abcdef01234567".into()),
            is_draft: Set(false),
            is_prerelease: Set(false),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .expect("insert release")
}

#[tokio::test]
#[ignore = "rolls the schema back; run against a dedicated database"]
async fn upgrade_restart_and_concurrency_on_the_configured_backend() {
    let url = test_url();
    let db = rg_db::connect_with_pool(&url, 20, 60, 4)
        .await
        .expect("connect");

    let migrations = Migrator::migrations();
    let names: Vec<String> = migrations.iter().map(|m| m.name().to_string()).collect();
    let latest_pos = names
        .iter()
        .position(|name| name == LATEST)
        .expect("latest migration registered");
    let att_pos = names
        .iter()
        .position(|name| name == ATT)
        .expect("attestation migration registered");
    assert!(att_pos >= latest_pos);
    // Upgrade from the schema immediately before our first migration.
    Migrator::up(&db, Some(latest_pos as u32))
        .await
        .expect("baseline schema");
    let manager = SchemaManager::new(&db);
    assert!(!manager
        .has_column("releases", "latest_repo_id")
        .await
        .unwrap());
    assert!(!manager.has_table("release_attestations").await.unwrap());

    // Existing rows must survive the upgrade unchanged.
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let owner = user_ops::create_user(
        &db,
        &format!("rtmig{}", &suffix[..8]),
        &format!("rtmig{}@example.invalid", &suffix[..8]),
        "unused",
        "Release Trust Migration",
    )
    .await
    .expect("user");
    let now = chrono::Utc::now();
    let repo = repo_ops::create(
        &db,
        rg_db::entities::repository::ActiveModel {
            owner_id: Set(owner.id),
            name: Set(format!("rtmig{}", &suffix[8..16])),
            description: Set(Some("migration".into())),
            is_private: Set(false),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .expect("repo");
    // Raw INSERT: the entity now carries `latest_repo_id`, which does not exist
    // in the pre-upgrade schema yet.
    db.execute_unprepared(&format!(
        "INSERT INTO releases (repo_id, tag_name, target_commitish, title, body, \
         is_draft, is_prerelease, author_id, created_at, updated_at) VALUES \
         ({}, 'v1.0.0', '0123456789abcdef0123456789abcdef01234567', 'v1.0.0', NULL, \
         FALSE, FALSE, {}, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        repo.id, owner.id
    ))
    .await
    .expect("insert pre-upgrade release");

    Migrator::up(&db, None).await.expect("upgrade to current");
    assert!(manager
        .has_column("releases", "latest_repo_id")
        .await
        .unwrap());
    assert!(manager.has_table("release_attestations").await.unwrap());
    let release = release_ops::find_by_repo_and_tag(&db, repo.id, "v1.0.0")
        .await
        .unwrap()
        .expect("release preserved");
    assert_eq!(release.tag_name, "v1.0.0");
    assert!(release.latest_repo_id.is_none());

    // Unique latest marker enforcement on the real backend.
    let second = release_insert(&db, repo.id, owner.id, "v2.0.0").await;
    db.execute_unprepared(&format!(
        "UPDATE releases SET latest_repo_id = {} WHERE id = {}",
        repo.id, release.id
    ))
    .await
    .expect("pin first");
    let duplicate = db
        .execute_unprepared(&format!(
            "UPDATE releases SET latest_repo_id = {} WHERE id = {}",
            repo.id, second.id
        ))
        .await;
    assert!(
        duplicate.is_err(),
        "second explicit latest must be rejected"
    );
    db.execute_unprepared("UPDATE releases SET latest_repo_id = NULL")
        .await
        .expect("clear markers");

    // Explicit rollback targets (not assuming the last migration is ours).
    attestation_migration::Migration
        .down(&manager)
        .await
        .expect("down attestations");
    latest_migration::Migration
        .down(&manager)
        .await
        .expect("down latest marker");
    assert!(!manager.has_table("release_attestations").await.unwrap());
    assert!(!manager
        .has_column("releases", "latest_repo_id")
        .await
        .unwrap());
    attestation_migration::Migration
        .up(&manager)
        .await
        .expect("re-up attestations");
    latest_migration::Migration
        .up(&manager)
        .await
        .expect("re-up latest marker");
    Migrator::up(&db, None).await.expect("idempotent up");
    assert!(count(&db, "SELECT COUNT(*) FROM releases").await >= 2);

    // Restart: drop the pool and reconnect to the same database.
    drop(db);
    let db = rg_db::connect_with_pool(&url, 20, 60, 4)
        .await
        .expect("reconnect");
    let restarted = release_ops::find_by_id(&db, release.id)
        .await
        .unwrap()
        .expect("release after restart");
    assert!(restarted.latest_repo_id.is_none());
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM release_attestations").await,
        0
    );

    // Concurrency: racing identical identity rows hit the unique index once.
    let large_manifest = serde_json::json!({"assets": ["a".repeat(70_000)]}).to_string();
    let mut tasks = Vec::new();
    for index in 0..8 {
        let db = db.clone();
        let repo_id = repo.id;
        let release_id = release.id;
        let manifest = large_manifest.clone();
        tasks.push(tokio::spawn(async move {
            release_attestation_ops::create(
                &db,
                AttestationActiveModel {
                    repo_id: Set(repo_id),
                    release_id: Set(release_id),
                    manifest_sha256: Set("a".repeat(64)),
                    manifest_json: Set(manifest),
                    algorithm: Set("ed25519".into()),
                    public_key: Set("k".repeat(44)),
                    signature: Set(format!("sig-{index}")),
                    submitted_by: Set(1),
                    created_at: Set(chrono::Utc::now()),
                    ..Default::default()
                },
            )
            .await
        }));
    }
    let mut successes = 0;
    for task in tasks {
        if task.await.unwrap().is_ok() {
            successes += 1;
        }
    }
    assert_eq!(successes, 1, "unique identity admits exactly one row");
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM release_attestations").await,
        1
    );

    let rows = release_attestation_ops::list_by_release(&db, release.id)
        .await
        .unwrap();
    assert_eq!(rows[0].manifest_json.len(), large_manifest.len());
    assert!(rows[0].manifest_json == large_manifest);

    // Exercise database cascades without the HTTP release-delete handler.
    // A second author lets us delete an account while retaining the repo.
    let author = user_ops::create_user(
        &db,
        &format!("rta{}", &suffix[..8]),
        &format!("rta{}@example.invalid", &suffix[..8]),
        "unused",
        "Another author",
    )
    .await
    .unwrap();
    let third = release_insert(&db, repo.id, author.id, "v3.0.0").await;
    for id in [second.id, third.id] {
        let mut proof: AttestationActiveModel = rows[0].clone().into();
        proof.id = Default::default();
        proof.release_id = Set(id);
        release_attestation_ops::create(&db, proof).await.unwrap();
    }
    let total = "SELECT COUNT(*) FROM release_attestations";
    assert_eq!(count(&db, total).await, 3);
    release_ops::delete_by_id(&db, release.id).await.unwrap();
    assert_eq!(count(&db, total).await, 2);
    rg_db::entities::user::Entity::delete_by_id(author.id)
        .exec(&db)
        .await
        .unwrap();
    assert!(release_ops::find_by_id(&db, third.id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(count(&db, total).await, 1);
    assert_eq!(
        release_attestation_ops::list_by_release(&db, second.id)
            .await
            .unwrap()
            .len(),
        1
    );
    rg_db::entities::repository::Entity::delete_by_id(repo.id)
        .exec(&db)
        .await
        .unwrap();
    assert!(release_ops::find_by_id(&db, second.id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        count(&db, total).await,
        0,
        "repository deletion left a signed manifest behind"
    );
}
