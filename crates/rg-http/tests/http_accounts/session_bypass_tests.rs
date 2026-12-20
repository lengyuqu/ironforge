//! Regression tests for the credential-bypass holes reported in issue #78.
//!
//! The session guard used to check only the credential `extract_claims` would
//! end up using, so a revoked JWT in the *other* header stayed reachable, and a
//! JWT wrapped in HTTP Basic auth was never checked at all.

use crate::common;
use common::{register_full, spawn_test_app_with_db};

fn basic(value: &str) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(value)
    )
}

/// A revoked cookie must not leave a working Bearer token behind.
#[tokio::test]
async fn revoked_cookie_does_not_expose_a_bearer_token() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, user_id) = register_full(&base, "dualhdr", "dualhdr@example.com").await;
    let client = reqwest::Client::new();

    // The same (still signature-valid) JWT in both places.
    let resp = client
        .get(format!("{base}/api/v1/users/me"))
        .header("cookie", format!("ironforge_token={token}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the live session must keep working");

    rg_db::ops::user_ops::bump_token_version(&db, user_id)
        .await
        .expect("bump token version");

    let resp = client
        .get(format!("{base}/api/v1/users/me"))
        .header("cookie", format!("ironforge_token={token}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "a revoked session must not survive in the other header"
    );
}

/// A revoked session wrapped in HTTP Basic auth must not be re-emitted as a
/// working Bearer token by the PAT middleware.
#[tokio::test]
async fn revoked_session_in_basic_auth_is_refused() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, user_id) = register_full(&base, "basicjwt", "basicjwt@example.com").await;
    let client = reqwest::Client::new();

    let resp = client
        .get(format!("{base}/api/v1/users/me"))
        .header("authorization", basic(&format!("user:{token}")))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "a live session in Basic auth still works"
    );

    rg_db::ops::user_ops::bump_token_version(&db, user_id)
        .await
        .expect("bump token version");

    let resp = client
        .get(format!("{base}/api/v1/users/me"))
        .header("authorization", basic(&format!("user:{token}")))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "a revoked session must not be accepted through Basic auth"
    );
}
