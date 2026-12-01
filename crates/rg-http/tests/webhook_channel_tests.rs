mod common;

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
