use rg_core::pull_request::close_comment::close_with_comment;
use rg_db::entities::{pull_request, repository};
use rg_db::ops::{pr_event_ops, repo_ops, user_ops};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, EntityTrait, IntoActiveModel, Set, TransactionTrait,
};

#[tokio::test]
async fn close_is_atomic_and_identical_retry_does_not_duplicate_comment() {
    let url =
        std::env::var("IRONFORGE_TEST_DATABASE_URL").unwrap_or_else(|_| "sqlite::memory:".into());
    let db = rg_db::connect_with_pool(&url, 5, 60, 4).await.unwrap();
    rg_db::run_migrations(&db).await.unwrap();
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let username = format!("close-{suffix}");
    let user = user_ops::create_user(
        &db,
        &username,
        &format!("{username}@example.invalid"),
        "unused",
        "Close",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = repo_ops::create(
        &db,
        repository::ActiveModel {
            owner_id: Set(user.id),
            name: Set("repo".into()),
            default_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let pr = pull_request::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(1),
        title: Set("PR".into()),
        state: Set("open".into()),
        author_id: Set(user.id),
        head_branch: Set("topic".into()),
        base_branch: Set("main".into()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let reader_name = format!("reader-{suffix}");
    let reader = user_ops::create_user(
        &db,
        &reader_name,
        &format!("{reader_name}@example.invalid"),
        "unused",
        "Reader",
    )
    .await
    .unwrap();
    // Prime the ordinary cache, then revoke directly to model a grant
    // changed by a separate session. The transaction must ignore that cache.
    use rg_db::entities::repo_collaborator;
    let grant = repo_collaborator::ActiveModel {
        repo_id: Set(repo.id),
        user_id: Set(reader.id),
        permission: Set("write".into()),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    assert!(
        rg_core::repo::service::can_write_repo(&db, &repo, Some(reader.id))
            .await
            .unwrap()
    );
    repo_collaborator::Entity::delete_by_id(grant.id)
        .exec(&db)
        .await
        .unwrap();
    assert!(matches!(
        close_with_comment(
            &db,
            pr.id,
            reader.id,
            &pr.updated_at.to_rfc3339(),
            &serde_json::to_value(&pr).unwrap(),
            "must not post"
        )
        .await,
        Err(rg_core::error::CoreError::Forbidden(_))
    ));
    // Even an unlocked discussion needs current read access on a private repo.
    let mut private_repo = repo.clone().into_active_model();
    private_repo.is_private = Set(true);
    let private_repo = private_repo.update(&db).await.unwrap();
    assert!(matches!(
        rg_core::pull_request::discussion::begin_discussion_write(&db, repo.id, pr.id, reader.id)
            .await,
        Err(rg_core::error::CoreError::Forbidden(_))
    ));
    let mut public_repo = private_repo.into_active_model();
    public_repo.is_private = Set(false);
    public_repo.update(&db).await.unwrap();
    let set_lock = rg_core::pull_request::discussion::set_discussion_locked;
    assert!(set_lock(&db, repo.id, pr.id, reader.id, true)
        .await
        .is_err());
    set_lock(&db, repo.id, pr.id, user.id, true).await.unwrap();
    set_lock(&db, repo.id, pr.id, user.id, true).await.unwrap();
    assert!(rg_core::pull_request::discussion::begin_discussion_write(
        &db, repo.id, pr.id, reader.id
    )
    .await
    .is_err());
    rg_core::pull_request::discussion::begin_discussion_write(&db, repo.id, pr.id, user.id)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    set_lock(&db, repo.id, pr.id, user.id, false).await.unwrap();
    let lock_events = pr_event_ops::list_by_pr(&db, pr.id).await.unwrap();
    assert_eq!(
        lock_events
            .iter()
            .filter(|e| e.event_type == "pull_request_locked")
            .count(),
        1
    );
    let mut race = pr.clone().into_active_model();
    race.id = sea_orm::NotSet;
    race.number = Set(4);
    let race = race.insert(&db).await.unwrap();
    let (locked, submitted) = tokio::join!(
        set_lock(&db, repo.id, race.id, user.id, true),
        rg_core::review::service::submit_review(
            &db,
            repo.id,
            4,
            reader.id,
            rg_core::review::service::ReviewAction::Comment,
            Some("racing".into()),
            None
        )
    );
    locked.unwrap();
    let before = rg_db::ops::pr_review_ops::list_by_pr(&db, race.id)
        .await
        .unwrap()
        .len();
    assert_eq!(before, usize::from(submitted.is_ok()));
    assert!(rg_core::review::service::submit_review(
        &db,
        repo.id,
        4,
        reader.id,
        rg_core::review::service::ReviewAction::Comment,
        Some("after lock".into()),
        None
    )
    .await
    .is_err());
    assert_eq!(
        rg_db::ops::pr_review_ops::list_by_pr(&db, race.id)
            .await
            .unwrap()
            .len(),
        before
    );
    assert_eq!(
        lock_events
            .iter()
            .filter(|e| e.event_type == "pull_request_unlocked")
            .count(),
        1
    );
    let expected = pr.updated_at.to_rfc3339();
    let snapshot = serde_json::to_value(&pr).unwrap();
    let mut stale = pr.clone().into_active_model();
    stale.id = sea_orm::NotSet;
    stale.number = Set(3);
    let stale = stale.insert(&db).await.unwrap();
    let stale_snapshot = serde_json::to_value(&stale).unwrap();
    let stale_version = stale.updated_at.to_rfc3339();
    let tx = db.begin().await.unwrap();
    let mut changed = stale.clone().into_active_model();
    changed.title = Set("changed in same clock tick".into());
    changed.update(&tx).await.unwrap();
    let close = close_with_comment(
        &db,
        stale.id,
        user.id,
        &stale_version,
        &stale_snapshot,
        "must not post",
    );
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        tx.commit().await.unwrap();
    };
    let (result, _) = tokio::join!(close, release);
    assert!(result.is_err());
    assert_eq!(
        pull_request::Entity::find_by_id(stale.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .state,
        "open"
    );
    assert!(
        close_with_comment(&db, pr.id, user.id, &expected, &snapshot, "  ")
            .await
            .is_err()
    );
    assert!(close_with_comment(
        &db,
        pr.id,
        user.id,
        "2020-01-01T00:00:00Z",
        &snapshot,
        "done"
    )
    .await
    .is_err());
    assert!(rg_db::ops::pr_review_ops::list_by_pr(&db, pr.id)
        .await
        .unwrap()
        .is_empty());
    let (first, second) = tokio::join!(
        close_with_comment(&db, pr.id, user.id, &expected, &snapshot, "done"),
        close_with_comment(&db, pr.id, user.id, &expected, &snapshot, "done")
    );
    let result = first.unwrap();
    second.unwrap();
    assert_eq!(result.0.state, "closed");
    close_with_comment(&db, pr.id, user.id, &expected, &snapshot, "done")
        .await
        .unwrap();
    assert!(
        close_with_comment(&db, pr.id, user.id, &expected, &snapshot, "different")
            .await
            .is_err()
    );
    assert_eq!(
        rg_db::ops::pr_review_ops::list_by_pr(&db, pr.id)
            .await
            .unwrap()
            .len(),
        1
    );
    let events = pr_event_ops::list_by_pr(&db, pr.id).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.event_type == "pull_request_closed")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.event_type == "review_comment")
            .count(),
        1
    );
    if url.starts_with("sqlite:") {
        let mut second = pr.clone().into_active_model();
        second.id = sea_orm::NotSet;
        second.number = Set(2);
        let second = second.insert(&db).await.unwrap();
        db.execute_unprepared("CREATE TRIGGER p1_fail_close BEFORE INSERT ON pr_events WHEN NEW.event_type = 'pull_request_closed' BEGIN SELECT RAISE(ABORT, 'injected failure'); END")
            .await.unwrap();
        assert!(close_with_comment(
            &db,
            second.id,
            user.id,
            &second.updated_at.to_rfc3339(),
            &serde_json::to_value(&second).unwrap(),
            "rollback"
        )
        .await
        .is_err());
        assert_eq!(
            pull_request::Entity::find_by_id(second.id)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .state,
            "open"
        );
        assert_eq!(
            rg_db::ops::pr_review_ops::list_by_pr(&db, pr.id)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(pr_event_ops::list_by_pr(&db, second.id)
            .await
            .unwrap()
            .is_empty());
    }
}
