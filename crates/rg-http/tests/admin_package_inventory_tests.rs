mod common;

use common::{create_repo, register_full, spawn_test_app_on_env_db};
use reqwest::{Client, StatusCode};
use rg_db::ops::{
    oci_ops, org_ops, package_ops, package_registry_ops, package_version_ops, repo_ops,
};
use serde_json::{json, Value};

async fn package_version(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    author: i64,
    name: &str,
) -> i64 {
    let registry = package_registry_ops::find_or_create(db, repo_id, "generic")
        .await
        .unwrap();
    let package = package_ops::create(db, registry.id, author, name, None, None, None)
        .await
        .unwrap();
    package_version_ops::create(db, package.id, "1.0", None, None, 12, None, Some(author))
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn package_inventory_filters_and_paginates_package_versions_and_container_tags() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (admin, _) = register_full(&base, "inventory-admin", "inventory-admin@example.test").await;
    let (publisher, publisher_id) = register_full(
        &base,
        "registry-publisher",
        "registry-publisher@example.test",
    )
    .await;
    let client = Client::new();
    let endpoint = format!("{base}/api/v1/admin/packages");
    for request in [
        client.get(&endpoint),
        client.get(&endpoint).bearer_auth(&publisher),
    ] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }

    let public = create_repo(&base, &publisher, "public-bundles").await;
    let deleted = create_repo(&base, &publisher, "retired-bundles").await;
    org_ops::create_org(&db, "packages-org", None, None, publisher_id, "public")
        .await
        .unwrap();
    let private = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&publisher)
        .json(&json!({ "name": "releases", "org": "packages-org", "is_private": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(private.status(), StatusCode::CREATED);
    let private = private.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    package_version(&db, public, publisher_id, "demoXbundle").await;
    let yanked = package_version(&db, private, publisher_id, "demo_bundle").await;
    package_version_ops::set_yanked(&db, yanked, true)
        .await
        .unwrap();
    package_version(&db, deleted, publisher_id, "retired_bundle").await;
    repo_ops::soft_delete(&db, deleted).await.unwrap();

    let image = oci_ops::find_or_create_repo(
        &db,
        public,
        "registry-publisher/public-bundles",
        publisher_id,
    )
    .await
    .unwrap();
    for (digest, tag) in [("sha256:1111", Some("edge")), ("sha256:2222", None)] {
        oci_ops::insert_manifest(
            &db,
            image.id,
            digest,
            tag,
            "application/vnd.oci.image.manifest.v1+json",
            2,
            "{}",
            2,
            Some(publisher_id),
        )
        .await
        .unwrap();
    }

    let mut seen = std::collections::BTreeSet::new();
    for page in 1..=3 {
        let result: Value = client
            .get(&endpoint)
            .query(&[("page", page), ("per_page", 1)])
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["pagination"]["total"], 3);
        assert_eq!(result["data"].as_array().unwrap().len(), 1);
        let name = result["data"][0]["name"].as_str().unwrap();
        assert!(seen.insert(name.to_owned()));
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [
            "demoXbundle",
            "demo_bundle",
            "registry-publisher/public-bundles"
        ]
    );

    for query in [
        [("q", "DEMO_"), ("format", "generic")],
        [("q", "PACKAGES-ORG/releases"), ("format", "generic")],
    ] {
        let result: Value = client
            .get(&endpoint)
            .query(&query)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["pagination"]["total"], 1);
        let entry = &result["data"][0];
        assert_eq!(entry["namespace"], "packages-org");
        assert_eq!(entry["name"], "demo_bundle");
        assert_eq!(entry["is_private"], true);
        assert_eq!(entry["is_yanked"], true);
    }

    let result: Value = client
        .get(&endpoint)
        .query(&[("format", "Docker")])
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["pagination"]["total"], 1);
    assert_eq!(result["data"][0]["kind"], "container");
    assert_eq!(result["data"][0]["version"], "edge");
    assert!(result["data"][0].get("manifest_json").is_none());
}
