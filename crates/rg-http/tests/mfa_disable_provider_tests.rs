//! Turning MFA off must ask for the right proof for the account's sign-in
//! method, and must never accept the bare session.
//!
//! An account created by an SSO provider has no local password, so demanding one
//! made MFA a one-way door. The fix asks such an account for the second factor
//! itself — never for nothing: a stolen session must not be able to remove the
//! second factor.

mod common;

use common::spawn_test_app_with_db;

const JWT_SECRET: &str = "test-secret-key";

/// An account created by an identity provider: empty password hash,
/// `auth_provider = oauth2`.
async fn sso_user(db: &rg_db::DatabaseConnection, username: &str) -> (i64, String) {
    let user = rg_db::ops::user_ops::create_user(
        db,
        username,
        &format!("{username}@example.com"),
        "",
        username,
    )
    .await
    .expect("create sso user");
    let token = rg_core::auth::jwt::generate_token(user.id, &user.username, JWT_SECRET, 1, 0)
        .expect("mint session");
    (user.id, token)
}

/// Store a fresh TOTP secret and turn MFA on. Returns the base32 secret, which
/// is what an authenticator app would have been given.
async fn enable_totp(db: &rg_db::DatabaseConnection, user_id: i64) -> String {
    let (secret, _url, _qr) =
        rg_core::auth::totp::generate_secret("probe", "IronForge").expect("generate a secret");
    let enc_key = rg_core::auth::encryption::derive_key(JWT_SECRET);
    let stored = rg_core::auth::encryption::encrypt(&secret, &enc_key).expect("encrypt");
    rg_db::ops::user_ops::update_totp_secret(db, user_id, &stored)
        .await
        .expect("store the TOTP secret");
    rg_db::ops::user_ops::enable_mfa(db, user_id, "totp")
        .await
        .expect("enable mfa");
    secret
}

/// The code an authenticator would show right now for `secret`.
fn current_code(secret: &str) -> String {
    use totp_rs::Secret;
    let secret = Secret::try_from_base32(secret).expect("base32 secret");
    let totp = totp_rs::Builder::new()
        .with_secret(secret)
        .build()
        .expect("build a TOTP");
    totp.generate_current().to_string()
}

async fn disable(base: &str, token: &str, body: serde_json::Value) -> (u16, String) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/users/mfa/disable"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.text().await.unwrap_or_default())
}

/// A bare session must not remove the second factor.
#[tokio::test]
async fn an_sso_account_cannot_disable_mfa_with_only_a_session() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssomfa_bare").await;
    enable_totp(&db, user_id).await;

    for body in [
        serde_json::json!({}),
        serde_json::json!({ "password": "" }),
        serde_json::json!({ "code": "" }),
    ] {
        let (status, text) = disable(&base, &token, body.clone()).await;
        assert_eq!(status, 400, "{body} must be refused with a reason: {text}");
    }

    let user = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(user.mfa_enabled, "MFA must still be on");
}

/// A wrong code is a refusal, and it must not sign the user out.
#[tokio::test]
async fn a_wrong_code_is_refused_and_leaves_the_session_usable() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssomfa_wrong").await;
    enable_totp(&db, user_id).await;

    let (status, text) = disable(&base, &token, serde_json::json!({ "code": "000000" })).await;
    assert_eq!(status, 401, "a wrong code is a 401: {text}");

    // The session still works: a failed proof is not an expired session.
    let resp = reqwest::Client::new()
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the session must survive a wrong code");

    let user = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(user.mfa_enabled, "MFA must still be on");
}

/// The authenticator's current code turns MFA off, and the change revokes the
/// sessions issued before it.
#[tokio::test]
async fn a_valid_code_turns_mfa_off_and_revokes_older_sessions() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssomfa_ok").await;
    let secret = enable_totp(&db, user_id).await;

    let (status, text) = disable(
        &base,
        &token,
        serde_json::json!({ "code": current_code(&secret) }),
    )
    .await;
    assert_eq!(status, 200, "the right code turns MFA off: {text}");

    let user = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!user.mfa_enabled, "MFA is off");

    // The session that made the change is revoked with every other one: a
    // security-sensitive change re-authenticates.
    let resp = reqwest::Client::new()
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401, "older sessions are revoked");
}

/// An account with a local password still proves it with that password, and a
/// wrong one changes nothing.
#[tokio::test]
async fn a_local_account_needs_its_password() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, user_id) = common::register_full(&base, "localmfa", "localmfa@example.com").await;
    enable_totp(&db, user_id).await;

    let (status, text) = disable(&base, &token, serde_json::json!({ "password": "wrong" })).await;
    assert_eq!(status, 401, "a wrong password is refused: {text}");
    let user = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(user.mfa_enabled);

    // The registration password used by the test helper.
    let (status, text) =
        disable(&base, &token, serde_json::json!({ "password": "Qz7$wRtm" })).await;
    assert_eq!(status, 200, "the right password turns MFA off: {text}");
}
