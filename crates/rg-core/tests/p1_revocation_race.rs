//! Regression for a grant revoked while a discussion operation waits on a row lock.
use rg_db::entities::{pull_request, repo_collaborator, repository};
use rg_db::ops::{repo_ops, user_ops};
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set, Statement, TransactionTrait};

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database"]
async fn revoked_writer_cannot_lock_discussion_after_waiting() {
    let url = std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap();
    let db = rg_db::connect_with_pool(&url, 10, 60, 8).await.unwrap();
    assert_eq!(
        db.get_database_backend(),
        sea_orm::DatabaseBackend::Postgres
    );
    rg_db::run_migrations(&db).await.unwrap();
    let suffix = chrono::Utc::now().timestamp_nanos_opt().unwrap();
    let owner_name = format!("revoke-owner-{suffix}");
    let writer_name = format!("revoke-writer-{suffix}");
    let owner = user_ops::create_user(
        &db,
        &owner_name,
        &format!("{owner_name}@example.invalid"),
        "x",
        "Owner",
    )
    .await
    .unwrap();
    let writer = user_ops::create_user(
        &db,
        &writer_name,
        &format!("{writer_name}@example.invalid"),
        "x",
        "Writer",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(owner.id),
            name: Set("repo".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    repo_collaborator::ActiveModel {
        repo_id: Set(repo.id),
        user_id: Set(writer.id),
        permission: Set("write".into()),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let pr = pull_request::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(1),
        title: Set("PR".into()),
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
    assert!(
        rg_core::repo::service::can_write_repo(&db, &repo, Some(writer.id))
            .await
            .unwrap()
    );
    let blocker = db.begin().await.unwrap();
    blocker
        .execute_raw(Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Postgres,
            "UPDATE repositories SET updated_at = updated_at WHERE id = $1",
            [repo.id.into()],
        ))
        .await
        .unwrap();
    let pid = blocker
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i32>("", "pid")
        .unwrap();
    let db2 = db.clone();
    let task = tokio::spawn(async move {
        rg_core::pull_request::discussion::set_discussion_locked(
            &db2, repo.id, pr.id, writer.id, true,
        )
        .await
    });
    let mut waiting = false;
    for _ in 0..100 {
        let row = db
            .query_one_raw(Statement::from_sql_and_values(
                sea_orm::DatabaseBackend::Postgres,
                "SELECT COUNT(*) AS n FROM pg_stat_activity
             WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))
             AND wait_event_type = 'Lock' AND query LIKE '%UPDATE%repositories%'",
                [pid.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        if row.try_get::<i64>("", "n").unwrap() > 0 {
            waiting = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(waiting, "operation did not reach the repository row lock");
    rg_core::collaborator::service::remove_collaborator(&db, &owner_name, "repo", writer.id)
        .await
        .unwrap();
    blocker.commit().await.unwrap();
    let outcome = task.await.unwrap();
    assert!(
        matches!(outcome, Err(rg_core::error::CoreError::Forbidden(_))),
        "revoked writer was still allowed to lock discussion"
    );
    assert!(
        rg_db::entities::pull_discussion_lock::Entity::find_by_id(pr.id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
}
