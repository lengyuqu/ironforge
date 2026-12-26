use rg_core::issue::close::close_issue;
use rg_db::entities::{issue, issue_close_metadata, issue_comment, repository};
use rg_db::ops::{repo_event_ops, repo_ops, user_ops};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, EntityTrait, IntoActiveModel, Set, TransactionTrait,
};

#[tokio::test]
async fn close_reason_comment_retries_and_duplicate_graph_are_atomic() {
    let url =
        std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| "sqlite::memory:".into());
    let db = rg_db::connect_with_pool(&url, 5, 60, 4).await.unwrap();
    rg_db::run_migrations(&db).await.unwrap();
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let username = format!("issueclose-{suffix}");
    let actor = user_ops::create_user(
        &db,
        &username,
        &format!("{username}@example.invalid"),
        "unused",
        "Issue",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(actor.id),
            name: Set("repo".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let create = |number| issue::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(number),
        title: Set(format!("issue {number}")),
        state: Set("open".into()),
        author_id: Set(actor.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    let a = create(1).insert(&db).await.unwrap();
    let b = create(2).insert(&db).await.unwrap();
    let c = create(3).insert(&db).await.unwrap();
    let version = a.updated_at.to_rfc3339();
    let a_snapshot = serde_json::to_value(&a).unwrap();
    let b_snapshot = serde_json::to_value(&b).unwrap();
    let c_snapshot = serde_json::to_value(&c).unwrap();
    // A stale route-level write grant must not authorize closing someone
    // else's issue, even when the caller can still read the repository.
    let other = user_ops::create_user(
        &db,
        &format!("other-{suffix}"),
        &format!("other-{suffix}@example.invalid"),
        "unused",
        "Other",
    )
    .await
    .unwrap();
    assert!(matches!(
        close_issue(
            &db,
            repo.id,
            1,
            other.id,
            true,
            &version,
            &a_snapshot,
            "completed",
            None,
            Some("must not post")
        )
        .await,
        Err(rg_core::error::CoreError::Forbidden(_))
    ));
    assert!(close_issue(
        &db,
        repo.id,
        1,
        actor.id,
        true,
        &version,
        &a_snapshot,
        "duplicate",
        Some((repo.id, 1)),
        None
    )
    .await
    .is_err());
    let (one, two) = tokio::join!(
        close_issue(
            &db,
            repo.id,
            1,
            actor.id,
            true,
            &version,
            &a_snapshot,
            "duplicate",
            Some((repo.id, 2)),
            Some("same")
        ),
        close_issue(
            &db,
            repo.id,
            1,
            actor.id,
            true,
            &version,
            &a_snapshot,
            "duplicate",
            Some((repo.id, 2)),
            Some("same")
        )
    );
    assert_eq!(one.unwrap().0.state, "closed");
    two.unwrap();
    assert_eq!(
        rg_db::ops::issue_comment_ops::list_by_issue(&db, a.id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        issue_close_metadata::Entity::find_by_id(a.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .duplicate_issue_id,
        Some(b.id)
    );
    assert!(close_issue(
        &db,
        repo.id,
        2,
        actor.id,
        true,
        &b.updated_at.to_rfc3339(),
        &b_snapshot,
        "duplicate",
        Some((repo.id, 3)),
        None
    )
    .await
    .is_err());
    assert!(close_issue(
        &db,
        repo.id,
        3,
        actor.id,
        true,
        &c.updated_at.to_rfc3339(),
        &c_snapshot,
        "duplicate",
        Some((repo.id, 1)),
        None
    )
    .await
    .is_err());
    assert_eq!(
        issue::Entity::find_by_id(b.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .state,
        "open"
    );
    let events = repo_event_ops::list_after(&db, repo.id, 0, &[], 100)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.event_type == "issue.closed")
            .count(),
        1
    );
    let other_repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(actor.id),
            name: Set("other".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let other = issue::ActiveModel {
        repo_id: Set(other_repo.id),
        number: Set(1),
        title: Set("other 1".into()),
        state: Set("open".into()),
        author_id: Set(actor.id),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let fourth = create(4).insert(&db).await.unwrap();
    close_issue(
        &db,
        repo.id,
        4,
        actor.id,
        true,
        &fourth.updated_at.to_rfc3339(),
        &serde_json::to_value(&fourth).unwrap(),
        "duplicate",
        Some((other_repo.id, 1)),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        issue_close_metadata::Entity::find_by_id(fourth.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .duplicate_issue_id,
        Some(other.id)
    );
    let ambiguous = create(5).insert(&db).await.unwrap();
    rg_db::entities::issue_number_claim::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(5),
        issue_id: Set(None),
    }
    .insert(&db)
    .await
    .unwrap();
    let error = close_issue(
        &db,
        repo.id,
        5,
        actor.id,
        true,
        &ambiguous.updated_at.to_rfc3339(),
        &serde_json::to_value(&ambiguous).unwrap(),
        "completed",
        None,
        Some("must not post"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, rg_core::error::CoreError::Coded { code, .. } if code == "ISSUE_NUMBER_AMBIGUOUS")
    );
    assert_eq!(
        issue::Entity::find_by_id(ambiguous.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .state,
        "open"
    );
    let locked_race = create(6).insert(&db).await.unwrap();
    let snapshot = serde_json::to_value(&locked_race).unwrap();
    let tx = db.begin().await.unwrap();
    let mut locking = locked_race.clone().into_active_model();
    locking.is_locked = Set(true);
    locking.update(&tx).await.unwrap();
    let race_version = locked_race.updated_at.to_rfc3339();
    let close = close_issue(
        &db,
        repo.id,
        6,
        actor.id,
        false,
        &race_version,
        &snapshot,
        "completed",
        None,
        Some("must not post"),
    );
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        tx.commit().await.unwrap();
    };
    let (result, _) = tokio::join!(close, release);
    assert!(result.is_err());
    assert_eq!(
        issue::Entity::find_by_id(locked_race.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .state,
        "open"
    );
    // Retry evidence remains available even if the corresponding event log is absent.
    let mut no_event = create(7);
    no_event.state = Set("closed".into());
    let no_event = no_event.insert(&db).await.unwrap();
    let comment = issue_comment::ActiveModel {
        issue_id: Set(no_event.id),
        author_id: Set(actor.id),
        body: Set("durable".into()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    issue_close_metadata::ActiveModel {
        issue_id: Set(no_event.id),
        reason: Set("completed".into()),
        duplicate_issue_id: Set(None),
        closed_by: Set(Some(actor.id)),
        closing_comment_id: Set(Some(comment.id)),
    }
    .insert(&db)
    .await
    .unwrap();
    let retry = close_issue(
        &db,
        repo.id,
        7,
        actor.id,
        true,
        &no_event.updated_at.to_rfc3339(),
        &serde_json::to_value(&no_event).unwrap(),
        "completed",
        None,
        Some("durable"),
    )
    .await
    .unwrap();
    assert!(!retry.1);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.event_type == "issue.comment")
            .count(),
        1
    );
    if url.starts_with("sqlite:") {
        db.execute_unprepared("CREATE TRIGGER p1_fail_issue_close BEFORE INSERT ON repo_events WHEN NEW.event_type = 'issue.closed' BEGIN SELECT RAISE(ABORT, 'injected failure'); END").await.unwrap();
        assert!(close_issue(
            &db,
            repo.id,
            3,
            actor.id,
            true,
            &c.updated_at.to_rfc3339(),
            &c_snapshot,
            "completed",
            None,
            Some("rollback")
        )
        .await
        .is_err());
        assert_eq!(
            issue::Entity::find_by_id(c.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .state,
            "open"
        );
        assert!(issue_close_metadata::Entity::find_by_id(c.id)
            .one(&db)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            rg_db::ops::issue_comment_ops::list_by_issue(&db, c.id)
                .await
                .unwrap()
                .len(),
            0
        );
    }
}
