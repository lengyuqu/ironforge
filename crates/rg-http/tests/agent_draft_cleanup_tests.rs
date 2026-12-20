//! Deleting an agent account must not leave its reservations behind.
//!
//! `agent_draft_namespaces.owner_user_id` has no foreign key to `users`, so the
//! rows survive the account. The reserved directories stayed pushable and could
//! not be handed to a replacement; deleting an agent now closes them.

mod common;

use common::{register_full, spawn_test_app_with_db};

async fn create_agent(base: &str, token: &str, name: &str) -> (i64, String) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/agents"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "name": name }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create agent {name}");
    let body: serde_json::Value = resp.json().await.unwrap();
    (
        body["id"].as_i64().unwrap(),
        body["username"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn deleting_an_agent_closes_the_draft_namespaces_it_reserved() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, _owner_id) = register_full(&base, "draftdel", "draftdel@example.com").await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "name": "drafts", "auto_init": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    let (agent_id, username) = create_agent(&base, &token, "drafter").await;

    let prefix = format!("agent/{agent_id}/");
    let resp = client
        .post(format!("{base}/api/v1/repos/draftdel/drafts/agent-drafts"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "prefix": prefix, "ttl_secs": 3600 }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "reserve the namespace");

    let resp = client
        .delete(format!("{base}/api/v1/agents/{username}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);

    let resp = client
        .get(format!("{base}/api/v1/repos/draftdel/drafts/agent-drafts"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let rows = body.as_array().expect("a list of namespaces");
    assert_eq!(rows.len(), 1, "the row is kept as the record: {body}");
    assert_eq!(
        rows[0]["state"], "expiring",
        "the gate must be closed, so pushes stop: {body}"
    );

    // The row outlives the account as the record of the reservation.
    let stored = rg_db::ops::agent_draft_ops::find_by_id(&db, rows[0]["id"].as_i64().unwrap())
        .await
        .unwrap()
        .expect("the namespace row is kept");
    assert_eq!(stored.state, "expiring");
}
