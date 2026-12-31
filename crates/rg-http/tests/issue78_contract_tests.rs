//! HTTP contract regressions on SQLite or a fresh database supplied through
//! IRONFORGE_TEST_DATABASE_URL.

mod common;

use common::{
    create_repo, register_full, spawn_test_app_on_env_db, spawn_test_app_on_env_db_with_root,
};
use reqwest::{Client, StatusCode};
use rg_db::entities::{audit_log, label};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

#[tokio::test]
async fn external_ci_stores_one_canonical_status_and_emits_events() {
    let (base, db, root) = spawn_test_app_on_env_db_with_root().await;
    let client = Client::new();
    let (owner, actor_id) = register_full(&base, "ext_contract", "ext_contract@example.com").await;
    let (reader, _) = register_full(&base, "ext_reader", "ext_reader@example.com").await;
    let response = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner)
        .json(&json!({"name": "statuses", "auto_init": true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let repo_id = response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let path = root.join("ext_contract/statuses.git");
    let sha = rg_git::ops::rev_parse(&path, "HEAD").unwrap();
    let tree = rg_git::ops::rev_parse(&path, "HEAD^{tree}").unwrap();
    let hex_branch = "1234567890abcdef";
    rg_git::ops::update_ref(
        &path,
        &format!("refs/heads/{hex_branch}"),
        &sha,
        "test branch",
    )
    .unwrap();
    let url = format!("{base}/api/v1/repos/ext_contract/statuses");
    let endpoint = format!("{url}/webhooks/external/ci");
    let payload =
        |sha: &str, state: &str| json!({"sha": sha, "context": "ci/build", "state": state});
    let post = |sha: &str, state: &str| {
        client
            .post(&endpoint)
            .bearer_auth(&owner)
            .json(&payload(sha, state))
            .send()
    };

    let no_auth = client
        .post(&endpoint)
        .json(&payload(&sha, "success"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_auth.status(), StatusCode::UNAUTHORIZED);
    let read_only = client
        .post(&endpoint)
        .bearer_auth(&reader)
        .json(&payload(&sha, "success"))
        .send()
        .await
        .unwrap();
    assert_eq!(read_only.status(), StatusCode::FORBIDDEN);

    let abbreviated = format!(" {} ", sha[..11].to_ascii_uppercase());
    let first = post(&abbreviated, "pending")
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let status_id = first.json::<Value>().await.unwrap()["id"].as_i64().unwrap();
    let second = post(&sha, "success")
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(second.json::<Value>().await.unwrap()["id"], status_id);

    for invalid in [
        "",
        "not-a-sha",
        "0000000000000000000000000000000000000000",
        hex_branch,
        &tree,
    ] {
        let response = post(invalid, "error").await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "{invalid:?}: {}",
            response.text().await.unwrap()
        );
    }
    let without_sha = client
        .post(&endpoint)
        .bearer_auth(&owner)
        .json(&json!({"context": "ci/build", "state": "error"}))
        .send()
        .await
        .unwrap();
    assert_eq!(without_sha.status(), StatusCode::BAD_REQUEST);

    let response = client
        .get(format!("{url}/commits/{sha}/statuses"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(response.as_array().unwrap().len(), 1);
    assert_eq!(response[0]["id"], status_id);
    assert_eq!(response[0]["sha"], sha.as_str());
    assert_eq!(response[0]["state"], "success");
    let events = rg_db::ops::repo_event_ops::list_after(
        &db,
        repo_id,
        0,
        &["commit_status.changed".into()],
        10,
    )
    .await
    .unwrap();
    assert_eq!(events.len(), 2);
    for (event, state) in events.iter().zip(["pending", "success"]) {
        let envelope: Value = serde_json::from_str(event.payload.as_deref().unwrap()).unwrap();
        assert_eq!(envelope["repo_id"], repo_id);
        assert_eq!(envelope["kind"], "commit_status.changed");
        assert_eq!(
            envelope["data"],
            json!({
                "status_id": status_id, "sha": sha, "context": "ci/build", "state": state, "creator_id": actor_id,
            })
        );
    }
}

#[tokio::test]
async fn label_patch_preserves_clears_and_replaces_description_in_storage() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (token, _) = register_full(&base, "label_contract", "label_contract@example.com").await;
    create_repo(&base, &token, "labels").await;
    let client = Client::new();
    let endpoint = format!("{base}/api/v1/repos/label_contract/labels/labels");
    let label = client
        .post(&endpoint)
        .bearer_auth(&token)
        .json(&json!({"name": "bug", "color": "#ff8800", "description": "Original"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = label["id"].as_i64().unwrap();
    for (body, expected) in [
        (json!({"name": "defect"}), Some("Original")),
        (json!({"description": null}), None),
        (json!({"description": "New"}), Some("New")),
    ] {
        let response = client
            .patch(format!("{endpoint}/{id}"))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(response["description"], json!(expected));
        let row = label::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.description.as_deref(), expected);
    }
}

#[tokio::test]
async fn admin_patch_preserves_clears_and_replaces_profile_fields_in_storage() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (admin, admin_id) =
        register_full(&base, "profile_admin", "profile_admin@example.com").await;
    let (_, target_id) = register_full(&base, "profile_target", "profile_target@example.com").await;
    rg_db::ops::user_ops::update_by_id(&db, admin_id, None, None, Some(true), None)
        .await
        .unwrap();
    let client = Client::new();
    let endpoint = format!("{base}/api/v1/admin/users/{target_id}");
    for (body, name, bio) in [
        (
            json!({"display_name": "Name", "bio": "Bio", "is_admin": true}),
            Some("Name"),
            Some("Bio"),
        ),
        (
            json!({"display_name": null, "is_admin": false}),
            None,
            Some("Bio"),
        ),
        (
            json!({"display_name": "Renamed", "bio": null}),
            Some("Renamed"),
            None,
        ),
        (
            json!({"bio": "Refilled"}),
            Some("Renamed"),
            Some("Refilled"),
        ),
    ] {
        client
            .patch(&endpoint)
            .bearer_auth(&admin)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let row = rg_db::ops::user_ops::find_by_id(&db, target_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.display_name.as_deref(), name);
        assert_eq!(row.bio.as_deref(), bio);
    }
}

#[tokio::test]
async fn org_create_update_and_delete_audit_name_the_actor() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (token, actor_id) =
        register_full(&base, "audit_contract", "audit_contract@example.com").await;
    let client = Client::new();
    let endpoint = format!("{base}/api/v1/orgs");
    let org = client
        .post(&endpoint)
        .bearer_auth(&token)
        .json(&json!({"name": "audited-org"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let org_id = org["id"].as_i64().unwrap();
    let url = format!("{endpoint}/audited-org");
    client
        .patch(&url)
        .bearer_auth(&token)
        .json(&json!({"display_name": "Audited"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .delete(&url)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    for action in ["org.create", "org.update", "org.delete"] {
        let row = audit_log::Entity::find()
            .filter(audit_log::Column::ResourceType.eq("org"))
            .filter(audit_log::Column::ResourceId.eq(org_id))
            .filter(audit_log::Column::Action.eq(action))
            .one(&db)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("missing audit record for {action}"));
        assert_eq!(row.user_id, Some(actor_id));
        assert_eq!(row.username.as_deref(), Some("audit_contract"));
        assert_eq!(row.resource_name.as_deref(), Some("audited-org"));
    }
}
