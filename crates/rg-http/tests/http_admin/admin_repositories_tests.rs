use crate::common;

use common::{register_full, spawn_test_app_with_db};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

#[tokio::test]
async fn inventory_requires_a_site_admin_and_filters_live_repositories_by_namespace() {
    let (base, db) = spawn_test_app_with_db().await;
    let (admin, _) = register_full(&base, "inventory-admin", "admin@example.test").await;
    let (owner, _) = register_full(&base, "inventory-owner", "owner@example.test").await;
    let client = Client::new();
    let url = format!("{base}/api/v1/admin/repos");

    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    let org = client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner)
        .json(&json!({ "name": "inventory-team" }))
        .send()
        .await
        .unwrap();
    assert_eq!(org.status(), StatusCode::CREATED);

    for (name, org, private) in [
        ("shared", None, false),
        ("shared", Some("inventory-team"), true),
        ("deleted", None, true),
    ] {
        let created = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({ "name": name, "org": org, "is_private": private, "default_branch": "trunk" }))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        if name == "deleted" {
            let repo: Value = created.json().await.unwrap();
            rg_db::ops::repo_ops::soft_delete(&db, repo["id"].as_i64().unwrap())
                .await
                .unwrap();
        }
    }

    let inventory = client.get(&url).bearer_auth(&admin);
    let first: Value = inventory
        .try_clone()
        .unwrap()
        .query(&[("per_page", "1")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second: Value = inventory
        .try_clone()
        .unwrap()
        .query(&[("per_page", "1"), ("page", "2")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["pagination"]["total"], 2);
    assert_ne!(first["data"][0]["id"], second["data"][0]["id"]);

    let private: Value = inventory
        .try_clone()
        .unwrap()
        .query(&[("q", "INVENTORY-TEAM/SHARED"), ("visibility", "private")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(private["pagination"]["total"], 1);
    let repo = &private["data"][0];
    assert_eq!(repo["namespace"], "inventory-team");
    assert_eq!(repo["name"], "shared");
    assert_eq!(repo["default_branch"], "trunk");
    assert_eq!(repo["is_private"], true);
    assert!(repo["org_id"].is_number());

    let public: Value = inventory
        .try_clone()
        .unwrap()
        .query(&[("visibility", "public")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(public["pagination"]["total"], 1);
    assert_eq!(public["data"][0]["namespace"], "inventory-owner");

    let wildcard: Value = inventory
        .query(&[("q", "%_")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wildcard["pagination"]["total"], 0);
}
