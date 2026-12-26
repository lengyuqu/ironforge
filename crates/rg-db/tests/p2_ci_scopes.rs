//! Supplies an empty disposable server database via CI_SCOPES_TEST_DATABASE_URL.
use rg_db::entities::{ci_environment, ci_org_config_repository, repository};
use rg_db::migrations::{m20261226_130001_create_ci_scopes::Migration, Migrator};
use rg_db::ops::{
    ci_environment_ops, ci_scope_ops, ci_secret_ops, ci_variable_ops, org_ops, pipeline_ops,
    repo_ops, user_ops,
};
use rg_db::sea_orm::{
    ActiveModelTrait, ActiveValue::Set, DatabaseConnection, EntityTrait, PaginatorTrait,
};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

async fn environment(db: &DatabaseConnection, repo_id: i64) -> ci_environment::Model {
    let now = chrono::Utc::now();
    ci_environment_ops::create(
        db,
        ci_environment::ActiveModel {
            name: Set("staging".into()),
            repo_id: Set(repo_id),
            protected: Set(false),
            required_approvals: Set(1),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn create_repo(
    db: &DatabaseConnection,
    user: i64,
    org: i64,
    name: &str,
    private: bool,
) -> repository::Model {
    let now = chrono::Utc::now();
    repo_ops::create(
        db,
        repository::ActiveModel {
            owner_id: Set(user),
            org_id: Set(Some(org)),
            name: Set(name.into()),
            default_branch: Set("main".into()),
            is_private: Set(private),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn upgrades_old_ci_data_and_keeps_scope_writes_and_cleanup_consistent() {
    let temp = tempfile::tempdir().unwrap();
    let local_url = format!(
        "sqlite://{}?mode=rwc",
        temp.path().join("test.db").display()
    );
    let url = std::env::var("CI_SCOPES_TEST_DATABASE_URL").unwrap_or_else(|_| local_url.clone());
    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    let before = Migrator::migrations()
        .iter()
        .position(|entry| entry.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(u32::try_from(before).unwrap()))
        .await
        .unwrap();

    let actor = user_ops::create_user(
        &db,
        "ci-scope-owner",
        "ci-scope@example.invalid",
        "unused",
        "CI",
    )
    .await
    .unwrap();
    let org = org_ops::create_org(&db, "ci-scope-org", None, None, actor.id, "private")
        .await
        .unwrap();
    let private = create_repo(&db, actor.id, org.id, "private", true).await;
    let public = create_repo(&db, actor.id, org.id, "public", false).await;
    let env = environment(&db, private.id).await;
    ci_secret_ops::upsert(
        &db,
        private.id,
        "LEGACY_SECRET",
        "legacy-envelope",
        actor.id,
    )
    .await
    .unwrap();
    ci_variable_ops::upsert(&db, private.id, "LEGACY_VARIABLE", "staging", "legacy")
        .await
        .unwrap();
    Migrator::up(&db, None).await.unwrap();
    Migration.up(&SchemaManager::new(&db)).await.unwrap();
    assert_eq!(
        ci_secret_ops::list_by_repo(&db, private.id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        ci_variable_ops::find(&db, private.id, "LEGACY_VARIABLE", "staging")
            .await
            .unwrap()
            .is_some()
    );
    assert!(ci_scope_ops::env_list(&db, env.id)
        .await
        .unwrap()
        .is_empty());

    // An encrypted maximum-size Secret exceeds MySQL TEXT's 64 KiB limit.
    let envelope = "x".repeat(90_000);
    ci_scope_ops::env_set(&db, env.id, actor.id, "DEPLOY", envelope.clone())
        .await
        .unwrap();
    assert_eq!(
        ci_scope_ops::env_list(&db, env.id).await.unwrap()[0]
            .encrypted_value
            .len(),
        envelope.len()
    );

    let write = |payload: String, visibility, repositories| ci_scope_ops::OrgWrite {
        owner: org.id,
        actor: actor.id,
        kind: ci_scope_ops::Kind::Variable,
        name: "BUILD_MODE",
        payload,
        visibility,
        repositories,
    };
    let picked = [private.id];
    let (first, second) = tokio::join!(
        ci_scope_ops::org_set(&db, write("selected-value".into(), "selected", &picked)),
        ci_scope_ops::org_set(&db, write("private-value".into(), "private", &[])),
    );
    first.unwrap();
    second.unwrap();
    let entry = ci_scope_ops::org_get(&db, org.id, ci_scope_ops::Kind::Variable, "BUILD_MODE")
        .await
        .unwrap()
        .unwrap();
    let selected = ci_scope_ops::repository_ids(&db, entry.id).await.unwrap();
    assert!(match entry.visibility.as_str() {
        "selected" => entry.payload == "selected-value" && selected == [private.id],
        "private" => entry.payload == "private-value" && selected.is_empty(),
        _ => false,
    });
    assert_eq!(
        ci_scope_ops::eligible(&db, &private).await.unwrap().len(),
        1
    );
    assert!(ci_scope_ops::eligible(&db, &public)
        .await
        .unwrap()
        .is_empty());

    let invalid = [i64::MAX];
    assert!(
        ci_scope_ops::org_set(&db, write("invalid".into(), "selected", &invalid))
            .await
            .is_err()
    );
    let config = ci_scope_ops::org_set(&db, write("stable".into(), "selected", &picked))
        .await
        .unwrap();
    let mut rename: repository::ActiveModel = private.clone().into();
    rename.name = Set("renamed".into());
    let private = rename.update(&db).await.unwrap();
    assert_eq!(
        ci_scope_ops::eligible(&db, &private).await.unwrap()[0].id,
        config.id
    );

    let run = pipeline_ops::create_pipeline(
        &db,
        private.id,
        &"a".repeat(40),
        "refs/heads/main",
        "push",
        Some(actor.id),
    )
    .await
    .unwrap();
    let stage = pipeline_ops::create_stage(&db, run.id, "check", 0)
        .await
        .unwrap();
    let job = pipeline_ops::create_job(
        &db, stage.id, "job", "true", None, None, None, None, None, false, None, None, None, None,
    )
    .await
    .unwrap();
    ci_scope_ops::save_mask(&db, job.id, envelope.clone())
        .await
        .unwrap();
    ci_scope_ops::save_mask(&db, job.id, "rotated-envelope".into())
        .await
        .unwrap();
    db.close().await.unwrap();

    let db = rg_db::connect_with_pool(&url, 5, 60, 1).await.unwrap();
    assert_eq!(
        ci_scope_ops::load_mask(&db, job.id)
            .await
            .unwrap()
            .as_deref(),
        Some("rotated-envelope")
    );
    assert_eq!(
        ci_scope_ops::env_list(&db, env.id).await.unwrap()[0]
            .encrypted_value
            .len(),
        envelope.len()
    );
    assert_eq!(
        ci_scope_ops::repository_ids(&db, config.id).await.unwrap(),
        picked
    );
    let mut rename: ci_environment::ActiveModel = env.clone().into();
    rename.name = Set("renamed-environment".into());
    ci_environment_ops::update(&db, rename).await.unwrap();
    assert!(
        ci_variable_ops::find(&db, private.id, "LEGACY_VARIABLE", "staging")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        ci_variable_ops::find(&db, private.id, "LEGACY_VARIABLE", "renamed-environment")
            .await
            .unwrap()
            .is_some()
    );
    ci_environment_ops::delete(&db, env.id).await.unwrap();
    assert!(ci_scope_ops::env_list(&db, env.id)
        .await
        .unwrap()
        .is_empty());
    assert!(
        ci_variable_ops::find(&db, private.id, "LEGACY_VARIABLE", "renamed-environment")
            .await
            .unwrap()
            .is_none()
    );
    let recreated = environment(&db, private.id).await;
    assert_ne!(recreated.id, env.id);
    assert!(ci_scope_ops::env_list(&db, recreated.id)
        .await
        .unwrap()
        .is_empty());
    assert!(ci_scope_ops::org_delete(
        &db,
        org.id,
        actor.id,
        ci_scope_ops::Kind::Variable,
        "BUILD_MODE"
    )
    .await
    .unwrap());
    assert_eq!(
        ci_org_config_repository::Entity::find()
            .count(&db)
            .await
            .unwrap(),
        0
    );
    assert!(Migration.down(&SchemaManager::new(&db)).await.is_err());
    let disposable_org =
        org_ops::create_org(&db, "ci-scope-cleanup", None, None, actor.id, "private")
            .await
            .unwrap();
    ci_scope_ops::org_set(
        &db,
        ci_scope_ops::OrgWrite {
            owner: disposable_org.id,
            actor: actor.id,
            kind: ci_scope_ops::Kind::Secret,
            name: "CLEANUP",
            payload: envelope.clone(),
            visibility: "all",
            repositories: &[],
        },
    )
    .await
    .unwrap();
    org_ops::delete_org(&db, disposable_org.id).await.unwrap();
    assert!(
        ci_scope_ops::org_list(&db, disposable_org.id, ci_scope_ops::Kind::Secret)
            .await
            .unwrap()
            .is_empty()
    );
    ci_scope_ops::env_set(&db, recreated.id, actor.id, "RESTORE_ENV", envelope)
        .await
        .unwrap();
    ci_scope_ops::org_set(&db, write("restore-probe".into(), "all", &[]))
        .await
        .unwrap();
    pipeline_ops::delete_pipeline_cascade(&db, run.id)
        .await
        .unwrap();
    assert!(pipeline_ops::get_pipeline(&db, run.id)
        .await
        .unwrap()
        .is_none());
    assert!(ci_scope_ops::load_mask(&db, job.id)
        .await
        .unwrap()
        .is_none());
    db.close().await.unwrap();
    if url == local_url {
        let copy = temp.path().join("restored.db");
        std::fs::copy(temp.path().join("test.db"), &copy).unwrap();
        verify_restored(&format!("sqlite://{}?mode=rwc", copy.display())).await;
    }
}

async fn verify_restored(url: &str) {
    let db = rg_db::connect_with_pool(url, 5, 60, 1).await.unwrap();
    let org = org_ops::get_org_by_name(&db, "ci-scope-org")
        .await
        .unwrap()
        .unwrap();
    let entry = ci_scope_ops::org_get(&db, org.id, ci_scope_ops::Kind::Variable, "BUILD_MODE")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.visibility, "all");
    let repo = repo_ops::list_by_org(&db, org.id)
        .await
        .unwrap()
        .into_iter()
        .find(|repo| repo.name == "renamed")
        .unwrap();
    let env = ci_environment_ops::find_by_name(&db, repo.id, "staging")
        .await
        .unwrap()
        .unwrap();
    let entries = ci_scope_ops::env_list(&db, env.id).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "RESTORE_ENV");
    assert_eq!(entries[0].encrypted_value.len(), 90_000);
    assert_eq!(
        ci_secret_ops::list_by_repo(&db, repo.id)
            .await
            .unwrap()
            .len(),
        1
    );
    db.close().await.unwrap();
}

#[tokio::test]
#[ignore = "points at a restored disposable database dump"]
async fn reads_restored_ci_scopes() {
    let url = std::env::var("CI_SCOPES_TEST_DATABASE_URL").expect("isolated restored database");
    verify_restored(&url).await;
}
