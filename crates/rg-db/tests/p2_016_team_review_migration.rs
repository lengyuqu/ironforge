//! Runs on a fresh disposable database and upgrades an existing personal request.

use chrono::Utc;
use rg_db::entities::{pr_reviewer_request, pr_team_reviewer_request, pull_request, repository};
use rg_db::migrations::{m20261228_710001_pr_team_reviewers::Migration, Migrator};
use rg_db::ops::{org_ops, pr_reviewer_request_ops, repo_ops, user_ops};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use sea_orm_migration::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

#[tokio::test]
async fn migration_preserves_personal_requests_and_cascades_team_and_pr_deletes() {
    let dir = tempfile::tempdir().unwrap();
    let url = std::env::var("TEAM_REVIEW_MIGRATION_DATABASE_URL")
        .unwrap_or_else(|_| format!("sqlite://{}/reviewers.db?mode=rwc", dir.path().display()));
    let db = rg_db::connect(&url).await.unwrap();
    let prior = Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == Migration.name())
        .unwrap();
    Migrator::up(&db, Some(prior as u32)).await.unwrap();
    let manager = SchemaManager::new(&db);
    assert!(!manager
        .has_table("pr_team_reviewer_requests")
        .await
        .unwrap());

    let owner = user_ops::create_user(
        &db,
        "migration-owner",
        "owner@example.invalid",
        "unused",
        "Owner",
    )
    .await
    .unwrap();
    let reviewer = user_ops::create_user(
        &db,
        "migration-reviewer",
        "reviewer@example.invalid",
        "unused",
        "Reviewer",
    )
    .await
    .unwrap();
    let org = org_ops::create_org(&db, "migration-org", None, None, owner.id, "private")
        .await
        .unwrap();
    let team = org_ops::create_team(&db, org.id, "one", None, "read")
        .await
        .unwrap();
    let other = org_ops::create_team(&db, org.id, "two", None, "read")
        .await
        .unwrap();
    let now = Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(owner.id),
            org_id: Set(Some(org.id)),
            name: Set("upgrade".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let pull = pull_request::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(1),
        title: Set("upgrade".into()),
        state: Set("open".into()),
        author_id: Set(owner.id),
        head_branch: Set("topic".into()),
        base_branch: Set("main".into()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let person = pr_reviewer_request_ops::create(
        &db,
        pr_reviewer_request::ActiveModel {
            pr_id: Set(pull.id),
            reviewer_id: Set(reviewer.id),
            requested_by_id: Set(owner.id),
            created_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    Migrator::up(&db, None).await.unwrap();
    Migration.up(&manager).await.unwrap();
    assert!(Migration.down(&manager).await.is_err());
    assert_eq!(
        pr_reviewer_request_ops::list_by_pr(&db, pull.id)
            .await
            .unwrap(),
        vec![person]
    );
    let request = |team_id| pr_team_reviewer_request::ActiveModel {
        pr_id: Set(pull.id),
        team_id: Set(team_id),
        requested_by_id: Set(owner.id),
        created_at: Set(now),
    };
    request(team.id).insert(&db).await.unwrap();
    request(other.id).insert(&db).await.unwrap();
    assert!(request(team.id).insert(&db).await.is_err());
    org_ops::delete_team(&db, team.id).await.unwrap();
    assert!(
        pr_team_reviewer_request::Entity::find_by_id((pull.id, team.id))
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        pr_team_reviewer_request::Entity::find_by_id((pull.id, other.id))
            .one(&db)
            .await
            .unwrap()
            .is_some()
    );
    pull_request::Entity::delete_by_id(pull.id)
        .exec(&db)
        .await
        .unwrap();
    assert!(pr_team_reviewer_request::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(pr_reviewer_request_ops::list_by_pr(&db, pull.id)
        .await
        .unwrap()
        .is_empty());
}
