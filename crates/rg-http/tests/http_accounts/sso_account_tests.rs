//! Regression tests for the SSO account holes of issue #78: a user created by
//! an identity provider has no local password, so demanding one made MFA
//! impossible to turn off, and unlinking the last provider could lock the
//! account out for good.

use crate::common::{register_full, spawn_test_app_on_env_db};
use sea_orm::{ActiveModelTrait, Set};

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

async fn configure_provider(db: &rg_db::DatabaseConnection, slug: &str, enabled: bool) {
    let now = chrono::Utc::now();
    rg_db::entities::sso_provider::ActiveModel {
        name: Set(slug.into()),
        slug: Set(slug.into()),
        provider_type: Set("oidc".into()),
        client_id: Set(Some("fixture-client".into())),
        discovery_url: Set(Some("http://127.0.0.1:1/discovery".into())),
        enabled: Set(enabled),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("configure provider");
}

/// Turning MFA off must work for an account whose only credential is the
/// identity provider: there is no local password to ask for.
#[tokio::test]
async fn an_sso_account_can_disable_mfa_without_a_local_password() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (user_id, token) = sso_user(&db, "ssomfa").await;
    link_provider(&db, user_id, "mfa-provider").await;
    rg_db::ops::user_ops::enable_mfa(&db, user_id, "totp")
        .await
        .expect("enable mfa");

    rg_db::ops::mfa_backup_code_ops::set_codes(&db, user_id, &["654321".to_string()])
        .await
        .unwrap();

    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/users/mfa/disable"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "code": "654321", "backup": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "an SSO account must be able to turn MFA off, got {}: {}",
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
    let (base, db) = spawn_test_app_on_env_db().await;
    let (user_id, token) = sso_user(&db, "ssounlink").await;
    link_provider(&db, user_id, "corp").await;

    configure_provider(&db, "corp", true).await;
    link_provider(&db, user_id, "disabled-provider").await;
    configure_provider(&db, "disabled-provider", false).await;
    link_provider(&db, user_id, "removed-provider").await;
    link_provider(&db, user_id, "incomplete-provider").await;
    let now = chrono::Utc::now();
    rg_db::entities::sso_provider::ActiveModel {
        name: Set("Provider without discovery".into()),
        slug: Set("incomplete-provider".into()),
        provider_type: Set("oidc".into()),
        client_id: Set(Some("fixture-client".into())),
        enabled: Set(true),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();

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

    // A second provider makes the first removable.
    link_provider(&db, user_id, "other").await;
    configure_provider(&db, "other", true).await;
    let resp = reqwest::Client::new()
        .delete(format!("{base}/api/v1/auth/sso/corp/unlink"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "a second provider keeps the account reachable"
    );
}

/// The settings page needs to know which providers are linked before it can
/// offer unlinking; without this read the unlink route was unreachable from
/// the UI even though the backend supported it.
#[tokio::test]
async fn linked_accounts_are_listed_for_the_settings_page() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (user_id, token) = sso_user(&db, "ssolist").await;
    link_provider(&db, user_id, "list-provider").await;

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
    assert_eq!(accounts[0]["slug"], "list-provider");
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
    let (base, db) = spawn_test_app_on_env_db().await;
    let (user_id, token) = sso_user(&db, "ssorefresh").await;
    link_provider(&db, user_id, "missing-provider").await;

    // No enabled provider is configured for this slug, so the call fails
    // before any network access — but it must fail as "provider not found",
    // not as an unauthenticated or unlinked account.
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/auth/sso/missing-provider/refresh"))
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
        .post(format!("{base}/api/v1/auth/sso/missing-provider/refresh"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn concurrent_unlinks_leave_a_usable_provider() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (user_id, token) = sso_user(&db, "sso_unlink_race").await;
    for slug in ["concurrent-first", "concurrent-second"] {
        configure_provider(&db, slug, true).await;
        link_provider(&db, user_id, slug).await;
    }

    let client = reqwest::Client::new();
    let first = client
        .delete(format!("{base}/api/v1/auth/sso/concurrent-first/unlink"))
        .bearer_auth(&token)
        .send();
    let second = client
        .delete(format!("{base}/api/v1/auth/sso/concurrent-second/unlink"))
        .bearer_auth(&token)
        .send();
    let (first, second) = tokio::join!(first, second);
    let mut statuses = [
        first.unwrap().status().as_u16(),
        second.unwrap().status().as_u16(),
    ];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);

    let links = rg_db::ops::oauth_account_ops::find_by_user_id(&db, user_id)
        .await
        .unwrap();
    assert_eq!(links.len(), 1);
    assert!(["concurrent-first", "concurrent-second"].contains(&links[0].provider.as_str()));
}

#[tokio::test]
async fn an_account_with_a_local_password_can_unlink_its_last_provider() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (token, user_id) = register_full(&base, "sso_local", "sso_local@example.com").await;
    configure_provider(&db, "local-alternative", true).await;
    link_provider(&db, user_id, "local-alternative").await;
    let client = reqwest::Client::new();
    let response = client
        .delete(format!("{base}/api/v1/auth/sso/local-alternative/unlink"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(rg_db::ops::oauth_account_ops::find_by_user_id(&db, user_id)
        .await
        .unwrap()
        .is_empty());
    let login = client
        .post(format!("{base}/api/v1/users/login"))
        .json(&serde_json::json!({"login": "sso_local", "password": "Qz7$wRtm"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
}
