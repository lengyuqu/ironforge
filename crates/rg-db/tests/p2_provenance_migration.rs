//! Upgrade real parent rows and verify independent artifact and release retention.
use chrono::Utc;
use rg_db::{
    entities::{
        artifact, ci_artifact_observation as observation, release, release_asset,
        release_asset_provenance as proof, repository,
    },
    migrations::{m20261226_150001_build_provenance::Migration, Migrator},
    ops::{artifact_ops, pipeline_ops, repo_ops, user_ops},
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn upgrading_preserves_assets_and_retention_only_deletes_dependent_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let url = std::env::var("PROVENANCE_TEST_DATABASE_URL").unwrap_or_else(|_| {
        format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("upgrade.db").display()
        )
    });
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let before = Migrator::migrations()
        .iter()
        .position(|m| m.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(before as u32)).await.unwrap();
    let user = user_ops::create_user(
        &db,
        "build_owner",
        "build@example.invalid",
        "unused",
        "Owner",
    )
    .await
    .unwrap();
    let now = Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("before-upgrade".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let sha = "a".repeat(40);
    let run = pipeline_ops::create_pipeline(
        &db,
        repo.id,
        &sha,
        "refs/heads/main",
        "workflow_dispatch",
        Some(user.id),
    )
    .await
    .unwrap();
    let stage = pipeline_ops::create_stage(&db, run.id, "build", 0)
        .await
        .unwrap();
    let job = pipeline_ops::create_job(
        &db, stage.id, "package", "true", None, None, None, None, None, false, None, None, None,
        None,
    )
    .await
    .unwrap();
    let product = artifact_ops::create_artifact(&db, job.id, "bundle", "fixture", 8, None)
        .await
        .unwrap();
    let version = release::ActiveModel {
        repo_id: Set(repo.id),
        tag_name: Set("v1".into()),
        target_commitish: Set(sha),
        title: Set("Release".into()),
        is_draft: Set(false),
        is_prerelease: Set(false),
        author_id: Set(user.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let asset = release_asset::ActiveModel {
        release_id: Set(version.id),
        filename: Set("bundle".into()),
        size: Set(8),
        content_type: Set("application/octet-stream".into()),
        download_count: Set(0),
        uploader_id: Set(user.id),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();

    Migrator::up(&db, None).await.unwrap();
    assert!(observation::Entity::find_by_id(product.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert!(proof::Entity::find_by_id(asset.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    observation::Entity::insert(observation::ActiveModel {
        artifact_id: Set(product.id),
        pipeline_id: Set(run.id),
        attempt: Set(1),
        workflow_path: Set("build.yml".into()),
        job_started_at: Set(now.naive_utc()),
        token_id: Set("test-observation".into()),
        sha256: Set("b".repeat(64)),
        ..Default::default()
    })
    .exec_without_returning(&db)
    .await
    .unwrap();
    let evidence = serde_json::json!({"fixture": "x".repeat(70_000)}).to_string();
    proof::Entity::insert(proof::ActiveModel {
        asset_id: Set(asset.id),
        proof_json: Set(evidence.clone()),
    })
    .exec_without_returning(&db)
    .await
    .unwrap();
    Migration.up(&SchemaManager::new(&db)).await.unwrap();
    db.close().await.unwrap();

    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    assert!(Migration.down(&SchemaManager::new(&db)).await.is_err());
    assert_eq!(
        artifact::Entity::delete_by_id(product.id)
            .exec(&db)
            .await
            .unwrap()
            .rows_affected,
        1
    );
    assert!(observation::Entity::find_by_id(product.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        proof::Entity::find_by_id(asset.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .proof_json,
        evidence
    );
    assert_eq!(
        release_asset::Entity::delete_by_id(asset.id)
            .exec(&db)
            .await
            .unwrap()
            .rows_affected,
        1
    );
    assert!(proof::Entity::find_by_id(asset.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
}
