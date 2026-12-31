//! A successful SSO token refresh must persist the new tokens.
//!
//! The handler used to look the caller's link up by `(provider, "")` — an empty
//! provider user id that matches no row — so the refresh succeeded upstream and
//! the new tokens were thrown away. These tests run against a local mock
//! identity provider, so the success path (not just 401/404) is exercised:
//! rotation, the no-rotation case, and the stored row after each.

mod common;

use axum::{routing::post, Json, Router};
use common::spawn_test_app_on_env_db;
use sea_orm::{ActiveModelTrait, Set};
use std::sync::{Arc, Mutex};

const JWT_SECRET: &str = "test-secret-key";

/// A local identity provider's token endpoint. `answers` is consumed in order;
/// `seen` records the `refresh_token` of each request so rotation is observable.
async fn mock_provider(answers: Vec<serde_json::Value>) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let queue = Arc::new(Mutex::new(answers));

    let app = Router::new().route(
        "/token",
        post(move |body: String| {
            let recorded = recorded.clone();
            let queue = queue.clone();
            async move {
                // form-encoded: grant_type=refresh_token&refresh_token=...
                let presented = body
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("refresh_token="))
                    .unwrap_or("")
                    .to_string();
                recorded.lock().unwrap().push(presented);
                let next = queue.lock().unwrap().remove(0);
                Json(next)
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

/// A discovery document pointing the refresh at `base`.
async fn mock_discovery(base: String) -> String {
    let token_endpoint = format!("{base}/token");
    let app = Router::new().route(
        "/.well-known/openid-configuration",
        axum::routing::get(move || {
            let token_endpoint = token_endpoint.clone();
            async move {
                Json(serde_json::json!({
                    "authorization_endpoint": "http://127.0.0.1:1/authorize",
                    "token_endpoint": token_endpoint,
                    // Required by the discovery document shape the client parses.
                    "userinfo_endpoint": "http://127.0.0.1:1/userinfo",
                    "issuer": "http://127.0.0.1:1",
                    "jwks_uri": "http://127.0.0.1:1/jwks",
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/.well-known/openid-configuration")
}

fn encrypt(value: &str) -> String {
    let key = rg_core::auth::encryption::derive_key(JWT_SECRET);
    rg_core::auth::encryption::encrypt(value, &key).expect("encrypt")
}

fn decrypt(value: &str) -> String {
    let key = rg_core::auth::encryption::derive_key(JWT_SECRET);
    rg_core::auth::encryption::decrypt(value, &key).expect("decrypt")
}

/// An OIDC provider row pointing at the local mock, and a user whose link holds
/// the old tokens.
async fn seed(
    db: &rg_db::DatabaseConnection,
    slug: &str,
    discovery_url: &str,
    old_access: &str,
    old_refresh: &str,
) -> (i64, String) {
    let now = chrono::Utc::now();
    rg_db::entities::sso_provider::ActiveModel {
        name: Set("Mock IdP".to_string()),
        slug: Set(slug.to_string()),
        provider_type: Set("oidc".to_string()),
        client_id: Set(Some("client-id".to_string())),
        client_secret_enc: Set(Some(encrypt("client-secret"))),
        discovery_url: Set(Some(discovery_url.to_string())),
        enabled: Set(true),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert the provider");

    let user =
        rg_db::ops::user_ops::create_user(db, slug, &format!("{slug}@example.com"), "", slug)
            .await
            .expect("create the sso user");
    let token = rg_core::auth::jwt::generate_token(user.id, &user.username, JWT_SECRET, 1, 0)
        .expect("mint a session");

    rg_db::ops::oauth_account_ops::upsert(
        db,
        user.id,
        slug,
        "provider-uid",
        "someone",
        "someone@example.com",
        Some(&encrypt(old_access)),
        Some(&encrypt(old_refresh)),
        None,
    )
    .await
    .expect("link the provider");

    (user.id, token)
}

async fn refresh(base: &str, token: &str, slug: &str) -> (u16, String) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/auth/sso/{slug}/refresh"))
        .bearer_auth(token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.text().await.unwrap_or_default())
}

async fn stored(db: &rg_db::DatabaseConnection, user_id: i64, slug: &str) -> (String, String) {
    let accounts = rg_db::ops::oauth_account_ops::find_by_user_id(db, user_id)
        .await
        .unwrap();
    let account = accounts
        .iter()
        .find(|a| a.provider == slug)
        .expect("the link is still there");
    (
        decrypt(account.access_token.as_deref().expect("an access token")),
        decrypt(account.refresh_token.as_deref().expect("a refresh token")),
    )
}

/// A refresh that returns a new refresh token rotates BOTH stored tokens.
#[tokio::test]
async fn a_successful_refresh_persists_the_new_tokens() {
    let slug = "refresh-rotates";
    let (base, db) = spawn_test_app_on_env_db().await;
    let (provider_base, seen) = mock_provider(vec![
        serde_json::json!({
            "access_token": "new-access",
            "refresh_token": "new-refresh",
            "expires_in": 3600,
        }),
        serde_json::json!({
            "access_token": "subsequent-access",
            "expires_in": 3600,
        }),
    ])
    .await;
    let discovery = mock_discovery(provider_base).await;

    let (user_id, token) = seed(&db, slug, &discovery, "old-access", "old-refresh").await;

    let (status, text) = refresh(&base, &token, slug).await;
    assert_eq!(status, 200, "the refresh must succeed: {text}");

    // The provider saw the stored refresh token.
    assert_eq!(seen.lock().unwrap().as_slice(), ["old-refresh"]);

    // The database holds the NEW tokens: this is the assertion the bug broke.
    let (access, refresh_token) = stored(&db, user_id, slug).await;
    assert_eq!(access, "new-access", "the access token must be stored");
    assert_eq!(
        refresh_token, "new-refresh",
        "the rotated refresh token must be stored"
    );

    assert_eq!(refresh(&base, &token, slug).await.0, 200);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["old-refresh", "new-refresh"]
    );
    assert_eq!(
        stored(&db, user_id, slug).await,
        ("subsequent-access".into(), "new-refresh".into())
    );
    let links = rg_db::ops::oauth_account_ops::find_by_user_id(&db, user_id)
        .await
        .unwrap();
    assert!(links[0].token_expires_at.unwrap() > chrono::Utc::now());
}

/// When the provider does not rotate, the stored refresh token must be kept:
/// writing NULL would leave the link unable to refresh again.
#[tokio::test]
async fn a_refresh_without_a_new_refresh_token_keeps_the_old_one() {
    let slug = "refresh-keeps";
    let (base, db) = spawn_test_app_on_env_db().await;
    let (provider_base, _seen) = mock_provider(vec![serde_json::json!({
        "access_token": "rotated-access",
        "expires_in": 3600,
    })])
    .await;
    let discovery = mock_discovery(provider_base).await;

    let (user_id, token) = seed(&db, slug, &discovery, "old-access", "keep-me").await;

    let (status, text) = refresh(&base, &token, slug).await;
    assert_eq!(status, 200, "{text}");

    let (access, refresh_token) = stored(&db, user_id, slug).await;
    assert_eq!(access, "rotated-access");
    assert_eq!(
        refresh_token, "keep-me",
        "an unrotated refresh token must survive"
    );
}

/// A provider that refuses the refresh must not change the stored tokens.
#[tokio::test]
async fn a_refused_refresh_leaves_the_stored_tokens_alone() {
    let slug = "refresh-refused";
    let (base, db) = spawn_test_app_on_env_db().await;

    // A token endpoint that answers 400.
    let app = Router::new().route(
        "/token",
        post(|| async { (axum::http::StatusCode::BAD_REQUEST, "nope") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let discovery = mock_discovery(format!("http://{addr}")).await;

    let (user_id, token) = seed(&db, slug, &discovery, "old-access", "old-refresh").await;

    let (status, _text) = refresh(&base, &token, slug).await;
    assert_eq!(status, 400, "an upstream refusal is a 400");

    let (access, refresh_token) = stored(&db, user_id, slug).await;
    assert_eq!(access, "old-access", "nothing was written");
    assert_eq!(refresh_token, "old-refresh");
}

#[tokio::test]
async fn refresh_cannot_restore_an_oauth_link_unlinked_during_the_provider_request() {
    use tokio::sync::Notify;

    let (base, db) = spawn_test_app_on_env_db().await;
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let app = Router::new().route(
        "/token",
        post({
            let entered = entered.clone();
            let resume = resume.clone();
            move || {
                let entered = entered.clone();
                let resume = resume.clone();
                async move {
                    entered.notify_one();
                    resume.notified().await;
                    Json(serde_json::json!({"access_token":"replacement-access"}))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let discovery = mock_discovery(format!("http://{addr}")).await;
    let slug = "refresh-unlinked";
    let (user_id, token) = seed(&db, slug, &discovery, "old-access", "old-refresh").await;
    let now = chrono::Utc::now();
    rg_db::entities::sso_provider::ActiveModel {
        name: Set("Second provider".into()),
        slug: Set("refresh-backup".into()),
        provider_type: Set("oidc".into()),
        client_id: Set(Some("fixture-client".into())),
        discovery_url: Set(Some(discovery)),
        enabled: Set(true),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    rg_db::ops::oauth_account_ops::upsert(
        &db,
        user_id,
        "refresh-backup",
        "secondary-uid",
        "backup",
        "refresher@example.com",
        None,
        None,
        None,
    )
    .await
    .unwrap();

    let ongoing = tokio::spawn({
        let base = base.clone();
        let token = token.clone();
        async move { refresh(&base, &token, slug).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    let response = reqwest::Client::new()
        .delete(format!("{base}/api/v1/auth/sso/{slug}/unlink"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    resume.notify_one();
    assert_eq!(ongoing.await.unwrap().0, 409);

    let links = rg_db::ops::oauth_account_ops::find_by_user_id(&db, user_id)
        .await
        .unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].provider, "refresh-backup");
}
