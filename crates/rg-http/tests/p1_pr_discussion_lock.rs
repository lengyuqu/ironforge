//! Lock permission and discussion writes over the public HTTP API.
mod common;
use common::{build_test_app_state, register_full, setup_test_db};
use reqwest::{Client, Method};
use serde_json::{json, Value};

#[tokio::test]
async fn lock_blocks_reader_and_requested_reviewer_and_unlock_restores_access() {
    std::env::set_var("IRONFORGE_DISABLE_PERM_CACHE", "1");
    let (db, dir) = setup_test_db().await;
    let root = dir.path().join("repos");
    std::fs::create_dir_all(&root).unwrap();
    let app = rg_http::create_router_for_test(build_test_app_state(db, root));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let service = base.trim_end_matches("/api/v1");
    let (owner, _) = register_full(service, "lock-owner", "lock-owner@example.invalid").await;
    let (reader, _) = register_full(service, "lock-reader", "lock-reader@example.invalid").await;
    let client = Client::new();
    async fn call(
        client: &Client,
        base: &str,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut req = client
            .request(method, format!("{base}{path}"))
            .bearer_auth(token);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or(Value::Null))
    }
    macro_rules! call_owner {
        ($method:expr, $path:expr, $body:expr $(,)?) => {
            call(&client, &base, $method, $path, &owner, $body)
        };
    }
    assert_eq!(
        call_owner!(
            Method::POST,
            "/repos",
            Some(json!({"name":"test","auto_init":true}))
        )
        .await
        .0,
        201
    );
    let prefix = "/repos/lock-owner/test";
    assert_eq!(
        call_owner!(
            Method::POST,
            &format!("{prefix}/contents/a"),
            Some(json!({"content":"YQ==", "message":"a", "branch":"feature"}))
        )
        .await
        .0,
        200
    );
    let created = call_owner!(
        Method::POST,
        &format!("{prefix}/pulls"),
        Some(json!({"title":"PR", "head":"feature", "base":"main"})),
    )
    .await;
    assert_eq!(created.0, 201, "{:?}", created.1);
    let number = created.1["number"].as_i64().unwrap();
    let route = format!("{prefix}/pulls/{number}");
    assert_eq!(
        call_owner!(
            Method::POST,
            &format!("{route}/reviewers"),
            Some(json!({"username":"lock-reader"}))
        )
        .await
        .0,
        201
    );
    assert_eq!(
        call(
            &client,
            &base,
            Method::PUT,
            &format!("{route}/lock"),
            &reader,
            None
        )
        .await
        .0,
        403
    );
    assert_eq!(
        call_owner!(Method::PUT, &format!("{route}/lock"), None)
            .await
            .0,
        200
    );
    let repeat = call_owner!(Method::PUT, &format!("{route}/lock"), None).await;
    assert_eq!(repeat.1["changed"], false);
    for action in ["comment", "approve", "request_changes"] {
        let result = call(
            &client,
            &base,
            Method::POST,
            &format!("{route}/reviews"),
            &reader,
            Some(json!({"action":action,"body":"text"})),
        )
        .await;
        assert_eq!(result.0, 403, "{action}: {:?}", result.1);
        assert_eq!(result.1["error"]["code"], "DISCUSSION_LOCKED");
    }
    let inline = call(
        &client,
        &base,
        Method::POST,
        &format!("{route}/comments"),
        &reader,
        Some(json!({"path":"a", "line":1, "side":"RIGHT", "body":"text"})),
    )
    .await;
    assert_eq!(inline.0, 403);
    let reviews = call_owner!(Method::GET, &format!("{route}/reviews"), None).await;
    assert!(reviews.1.as_array().unwrap().is_empty());
    assert_eq!(
        call_owner!(Method::DELETE, &format!("{route}/lock"), None)
            .await
            .0,
        200
    );
    assert_eq!(
        call(
            &client,
            &base,
            Method::POST,
            &format!("{route}/reviews"),
            &reader,
            Some(json!({"action":"comment", "body":"text"}))
        )
        .await
        .0,
        201
    );
    let inline_after_unlock = call(
        &client,
        &base,
        Method::POST,
        &format!("{route}/comments"),
        &reader,
        Some(json!({"path":"a", "line":1, "side":"RIGHT", "body":"allowed"})),
    )
    .await;
    assert_eq!(inline_after_unlock.0, 201, "{:?}", inline_after_unlock.1);
    let snapshot = call_owner!(Method::GET, &route, None).await.1;
    let payload = json!({"expected_updated_at":snapshot["updated_at"], "expected_snapshot":snapshot, "comment":"closing"});
    let closed = call_owner!(
        Method::POST,
        &format!("{route}/close"),
        Some(payload.clone())
    )
    .await;
    assert_eq!(closed.0, 200, "{:?}", closed.1);
    assert_eq!(closed.1["state"], "closed");
    assert_eq!(
        call_owner!(Method::POST, &format!("{route}/close"), Some(payload))
            .await
            .0,
        200
    );
    let reviews = call_owner!(Method::GET, &format!("{route}/reviews"), None).await;
    assert_eq!(reviews.1.as_array().unwrap().len(), 3);
    assert_eq!(
        call_owner!(Method::POST, &format!("{prefix}/archive"), None)
            .await
            .0,
        200
    );
    assert_eq!(
        call_owner!(Method::PUT, &format!("{route}/lock"), None)
            .await
            .0,
        403
    );
}
