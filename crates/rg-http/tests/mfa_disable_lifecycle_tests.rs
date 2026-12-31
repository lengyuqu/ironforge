mod common;

use axum::{
    routing::{get, post},
    Json, Router,
};
use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, Response, StatusCode};
use sea_orm::{ActiveModelTrait, Set};
use serde_json::{json, Value};

fn client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn body(response: Response, expected: StatusCode) -> Value {
    let status = response.status();
    let data = response.json::<Value>().await.unwrap();
    assert_eq!(status, expected, "{data}");
    data
}

fn cookie(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|header| {
            let pair = header.to_str().unwrap().split(';').next().unwrap();
            let (key, value) = pair.split_once('=').unwrap();
            (key == name && !value.is_empty()).then(|| pair.to_string())
        })
}

async fn backup(client: &Client, base: &str, token: &str) -> Value {
    let response = client
        .get(format!("{base}/api/v1/users/mfa/backup"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    body(response, StatusCode::OK).await
}

async fn setup(client: &Client, base: &str, token: &str, status: StatusCode) -> Value {
    let response = client
        .post(format!("{base}/api/v1/users/mfa/setup"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    body(response, status).await
}

fn authenticator_code(secret: &str) -> String {
    totp_rs::Builder::new()
        .with_secret(totp_rs::Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap()
        .generate_current()
        .to_string()
}

async fn enable(client: &Client, base: &str, token: &str, secret: &str) -> Value {
    let response = client
        .post(format!("{base}/api/v1/users/mfa/enable"))
        .bearer_auth(token)
        .json(&json!({"code": authenticator_code(secret)}))
        .send()
        .await
        .unwrap();
    body(response, StatusCode::OK).await
}

async fn disable(client: &Client, base: &str, token: &str, proof: Value) -> Response {
    client
        .post(format!("{base}/api/v1/users/mfa/disable"))
        .bearer_auth(token)
        .json(&proof)
        .send()
        .await
        .unwrap()
}

async fn me(client: &Client, base: &str, token: &str) -> Response {
    client
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
}

async fn local_login(client: &Client, base: &str, login: &str) -> Response {
    client
        .post(format!("{base}/api/v1/users/login"))
        .json(&json!({"login": login, "password": "Qz7$wRtm"}))
        .send()
        .await
        .unwrap()
}

async fn assert_discarded(db: &rg_db::DatabaseConnection, user_id: i64) {
    let user = rg_db::ops::user_ops::find_by_id(db, user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!user.mfa_enabled);
    assert!(user.totp_secret.is_none());
    assert!(user.mfa_type.is_none());
    assert_eq!(user.token_version, 1);
    assert!(rg_db::ops::mfa_backup_code_ops::list_codes(db, user_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn local_password_disable_revokes_sessions_and_allows_reenrollment() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let client = client();
    let username = "local_mfa_lifecycle";
    let (token, user_id) = register_full(&base, username, "local_mfa_lifecycle@example.com").await;
    let profile = body(me(&client, &base, &token).await, StatusCode::OK).await;
    assert_eq!(profile["has_local_password"], true);
    assert_eq!(profile["auth_provider"], "local");

    let pending = setup(&client, &base, &token, StatusCode::OK).await;
    let secret = pending["secret"].as_str().unwrap();
    enable(&client, &base, &token, secret).await;
    setup(&client, &base, &token, StatusCode::CONFLICT).await;
    let status = backup(&client, &base, &token).await;
    assert_eq!(status["enabled"], true);
    assert_eq!(status["total"], 8);

    let response = disable(
        &client,
        &base,
        &token,
        json!({"code": authenticator_code(secret)}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = disable(
        &client,
        &base,
        &token,
        json!({"password": "wrong-password"}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(me(&client, &base, &token).await.status(), StatusCode::OK);
    assert_eq!(backup(&client, &base, &token).await["enabled"], true);

    let response = disable(&client, &base, &token, json!({"password": "Qz7$wRtm"})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let cleared = response
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cleared.starts_with("ironforge_token=;") && cleared.contains("Max-Age=0"));
    assert_discarded(&db, user_id).await;
    assert_eq!(
        me(&client, &base, &token).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let login = body(local_login(&client, &base, username).await, StatusCode::OK).await;
    assert_ne!(login["mfa_required"], true);
    let new_token = login["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .unwrap();
    let status = backup(&client, &base, new_token).await;
    assert_eq!(status["enabled"], false);
    assert_eq!(status["total"], 0);
    let pending = setup(&client, &base, new_token, StatusCode::OK).await;
    let new_secret = pending["secret"].as_str().unwrap();
    assert_ne!(new_secret, secret);
    enable(&client, &base, new_token, new_secret).await;
    let login = local_login(&client, &base, username).await;
    assert!(cookie(&login, "ironforge_token").is_none());
    assert!(cookie(&login, "ironforge_mfa_challenge").is_some());
    let login = body(login, StatusCode::OK).await;
    assert_eq!(login["mfa_required"], true);
    assert_eq!(backup(&client, &base, new_token).await["total"], 8);
}

async fn start_oidc(db: &rg_db::DatabaseConnection) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = format!("http://{}", listener.local_addr().unwrap());
    let discovery_url = format!("{provider}/discovery");
    let app = Router::new()
        .route(
            "/discovery",
            get(move || async move {
                Json(json!({
                    "authorization_endpoint": format!("{provider}/authorize"),
                    "token_endpoint": format!("{provider}/token"),
                    "userinfo_endpoint": format!("{provider}/userinfo"),
                }))
            }),
        )
        .route(
            "/token",
            post(|| async { Json(json!({"access_token": "fixture-access"})) }),
        )
        .route(
            "/userinfo",
            get(|| async {
                Json(json!({
                    "sub": "fixture-mfa-user",
                    "email": "oidc_mfa_lifecycle@example.com",
                    "preferred_username": "oidc_mfa_lifecycle",
                }))
            }),
        );

    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let now = chrono::Utc::now();
    rg_db::entities::sso_provider::ActiveModel {
        name: Set("MFA test provider".into()),
        slug: Set("mfa-test-provider".into()),
        provider_type: Set("oidc".into()),
        client_id: Set(Some("fixture-id".into())),
        discovery_url: Set(Some(discovery_url)),
        enabled: Set(true),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn oidc_login(client: &Client, base: &str) -> Response {
    let authorize = format!("{base}/api/v1/auth/sso/mfa-test-provider");
    let response = client.get(&authorize).send().await.unwrap();
    assert!(response.status().is_redirection());
    let redirect = reqwest::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    let state = redirect
        .query_pairs()
        .find(|(key, _)| key == "state")
        .unwrap()
        .1;
    let state_cookie = cookie(&response, "ironforge_sso_state").unwrap();
    let verifier_cookie = cookie(&response, "ironforge_sso_code_verifier").unwrap();
    let callback = client
        .get(format!("{authorize}/callback"))
        .query(&[("state", state.as_ref()), ("code", "fixture-grant")])
        .header("cookie", format!("{state_cookie}; {verifier_cookie}"))
        .send()
        .await
        .unwrap();
    assert!(callback.status().is_redirection());
    callback
}

fn session(response: &Response) -> String {
    cookie(response, "ironforge_token")
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_string()
}

#[tokio::test]
async fn oidc_account_can_use_totp_and_backup_proofs_across_two_enrollments() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let client = client();
    start_oidc(&db).await;
    let token = session(&oidc_login(&client, &base).await);
    let profile = body(me(&client, &base, &token).await, StatusCode::OK).await;
    let user_id = profile["id"].as_i64().unwrap();
    assert_eq!(profile["has_local_password"], false);
    assert_eq!(profile["auth_provider"], "oauth2");

    let pending = setup(&client, &base, &token, StatusCode::OK).await;
    let secret = pending["secret"].as_str().unwrap();
    enable(&client, &base, &token, secret).await;
    for proof in [json!({}), json!({"password": ""})] {
        assert_eq!(
            disable(&client, &base, &token, proof).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        disable(&client, &base, &token, json!({"code": "invalid"}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(me(&client, &base, &token).await.status(), StatusCode::OK);

    let success = disable(
        &client,
        &base,
        &token,
        json!({"code": authenticator_code(secret)}),
    )
    .await;
    assert_eq!(success.status(), StatusCode::OK);
    assert_discarded(&db, user_id).await;
    assert_eq!(
        me(&client, &base, &token).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let new_token = session(&oidc_login(&client, &base).await);
    assert_eq!(backup(&client, &base, &new_token).await["enabled"], false);
    let pending = setup(&client, &base, &new_token, StatusCode::OK).await;
    let codes = enable(
        &client,
        &base,
        &new_token,
        pending["secret"].as_str().unwrap(),
    )
    .await;
    let response = oidc_login(&client, &base).await;
    assert_eq!(
        response.headers()["location"],
        "/login?sso_mfa_required=1&username=oidc_mfa_lifecycle"
    );
    assert!(cookie(&response, "ironforge_token").is_none());
    let challenge = cookie(&response, "ironforge_mfa_challenge").unwrap();
    let verification = client
        .post(format!("{base}/api/v1/users/mfa/verify"))
        .header("cookie", challenge)
        .json(&json!({
            "username": "oidc_mfa_lifecycle", "code": codes["backup_codes"][0], "backup": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(verification.status(), StatusCode::OK);
    let verified = session(&verification);
    let proof = json!({"code": codes["backup_codes"][1], "backup": true});

    let (first, second) = tokio::join!(
        disable(&client, &base, &verified, proof.clone()),
        disable(&client, &base, &new_token, proof),
    );
    let mut statuses = [first.status().as_u16(), second.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 401]);
    let final_token = session(&oidc_login(&client, &base).await);
    let status = backup(&client, &base, &final_token).await;
    assert_eq!(status["enabled"], false);
    assert_eq!(status["total"], 0);
    assert!(rg_db::ops::mfa_backup_code_ops::list_codes(&db, user_id)
        .await
        .unwrap()
        .is_empty());
}
