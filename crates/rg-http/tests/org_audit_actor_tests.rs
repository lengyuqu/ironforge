//! Audit rows must name the account that acted, not the resource it touched.
//!
//! Every organization mutation used to pass the organization's own name as the
//! `username` of the audit entry, so the log said `org.update` was performed by
//! the organization. That is not a detail: the audit log is how an operator
//! answers "who changed this", and the answer was wrong for every org write.

mod common;

use common::{register_full, spawn_test_app_with_db};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

async fn latest_audit(
    db: &rg_db::DatabaseConnection,
    action: &str,
) -> rg_db::entities::audit_log::Model {
    rg_db::entities::audit_log::Entity::find()
        .filter(rg_db::entities::audit_log::Column::Action.eq(action))
        .order_by_desc(rg_db::entities::audit_log::Column::Id)
        .one(db)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("no audit row for {action}"))
}

/// `org.update` records the acting account.
#[tokio::test]
async fn updating_an_organization_records_the_actor() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, user_id) = register_full(&base, "audupd", "audupd@example.com").await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "name": "audorg" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    let resp = client
        .patch(format!("{base}/api/v1/orgs/audorg"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "display_name": "Audited" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let actor = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    let row = latest_audit(&db, "org.update").await;
    assert_eq!(
        row.username.as_deref(),
        Some(actor.username.as_str()),
        "the audit row must name the acting account"
    );
    assert_ne!(
        row.username.as_deref(),
        Some("audorg"),
        "the organization's name is not an actor"
    );
}

/// `org.delete` records the acting account.
#[tokio::test]
async fn deleting_an_organization_records_the_actor() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, user_id) = register_full(&base, "auddel", "auddel@example.com").await;
    let client = reqwest::Client::new();

    client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "name": "delorg" }))
        .send()
        .await
        .unwrap();

    let resp = client
        .delete(format!("{base}/api/v1/orgs/delorg"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let actor = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    let row = latest_audit(&db, "org.delete").await;
    assert_eq!(row.username.as_deref(), Some(actor.username.as_str()));
    assert_ne!(row.username.as_deref(), Some("delorg"));
}

/// The membership mutations the earlier fix already covered stay correct.
#[tokio::test]
async fn adding_a_member_records_the_actor() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, user_id) = register_full(&base, "audmem", "audmem@example.com").await;
    let (_t, member_id) = register_full(&base, "audguest", "audguest@example.com").await;
    let client = reqwest::Client::new();

    client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "name": "memorg" }))
        .send()
        .await
        .unwrap();
    let resp = client
        .post(format!("{base}/api/v1/orgs/memorg/members"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "user_id": member_id, "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    let actor = rg_db::ops::user_ops::find_by_id(&db, user_id)
        .await
        .unwrap()
        .unwrap();
    let row = latest_audit(&db, "org.add_member").await;
    assert_eq!(row.username.as_deref(), Some(actor.username.as_str()));
}
