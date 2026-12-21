use crate::common::{register_full, spawn_test_app};
use reqwest::Client;
use serde_json::{json, Value};

#[tokio::test]
async fn device_grant_requires_a_human_and_can_only_be_redeemed_once() {
    let base = spawn_test_app().await;
    let (jwt, uid) = register_full(&base, "deviceuser", "dev@example.test").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let start = || {
        client
            .post(format!("{api}/oauth/device/code"))
            .form(&[("client_id", "ifg")])
    };
    let confirm = |code: &str, approve: bool| {
        client
            .post(format!("{api}/oauth/device/confirm"))
            .json(&json!({"user_code":code,"approve":approve}))
    };
    let poll = |code: &str| {
        client.post(format!("{api}/oauth/token")).form(&[
            ("client_id", "ifg"),
            ("device_code", code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
    };
    let grant = start().send().await.unwrap();
    assert_eq!(grant.headers()["cache-control"], "no-store");
    let grant: Value = grant.json().await.unwrap();
    let code = grant["user_code"].as_str().unwrap();
    let device = grant["device_code"].as_str().unwrap();
    let second: Value = start().send().await.unwrap().json().await.unwrap();
    let denied = second["user_code"].as_str().unwrap();
    assert_eq!(confirm(code, true).send().await.unwrap().status(), 401);
    assert_eq!(
        confirm(code, true)
            .bearer_auth(&jwt)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        confirm(code, true)
            .bearer_auth(&jwt)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        confirm(denied, false)
            .bearer_auth(&jwt)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    tokio::time::sleep(std::time::Duration::from_secs(
        grant["interval"].as_u64().unwrap(),
    ))
    .await;
    let result = poll(device).send().await.unwrap();
    assert_eq!(result.headers()["cache-control"], "no-store");
    let result: Value = result.json().await.unwrap();
    let token = result["access_token"].as_str().unwrap();
    let again: Value = poll(device).send().await.unwrap().json().await.unwrap();
    assert_eq!(again["error"], "expired_token");
    let refused: Value = poll(second["device_code"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(refused["error"], "access_denied");
    let me = || client.get(format!("{api}/users/me")).bearer_auth(token);
    assert_eq!(
        me().send().await.unwrap().json::<Value>().await.unwrap()["id"],
        uid
    );
    let third: Value = start().send().await.unwrap().json().await.unwrap();
    assert_eq!(
        confirm(third["user_code"].as_str().unwrap(), true)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let tokens: Value = client
        .get(format!("{api}/users/tokens"))
        .bearer_auth(&jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = tokens[0]["id"].as_i64().unwrap();
    assert!(client
        .delete(format!("{api}/users/tokens/{id}"))
        .bearer_auth(&jwt)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    assert_eq!(me().send().await.unwrap().status(), 401);
}
