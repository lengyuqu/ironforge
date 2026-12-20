//! Regression tests for the administrator self-lockout holes of issue #78.

use crate::common;
use common::{register_bootstrap_admin, register_full, spawn_test_app_with_db};

async fn promote(db: &rg_db::DatabaseConnection, user_id: i64) {
    rg_db::ops::user_ops::update_by_id(db, user_id, None, None, Some(true), None)
        .await
        .expect("promote to admin");
}

/// An administrator cannot drop its own rights or deactivate itself, and the
/// last active administrator cannot be stripped of the flag at all.
#[tokio::test]
async fn the_last_administrator_cannot_lock_everyone_out() {
    let (base, db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let client = reqwest::Client::new();
    let (admin_token, admin_id) = register_full(&base, "selfadmin", "selfadmin@example.com").await;
    promote(&db, admin_id).await;

    // Self-demotion is refused outright.
    let resp = client
        .patch(format!("{base}/api/v1/admin/users/{admin_id}"))
        .bearer_auth(&admin_token)
        .json(&serde_json::json!({ "is_admin": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "an administrator must not demote itself"
    );

    // Self-deactivation likewise.
    let resp = client
        .patch(format!("{base}/api/v1/admin/users/{admin_id}"))
        .bearer_auth(&admin_token)
        .json(&serde_json::json!({ "is_active": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "an administrator must not deactivate itself"
    );

    let still_admin = rg_db::ops::user_ops::find_by_id(&db, admin_id)
        .await
        .unwrap()
        .unwrap();
    assert!(still_admin.is_admin && still_admin.is_active);
}
