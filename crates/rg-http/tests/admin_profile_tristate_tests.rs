//! An administrator must be able to CLEAR a profile field.
//!
//! `UpdateUserRequest` used `Option<String>` for `display_name` / `bio`, which
//! serde decodes to `None` for both an absent field and an explicit `null` — so
//! "clear this" and "leave it alone" were the same request and clearing never
//! worked. The guard path had a second instance of the same bug: one SQL
//! parameter carried both "was it present" and "what is the value", and a
//! present-but-null value could not be told apart from an absent one.

mod common;

use common::{register_full, spawn_test_app_with_db};

async fn promote(db: &rg_db::DatabaseConnection, user_id: i64) {
    rg_db::ops::user_ops::update_by_id(db, user_id, None, None, Some(true), None)
        .await
        .unwrap();
}

async fn seed(db: &rg_db::DatabaseConnection, user_id: i64) {
    rg_db::ops::user_ops::update_by_id(
        db,
        user_id,
        Some(Some("Has Name".into())),
        Some(Some("Has Bio".into())),
        None,
        None,
    )
    .await
    .unwrap();
}

async fn read(db: &rg_db::DatabaseConnection, id: i64) -> rg_db::entities::user::Model {
    rg_db::ops::user_ops::find_by_id(db, id)
        .await
        .unwrap()
        .unwrap()
}

/// Plain PATCH: an explicit `null` clears the field.
#[tokio::test]
async fn an_explicit_null_clears_the_profile_fields() {
    let (base, db) = spawn_test_app_with_db().await;
    let (admin_token, admin_id) = register_full(&base, "cladm", "cladm@example.com").await;
    let (_t, target_id) = register_full(&base, "cltgt", "cltgt@example.com").await;
    promote(&db, admin_id).await;
    seed(&db, target_id).await;

    let resp = reqwest::Client::new()
        .patch(format!("{base}/api/v1/admin/users/{target_id}"))
        .bearer_auth(&admin_token)
        .json(&serde_json::json!({ "display_name": null, "bio": null }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let user = read(&db, target_id).await;
    assert_eq!(user.display_name, None, "an explicit null must clear it");
    assert_eq!(user.bio, None, "an explicit null must clear it");
}

/// The same clear on the guarded path (`is_admin` present), which used a single
/// parameter for both the flag and the value.
#[tokio::test]
async fn an_explicit_null_clears_the_profile_fields_on_the_guarded_path() {
    let (base, db) = spawn_test_app_with_db().await;
    let (admin_token, admin_id) = register_full(&base, "gadm", "gadm@example.com").await;
    let (_t, target_id) = register_full(&base, "gtgt", "gtgt@example.com").await;
    promote(&db, admin_id).await;
    seed(&db, target_id).await;

    let resp = reqwest::Client::new()
        .patch(format!("{base}/api/v1/admin/users/{target_id}"))
        .bearer_auth(&admin_token)
        .json(&serde_json::json!({ "display_name": null, "is_admin": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let user = read(&db, target_id).await;
    assert_eq!(user.display_name, None, "the guarded path must clear too");
    assert_eq!(
        user.bio.as_deref(),
        Some("Has Bio"),
        "a field that was not in the request stays as it was"
    );
}

/// Absent fields are still left alone, and a string still replaces.
#[tokio::test]
async fn absent_fields_are_left_alone_and_strings_replace() {
    let (base, db) = spawn_test_app_with_db().await;
    let (admin_token, admin_id) = register_full(&base, "kadm", "kadm@example.com").await;
    let (_t, target_id) = register_full(&base, "ktgt", "ktgt@example.com").await;
    promote(&db, admin_id).await;
    seed(&db, target_id).await;

    let resp = reqwest::Client::new()
        .patch(format!("{base}/api/v1/admin/users/{target_id}"))
        .bearer_auth(&admin_token)
        .json(&serde_json::json!({ "display_name": "Renamed" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let user = read(&db, target_id).await;
    assert_eq!(user.display_name.as_deref(), Some("Renamed"));
    assert_eq!(
        user.bio.as_deref(),
        Some("Has Bio"),
        "an absent bio keeps its value"
    );
}
