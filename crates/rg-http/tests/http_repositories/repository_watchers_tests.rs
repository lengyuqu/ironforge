use crate::common;

use common::{create_repo, register_full, spawn_test_app_with_db};
use reqwest::StatusCode;
use sea_orm::{sea_query::Expr, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

#[tokio::test]
async fn lists_and_notifies_only_active_watchers() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner, owner_id) = register_full(&base, "watch-owner", "watch-owner@example.com").await;
    let (watcher, watcher_id) =
        register_full(&base, "watch-reader", "watch-reader@example.com").await;
    let (muted, _) = register_full(&base, "watch-muted", "watch-muted@example.com").await;
    let (removed, _) = register_full(&base, "watch-removed", "watch-removed@example.com").await;
    let repo_id = create_repo(&base, &owner, "observed").await;
    let repo_url = format!("{base}/api/v1/repos/watch-owner/observed");
    let client = reqwest::Client::new();

    for (token, state) in [
        (&owner, "watching"),
        (&watcher, "watching"),
        (&muted, "ignoring"),
        (&removed, "watching"),
    ] {
        let status = client
            .put(format!("{repo_url}/watch"))
            .bearer_auth(token)
            .json(&json!({ "state": state }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::OK);
    }
    let status = client
        .delete(format!("{repo_url}/watch"))
        .bearer_auth(removed)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::OK);

    // Coarse timestamp storage still gives repeatable page boundaries.
    {
        use rg_db::entities::repo_watch::{Column, Entity};
        Entity::update_many()
            .filter(Column::RepoId.eq(repo_id))
            .col_expr(Column::UpdatedAt, Expr::value(chrono::Utc::now()))
            .exec(&db)
            .await
            .unwrap();
    }
    for (page, expected) in [(1, "watch-reader"), (2, "watch-owner")] {
        let response = client
            .get(format!("{repo_url}/watchers?page={page}&per_page=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["pagination"]["total"], 2);
        let rows = body["data"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["username"], expected);
        assert!(rows[0].get("watch_state").is_none());
        assert!(rows[0].get("email").is_none());
    }

    let title = "Milestone notification to active watchers";
    rg_core::notification::notify_watchers(&db, repo_id, "", title, "milestone", None)
        .await
        .unwrap();
    use rg_db::entities::notification::{Column, Entity};
    let mut notified: Vec<_> = Entity::find()
        .filter(Column::Title.eq(title))
        .all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|notification| notification.user_id)
        .collect();
    notified.sort_unstable();
    assert_eq!(notified, [owner_id, watcher_id]);
}

#[tokio::test]
async fn private_watchers_are_visible_to_repository_readers() {
    let (base, _) = spawn_test_app_with_db().await;
    let (owner, _) = register_full(&base, "private-owner", "private-owner@example.com").await;
    let (other, _) = register_full(&base, "private-guest", "private-guest@example.com").await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner)
        .json(&json!({ "name": "private-watch", "is_private": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);

    let url = format!("{base}/api/v1/repos/private-owner/private-watch/watchers");
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(other), StatusCode::FORBIDDEN),
        (Some(owner), StatusCode::OK),
    ] {
        let mut request = client.get(&url);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        assert_eq!(request.send().await.unwrap().status(), expected);
    }
}
