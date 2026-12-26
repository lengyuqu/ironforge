//! Atomic issue close through the public API, including private targets.
mod common;
use common::{build_test_app_state, register_full, setup_test_db};
use reqwest::{Client, Method};
use serde_json::{json, Value};

async fn call(
    client: &Client,
    base: &str,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut req = client
        .request(method, format!("{base}/api/v1{path}"))
        .bearer_auth(token);
    if let Some(body) = body {
        req = req.json(&body);
    }
    let response = req.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn close_duplicate_comment_retry_reopen_and_private_target() {
    std::env::set_var("IRONFORGE_DISABLE_PERM_CACHE", "1");
    let (db, dir) = setup_test_db().await;
    let root = dir.path().join("repos");
    std::fs::create_dir_all(&root).unwrap();
    let app = rg_http::create_router_for_test(build_test_app_state(db, root));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (owner, _) = register_full(
        &base,
        "issue-close-owner",
        "issue-close-owner@example.invalid",
    )
    .await;
    let (other, _) = register_full(
        &base,
        "issue-close-other",
        "issue-close-other@example.invalid",
    )
    .await;
    let c = Client::new();
    for (token, name, private) in [(&owner, "source", false), (&other, "secret", true)] {
        assert_eq!(
            call(
                &c,
                &base,
                Method::POST,
                "/repos",
                token,
                Some(json!({"name":name,"is_private":private}))
            )
            .await
            .0,
            201
        );
    }
    let source = "/repos/issue-close-owner/source";
    let target = "/repos/issue-close-other/secret";
    assert_eq!(
        call(
            &c,
            &base,
            Method::POST,
            "/repos",
            &owner,
            Some(json!({"name":"owner-private", "is_private":true}))
        )
        .await
        .0,
        201
    );
    assert_eq!(
        call(
            &c,
            &base,
            Method::POST,
            "/repos/issue-close-owner/owner-private/issues",
            &owner,
            Some(json!({"title":"token-restricted"}))
        )
        .await
        .0,
        201
    );
    let first = call(
        &c,
        &base,
        Method::POST,
        &format!("{source}/issues"),
        &owner,
        Some(json!({"title":"source"})),
    )
    .await;
    let second = call(
        &c,
        &base,
        Method::POST,
        &format!("{source}/issues"),
        &owner,
        Some(json!({"title":"target"})),
    )
    .await;
    let secret = call(
        &c,
        &base,
        Method::POST,
        &format!("{target}/issues"),
        &other,
        Some(json!({"title":"secret"})),
    )
    .await;
    assert_eq!((first.0, second.0, secret.0), (201, 201, 201));
    let version = first.1["updated_at"].as_str().unwrap();
    let close_path = format!("{source}/issues/1/close");
    let limited = call(
        &c,
        &base,
        Method::POST,
        "/users/tokens",
        &owner,
        Some(
            json!({"name":"limited", "scopes":"repo:write", "repos":["issue-close-owner/source"]}),
        ),
    )
    .await;
    assert_eq!(limited.0, 201);
    let limited = limited.1["token"].as_str().unwrap();
    let restricted = json!({"expected_updated_at":version,"expected_snapshot":first.1.clone(),"reason":"duplicate","duplicate_of":{"owner":"issue-close-owner","repo":"owner-private","number":1},"comment":"must not post"});
    assert_eq!(
        call(
            &c,
            &base,
            Method::POST,
            &close_path,
            limited,
            Some(restricted)
        )
        .await
        .0,
        403
    );
    let hidden = json!({"expected_updated_at":version,"expected_snapshot":first.1.clone(),"reason":"duplicate","duplicate_of":{"owner":"issue-close-other","repo":"secret","number":1},"comment":"done"});
    assert_eq!(
        call(&c, &base, Method::POST, &close_path, &owner, Some(hidden))
            .await
            .0,
        404
    );
    let payload = json!({"expected_updated_at":version,"expected_snapshot":first.1.clone(),"reason":"duplicate","duplicate_of":{"owner":"issue-close-owner","repo":"source","number":2},"comment":"done"});
    let closed = call(
        &c,
        &base,
        Method::POST,
        &close_path,
        &owner,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(closed.0, 200, "{:?}", closed.1);
    assert_eq!(closed.1["close_reason"], "duplicate");
    assert_eq!(
        call(&c, &base, Method::POST, &close_path, &owner, Some(payload))
            .await
            .0,
        200
    );
    let comments = call(
        &c,
        &base,
        Method::GET,
        &format!("{source}/issues/1/comments"),
        &owner,
        None,
    )
    .await;
    assert_eq!(
        comments.1["data"]
            .as_array()
            .map(Vec::len)
            .or_else(|| comments.1.as_array().map(Vec::len)),
        Some(1)
    );
    assert_eq!(
        call(
            &c,
            &base,
            Method::POST,
            "/repos",
            &owner,
            Some(json!({"name":"destination", "is_private":true}))
        )
        .await
        .0,
        201
    );
    let moved = call(
        &c,
        &base,
        Method::POST,
        &format!("{source}/issues/2/transfer"),
        &owner,
        Some(json!({"new_owner":"issue-close-owner", "repo_name":"destination"})),
    )
    .await;
    assert_eq!(moved.0, 200, "{:?}", moved.1);
    let visible = call(
        &c,
        &base,
        Method::GET,
        &format!("{source}/issues/1"),
        &owner,
        None,
    )
    .await;
    assert_eq!(visible.1["duplicate_of"]["repo"], "destination");
    assert_eq!(visible.1["duplicate_of"]["number"], moved.1["number"]);
    let hidden = call(
        &c,
        &base,
        Method::GET,
        &format!("{source}/issues/1"),
        &other,
        None,
    )
    .await;
    assert_eq!(hidden.0, 200);
    assert!(hidden.1.get("duplicate_of").is_none());
    assert_eq!(
        call(
            &c,
            &base,
            Method::PATCH,
            &format!("{source}/issues/1"),
            &owner,
            Some(json!({"state":"open"}))
        )
        .await
        .0,
        200
    );
    let reopened = call(
        &c,
        &base,
        Method::GET,
        &format!("{source}/issues/1"),
        &owner,
        None,
    )
    .await;
    assert!(reopened.1.get("close_reason").is_none());
}
