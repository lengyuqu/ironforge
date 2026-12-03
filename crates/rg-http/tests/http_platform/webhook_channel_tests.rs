use crate::common;

use common::{create_repo, register_full, spawn_test_app_with_db};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

#[tokio::test]
async fn webhook_api_exposes_channel_metadata_but_never_destination_credentials() {
    let (base, _) = spawn_test_app_with_db().await;
    let (token, _) = register_full(&base, "channel-owner", "owner@example.test").await;
    create_repo(&base, &token, "hooks-demo").await;
    let client = Client::new();
    let endpoint = format!("{base}/api/v1/repos/channel-owner/hooks-demo/hooks");

    let created = client.post(&endpoint).bearer_auth(&token).json(&json!({
        "channel": "matrix",
        "url": "http://127.0.0.1:19080/rooms/opaque-room/send/m.room.message?proof=opaque-destination",
        "secret": "opaque-token-fixture",
        "events": [" Issues "],
        "active": false,
    })).send().await.unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let hook: Value = created.json().await.unwrap();
    let hook_url = format!("{endpoint}/{}", hook["id"]);

    let response = client
        .get(&hook_url)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    let queried: Value = response.error_for_status().unwrap().json().await.unwrap();
    let response = client
        .get(&endpoint)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    let listed: Value = response.error_for_status().unwrap().json().await.unwrap();
    let response = client
        .patch(&hook_url)
        .bearer_auth(&token)
        .json(&json!({ "active": false }))
        .send()
        .await
        .unwrap();
    let updated: Value = response.error_for_status().unwrap().json().await.unwrap();

    for response in [&hook, &queried, &listed[0], &updated] {
        assert_eq!(response["url"], "http://127.0.0.1:19080");
        assert_eq!(response["channel"], "matrix");
        assert_eq!(response["content_type"], "json");
        assert_eq!(response["events"], "issues");
        assert_eq!(response["secret"], Value::Null);
        assert_eq!(response["has_secret"], true);
    }

    let switched = client
        .patch(&hook_url)
        .bearer_auth(&token)
        .json(&json!({
            "url": "http://127.0.0.1:19081/rooms/new-room/send/m.room.message",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(switched.status(), StatusCode::BAD_REQUEST);
    assert!(!switched
        .text()
        .await
        .unwrap()
        .contains("opaque-token-fixture"));
}

#[tokio::test]
async fn a_webhook_test_records_one_sample_without_publishing_a_repo_event() {
    use axum::{
        extract::{Path, State},
        http::HeaderMap,
        routing::post,
        Json, Router,
    };
    use rg_db::ops::{background_job_ops, repo_event_ops};

    let (base, db) = spawn_test_app_with_db().await;
    let (owner, _) = register_full(&base, "test-hook-owner", "test-hook-owner@example.test").await;
    let (viewer, _) =
        register_full(&base, "test-hook-reader", "test-hook-reader@example.test").await;
    let repo_id = create_repo(&base, &owner, "delivery-test").await;
    create_repo(&base, &owner, "another-repository").await;

    let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let receiver = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/{target}",
            post(
                |Path(target): Path<String>,
                 State(sender): State<tokio::sync::mpsc::UnboundedSender<_>>,
                 headers: HeaderMap,
                 Json(payload): Json<Value>| async move {
                    sender.send((target, headers, payload)).unwrap();
                    StatusCode::SERVICE_UNAVAILABLE
                },
            ),
        )
        .with_state(sender);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = Client::new();
    let hooks = format!("{base}/api/v1/repos/test-hook-owner/delivery-test/hooks");
    let mut hook_ids = Vec::new();
    for (path, events) in [("selected", ["issues"]), ("other", ["push"])] {
        let response = client
            .post(&hooks)
            .bearer_auth(&owner)
            .json(&json!({
                "url": format!("{receiver}/{path}"),
                "channel": "gitea",
                "events": events,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        hook_ids.push(
            response.json::<Value>().await.unwrap()["id"]
                .as_i64()
                .unwrap(),
        );
    }
    let hook = hook_ids[0];
    let url = format!("{hooks}/{hook}/test");
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(viewer)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN,
    );
    let wrong_repo =
        format!("{base}/api/v1/repos/test-hook-owner/another-repository/hooks/{hook}/test");
    assert_eq!(
        client
            .post(wrong_repo)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND,
    );
    let request = || {
        client
            .post(&url)
            .bearer_auth(&owner)
            .header("Idempotency-Key", "one-sample")
    };
    let response = request().send().await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let delivery: Value = response.json().await.unwrap();
    assert_eq!(delivery["webhook_id"], hook);
    assert_eq!(delivery["event"], "webhook.test");
    assert_eq!(delivery["response_status"], 503);
    let (target, headers, sample) =
        tokio::time::timeout(std::time::Duration::from_secs(3), received.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(target, "selected");
    assert_eq!(headers["X-IronForge-Test"], "true");
    assert_eq!(headers["X-Gitea-Event"], "push");
    assert_eq!(sample["test"], true);
    assert_eq!(sample["ref"], "refs/heads/main");
    assert_eq!(
        sample["repository"]["full_name"],
        "test-hook-owner/delivery-test"
    );

    let repeat = request().send().await.unwrap();
    assert_eq!(repeat.headers()["Idempotent-Replay"], "true");
    assert_eq!(repeat.json::<Value>().await.unwrap(), delivery);
    let history: Vec<Value> = client
        .get(format!("{hooks}/{hook}/deliveries"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history.as_slice(), std::slice::from_ref(&delivery));
    let replay = format!("{hooks}/{hook}/deliveries/{}/redeliver", delivery["id"]);
    assert_eq!(
        client
            .post(replay)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST,
    );

    assert!(client
        .patch(format!("{hooks}/{hook}"))
        .bearer_auth(&owner)
        .json(&json!({"active": false}))
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    assert_eq!(
        client
            .post(url)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST,
    );
    assert!(repo_event_ops::list_after(&db, repo_id, 0, &[], 10)
        .await
        .unwrap()
        .is_empty());
    assert!(background_job_ops::list_by_status(&db, "pending", 10)
        .await
        .unwrap()
        .is_empty());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), received.recv())
            .await
            .is_err()
    );
    server.abort();
}
