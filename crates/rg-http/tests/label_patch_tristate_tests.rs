//! PATCH on a label must treat the description as tri-state.
//!
//! serde's own `Option<Option<T>>` maps an absent field and an explicit `null`
//! to the same value, so "leave it alone" and "clear it" were one request and a
//! description could never be cleared. These tests pin all three cases against
//! the stored row, not just the response body.

mod common;

use common::{create_repo, register_full, spawn_test_app_with_db};

async fn create_label(base: &str, token: &str, name: &str, description: Option<&str>) -> i64 {
    let mut body = serde_json::json!({ "name": name, "color": "#ff8800" });
    if let Some(description) = description {
        body["description"] = serde_json::json!(description);
    }
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos/lbl_owner/lbl_repo/labels"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create label {name}");
    resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

async fn patch_label(
    base: &str,
    token: &str,
    id: i64,
    body: serde_json::Value,
) -> serde_json::Value {
    let resp = reqwest::Client::new()
        .patch(format!(
            "{base}/api/v1/repos/lbl_owner/lbl_repo/labels/{id}"
        ))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "patch label: {body}");
    resp.json::<serde_json::Value>().await.unwrap()
}

async fn setup() -> (String, rg_db::DatabaseConnection, String) {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, _id) = register_full(&base, "lbl_owner", "lbl_owner@example.com").await;
    create_repo(&base, &token, "lbl_repo").await;
    (base, db, token)
}

/// The description of the row as stored, read back from the database.
async fn stored_description(db: &rg_db::DatabaseConnection, id: i64) -> Option<String> {
    rg_db::entities::label::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
        .description
}

use sea_orm::EntityTrait;

#[tokio::test]
async fn an_absent_description_leaves_the_stored_text_alone() {
    let (base, db, token) = setup().await;
    let id = create_label(&base, &token, "bug", Some("something broke")).await;

    // Only the name changes: the description must survive.
    let body = patch_label(&base, &token, id, serde_json::json!({ "name": "defect" })).await;
    assert_eq!(body["description"], "something broke");
    assert_eq!(
        stored_description(&db, id).await.as_deref(),
        Some("something broke")
    );
}

#[tokio::test]
async fn an_explicit_null_clears_the_stored_text() {
    let (base, db, token) = setup().await;
    let id = create_label(&base, &token, "bug", Some("something broke")).await;

    let body = patch_label(
        &base,
        &token,
        id,
        serde_json::json!({ "description": null }),
    )
    .await;
    assert_eq!(body["description"], serde_json::Value::Null);
    assert_eq!(stored_description(&db, id).await, None);
}

#[tokio::test]
async fn a_string_replaces_the_stored_text() {
    let (base, db, token) = setup().await;
    let id = create_label(&base, &token, "bug", Some("something broke")).await;

    let body = patch_label(
        &base,
        &token,
        id,
        serde_json::json!({ "description": "now fixed" }),
    )
    .await;
    assert_eq!(body["description"], "now fixed");
    assert_eq!(
        stored_description(&db, id).await.as_deref(),
        Some("now fixed")
    );
}

/// A PATCH must enforce the same bounds the create endpoint does.
#[tokio::test]
async fn an_overlong_description_is_refused_on_update() {
    let (base, _db, token) = setup().await;
    let id = create_label(&base, &token, "bug", None).await;

    // rg-http's MAX_LABEL_DESC_LEN is 255; one character over must be refused.
    let long = "x".repeat(256);
    let resp = reqwest::Client::new()
        .patch(format!(
            "{base}/api/v1/repos/lbl_owner/lbl_repo/labels/{id}"
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "description": long }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "an over-long description must be refused"
    );
}
