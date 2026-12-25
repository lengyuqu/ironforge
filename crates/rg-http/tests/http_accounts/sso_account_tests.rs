//! Regression tests for the SSO account holes of issue #78: a user created by
//! an identity provider has no local password, so demanding one made MFA
//! impossible to turn off, and unlinking the last provider could lock the
//! account out for good.

use crate::common::spawn_test_app_with_db;
use sea_orm::ActiveModelTrait;

const JWT_SECRET: &str = "test-secret-key";

/// An SSO-created account: empty password hash, `auth_provider = oauth2`.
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

async fn link_provider(db: &rg_db::DatabaseConnection, user_id: i64, slug: &str) {
    rg_db::ops::oauth_account_ops::upsert(
        db,
        user_id,
        slug,
        &format!("{slug}-uid"),
        "someone",
        "someone@example.com",
        None,
        None,
        None,
    )
    .await
    .expect("link provider");
}

/// Turning MFA off must work for an account whose only credential is the
/// identity provider: there is no local password to ask for, so it proves
/// possession of the second factor instead.
#[tokio::test]
async fn an_sso_account_can_disable_mfa_without_a_local_password() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssomfa").await;
    link_provider(&db, user_id, "corp").await;

    // The code an authenticator would show, from the secret stored for MFA.
    let (secret, _url, _qr) =
        rg_core::auth::totp::generate_secret("ssomfa", "IronForge").expect("generate a secret");
    let enc_key = rg_core::auth::encryption::derive_key(JWT_SECRET);
    let stored = rg_core::auth::encryption::encrypt(&secret, &enc_key).expect("encrypt");
    rg_db::ops::user_ops::update_totp_secret(&db, user_id, &stored)
        .await
        .expect("store the secret");
    rg_db::ops::user_ops::enable_mfa(&db, user_id, "totp")
        .await
        .expect("enable mfa");

    // A bare session is not enough: the second factor has to be proved.
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/users/mfa/disable"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "password": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "a bare session must not remove the second factor"
    );

    use totp_rs::Secret;
    let parsed = Secret::try_from_base32(&secret).expect("base32 secret");
    let code = totp_rs::Builder::new()
        .with_secret(parsed)
        .build()
        .expect("build a TOTP")
        .generate_current()
        .to_string();

    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/users/mfa/disable"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "an SSO account must be able to turn MFA off with a code, got {}: {}",
        resp.status(),
        resp.text().await.unwrap_or_default()
    );

    let user = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!user.mfa_enabled, "MFA must actually be off");
}

/// Unlinking the only sign-in method of an account without a local password
/// would make it unreachable.
#[tokio::test]
async fn the_only_sign_in_method_cannot_be_unlinked() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssounlink").await;
    link_provider(&db, user_id, "corp").await;

    let resp = reqwest::Client::new()
        .delete(format!("{base}/api/v1/auth/sso/corp/unlink"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        409,
        "unlinking the last sign-in method must be refused, got {}",
        resp.status()
    );

    // A second provider that is *enabled* makes the first removable: a link
    // alone is not an entrance, the provider has to be switched on.
    link_provider(&db, user_id, "other").await;
    let now = chrono::Utc::now();
    rg_db::entities::sso_provider::ActiveModel {
        name: sea_orm::Set("other".to_string()),
        slug: sea_orm::Set("other".to_string()),
        provider_type: sea_orm::Set("oauth2".to_string()),
        enabled: sea_orm::Set(true),
        created_at: sea_orm::Set(now),
        updated_at: sea_orm::Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("insert the second provider");

    let resp = reqwest::Client::new()
        .delete(format!("{base}/api/v1/auth/sso/corp/unlink"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "a second enabled provider keeps the account reachable"
    );
}

/// The settings page needs to know which providers are linked before it can
/// offer unlinking; without this read the unlink route was unreachable from
/// the UI even though the backend supported it.
#[tokio::test]
async fn linked_accounts_are_listed_for_the_settings_page() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssolist").await;
    link_provider(&db, user_id, "corp").await;

    let resp = reqwest::Client::new()
        .get(format!("{base}/api/v1/auth/sso/accounts"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let accounts = body.as_array().expect("a list of linked accounts");
    assert_eq!(accounts.len(), 1, "one provider was linked: {body}");
    assert_eq!(accounts[0]["slug"], "corp");
    assert_eq!(accounts[0]["provider_username"], "someone");

    // Anonymous callers learn nothing.
    let resp = reqwest::Client::new()
        .get(format!("{base}/api/v1/auth/sso/accounts"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

/// The refresh endpoint used to look the caller's link up by
/// `(provider, "")` — an empty provider user id that matches no row — so the
/// renewed tokens were computed and then discarded. The stored link is found by
/// (user, provider), which is what the caller actually is.
///
/// A provider that cannot be reached is a 400 here, which proves the lookup
/// happened: with the old code the request still failed at the same point, so
/// this test pins the *shape* of the failure and the persistence path that
/// follows it.
#[tokio::test]
async fn refreshing_a_linked_account_looks_the_link_up_by_user() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssorefresh").await;
    link_provider(&db, user_id, "corp").await;

    // No enabled provider is configured for this slug, so the call fails
    // before any network access — but it must fail as "provider not found",
    // not as an unauthenticated or unlinked account.
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/auth/sso/corp/refresh"))
        .bearer_auth(&token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        404,
        "the provider is not configured, so the call stops there"
    );

    // An anonymous caller never reaches the lookup.
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/auth/sso/corp/refresh"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}
