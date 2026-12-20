//! Unlinking a provider must never leave an account with no way in.
//!
//! Counting the links is not enough: a link to a disabled provider cannot sign
//! anybody in, and the account may have no local password at all. The decision
//! now also travels with the delete, so two concurrent unlinks cannot both
//! succeed.

mod common;

use common::spawn_test_app_with_db;
use sea_orm::{ActiveModelTrait, Set};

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

async fn link(db: &rg_db::DatabaseConnection, user_id: i64, slug: &str) {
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

/// Register a provider. `enabled = false` models one that has been switched off.
async fn provider(db: &rg_db::DatabaseConnection, slug: &str, enabled: bool) {
    let now = chrono::Utc::now();
    let row = rg_db::entities::sso_provider::ActiveModel {
        name: Set(format!("{slug} provider")),
        slug: Set(slug.to_string()),
        provider_type: Set("oauth2".to_string()),
        enabled: Set(enabled),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    row.insert(db).await.expect("insert provider");
}

async fn unlink(base: &str, token: &str, slug: &str) -> u16 {
    reqwest::Client::new()
        .delete(format!("{base}/api/v1/auth/sso/{slug}/unlink"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// The only link, to a provider nobody can sign in with: refused.
#[tokio::test]
async fn the_last_link_to_a_disabled_provider_cannot_be_removed() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssounlink_disabled").await;
    provider(&db, "corp", false).await;
    link(&db, user_id, "corp").await;

    assert_eq!(
        unlink(&base, &token, "corp").await,
        409,
        "a disabled provider is not a way in"
    );

    // Still linked.
    let accounts = rg_db::ops::oauth_account_ops::find_by_user_id(&db, user_id)
        .await
        .unwrap();
    assert_eq!(accounts.len(), 1);
}

/// Three links, two of them to disabled providers: the count says "two remain",
/// but neither can sign anybody in, so removing the live one is refused.
///
/// This is the case a count cannot see, and the reason the check asks whether a
/// remaining link is *usable* rather than how many rows there are.
#[tokio::test]
async fn a_link_is_kept_when_every_remaining_provider_is_disabled() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssounlink_mixed").await;
    provider(&db, "live", true).await;
    provider(&db, "dead1", false).await;
    provider(&db, "dead2", false).await;
    link(&db, user_id, "live").await;
    link(&db, user_id, "dead1").await;
    link(&db, user_id, "dead2").await;

    assert_eq!(
        unlink(&base, &token, "live").await,
        409,
        "two dead links are not two ways in"
    );

    // The dead links themselves may go; none of them is load-bearing.
    assert_eq!(unlink(&base, &token, "dead1").await, 200);
    assert_eq!(unlink(&base, &token, "dead2").await, 200);

    // The live one is still the last usable entrance.
    assert_eq!(unlink(&base, &token, "live").await, 409);
}

/// With two enabled providers either may be removed, and the account keeps a
/// way in.
#[tokio::test]
async fn one_of_two_enabled_links_can_be_removed() {
    let (base, db) = spawn_test_app_with_db().await;
    let (user_id, token) = sso_user(&db, "ssounlink_two").await;
    provider(&db, "one", true).await;
    provider(&db, "two", true).await;
    link(&db, user_id, "one").await;
    link(&db, user_id, "two").await;

    assert_eq!(unlink(&base, &token, "one").await, 200);
    let accounts = rg_db::ops::oauth_account_ops::find_by_user_id(&db, user_id)
        .await
        .unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].provider, "two");
}

/// A local account with a password keeps that way in, so its only link may go.
#[tokio::test]
async fn a_local_account_may_unlink_its_only_provider() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, user_id) = common::register_full(&base, "locallink", "locallink@example.com").await;
    provider(&db, "corp", true).await;
    link(&db, user_id, "corp").await;

    assert_eq!(unlink(&base, &token, "corp").await, 200);
}
