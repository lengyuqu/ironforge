//! The package registry list must say which types accept withdrawal.
//!
//! `PATCH …/{version}/yank` refuses a type whose protocol gives the flag no
//! meaning (only cargo, skill and mcp-server adapters implement
//! `supports_yank`). The web client used to offer the button for every type and
//! discovered the refusal only after clicking.

mod common;

use common::{create_repo, register_full, spawn_test_app_with_db};

#[tokio::test]
async fn the_registry_list_declares_which_types_accept_withdrawal() {
    let (base, db) = spawn_test_app_with_db().await;
    let (token, _id) = register_full(&base, "yankcap", "yankcap@example.com").await;
    let repo_id = create_repo(&base, &token, "yank-repo").await;

    // A registry row is created on first publish, so seed the four types the
    // assertion below covers. The capability is a property of the adapter, not
    // of the row, which is exactly what this test pins.
    for package_type in ["cargo", "skill", "mcp-server", "npm"] {
        rg_db::ops::package_registry_ops::find_or_create(&db, repo_id, package_type)
            .await
            .expect("seed a registry row");
    }

    let resp = reqwest::Client::new()
        .get(format!("{base}/api/v1/repos/yankcap/yank-repo/packages"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let registries = body["registries"].as_array().expect("a registries list");
    assert!(
        !registries.is_empty(),
        "a fresh repository has registries: {body}"
    );

    // Every entry states the capability, so the client never has to guess.
    for entry in registries {
        let capabilities = entry["capabilities"]
            .as_object()
            .unwrap_or_else(|| panic!("entry without capabilities: {entry}"));
        assert!(
            capabilities.contains_key("yank"),
            "capabilities must state yank: {entry}"
        );
    }

    // The three adapters that implement it say true; a type that does not is
    // false. The list is a property of the adapter, so this pins the contract
    // the client relies on rather than a particular registry configuration.
    let by_type = |name: &str| {
        registries
            .iter()
            .find(|entry| entry["package_type"] == name)
            .map(|entry| entry["capabilities"]["yank"].as_bool().unwrap_or(false))
    };
    assert_eq!(by_type("cargo"), Some(true), "cargo carries a yanked flag");
    assert_eq!(by_type("skill"), Some(true));
    assert_eq!(by_type("mcp-server"), Some(true));
    assert_eq!(by_type("npm"), Some(false), "npm has no yanked flag");
}

/// A type without the capability is refused, which is what the button's
/// absence is standing in for.
#[tokio::test]
async fn a_type_without_the_capability_refuses_withdrawal() {
    let (base, _db) = spawn_test_app_with_db().await;
    let (token, _id) = register_full(&base, "yankref", "yankref@example.com").await;
    create_repo(&base, &token, "yank-refuse").await;

    let resp = reqwest::Client::new()
        .patch(format!(
            "{base}/api/v1/repos/yankref/yank-refuse/packages/npm/left-pad/1.0.0/yank"
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "yank": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "npm has no protocol-level yanked flag, so withdrawal is refused"
    );
}
