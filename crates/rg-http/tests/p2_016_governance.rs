//! Exercise rule inheritance and versioned feature settings through the app.

mod common;

use common::{register_bootstrap_admin, register_full, spawn_test_app_on_env_db_with_root};
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};

fn call(
    client: &Client,
    base: &str,
    actor: &str,
    method: Method,
    path: &str,
    body: Value,
) -> impl std::future::Future<Output = (StatusCode, Value)> + use<> {
    let mut req = client
        .request(method, format!("{base}/api/v1/{path}"))
        .bearer_auth(actor);
    if !body.is_null() {
        req = req.json(&body);
    }
    async move {
        let resp = req.send().await.unwrap();
        (resp.status(), resp.json().await.unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn repository_features_and_effective_governance_are_enforced() {
    let (base, db, root) = spawn_test_app_on_env_db_with_root().await;
    register_bootstrap_admin(&base).await;
    let (owner, owner_id) =
        register_full(&base, "governance-org-owner", "owner@example.invalid").await;
    let (outsider, outsider_id) =
        register_full(&base, "governance-outsider", "outsider@example.invalid").await;
    let client = Client::new();
    let req =
        |actor: &str, method, path: &str, body| call(&client, &base, actor, method, path, body);
    let write = |method, path: &str, body| req(&owner, method, path, body);
    let read = |path: &str| write(Method::GET, path, Value::Null);
    assert_eq!(
        write(Method::POST, "orgs", json!({"name":"architecture"}))
            .await
            .0,
        StatusCode::CREATED
    );
    assert_eq!(
        write(
            Method::POST,
            "repos",
            json!({"name":"service","org":"architecture","auto_init":true})
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let repo = "repos/architecture/service";
    let inherited = "orgs/architecture/branches/protection";
    let rule = json!({"branch_name":"m*","require_pr":true,"require_approval":true,
        "required_approvals":3,"require_status_check":true,"required_status_checks":["linux","lint"],
        "allowed_push_user_ids":[owner_id, outsider_id]});
    assert_eq!(
        req(&outsider, Method::POST, inherited, rule.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, created) = write(Method::POST, inherited, rule.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        write(Method::POST, inherited, rule).await.0,
        StatusCode::CONFLICT
    );
    let (status, edited) = write(
        Method::PATCH,
        &format!("{inherited}/{}", created["id"]),
        json!({"required_approvals":4}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["required_approvals"], 4);
    let local = json!({"branch_name":"main","require_pr":true,"require_approval":true,
        "required_approvals":2,"require_status_check":true,"required_status_checks":["linux","unit"],
        "allowed_push_user_ids":[outsider_id]});
    assert_eq!(
        write(Method::POST, &format!("{repo}/branches/protection"), local)
            .await
            .0,
        StatusCode::CREATED
    );
    let (status, combined) =
        read(&format!("{repo}/branches/protection/effective?branch=main")).await;
    assert_eq!(status, StatusCode::OK, "{combined}");
    assert_eq!(combined["effective"]["required_approvals"], 4);
    assert_eq!(
        combined["effective"]["required_status_checks"],
        json!(["lint", "linux", "unit"])
    );
    assert_eq!(
        combined["effective"]["allowed_push_user_ids"],
        json!([outsider_id])
    );
    assert_eq!(combined["rules"][1]["source"], "organization");
    let (_, check) = read(&format!(
        "{repo}/protection/check?kind=branch&ref_name=main&action=push"
    ))
    .await;
    assert_eq!(check["decision"], "denied", "{check}");
    assert_eq!(check["merge"]["effective"]["required_approvals"], 4);

    let record = rg_core::repo::service::find_repo_by_owner_name(&db, "architecture", "service")
        .await
        .unwrap()
        .unwrap();
    rg_core::repo::service::create_or_update_file_with(
        &db,
        record.id,
        "architecture",
        "service",
        "contribution.txt",
        "new\n",
        "Contribution",
        "topic",
        None,
        "test",
        "test@example.invalid",
        &root,
        Some(owner_id),
        Default::default(),
    )
    .await
    .unwrap();
    let (status, pr) = write(
        Method::POST,
        &format!("{repo}/pulls"),
        json!({
            "title":"new change","head":"topic","base":"main",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{pr}");
    let (_, readiness) = read(&format!("{repo}/pulls/{}/merge-readiness", pr["number"])).await;
    assert_eq!(readiness["ready"], false, "{readiness}");
    assert_eq!(
        readiness["branch_protection"]["organization_rules"][0]["id"],
        created["id"]
    );

    let (_, before) = read(repo).await;
    assert_eq!(before["issues_enabled"], true);
    assert_eq!(before["wiki_enabled"], true);
    let (status, issue) = write(
        Method::POST,
        &format!("{repo}/issues"),
        json!({"title":"Feature toggle issue"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{issue}");
    let (status, page) = write(
        Method::POST,
        &format!("{repo}/wiki"),
        json!({"title":"Start","content":"Initial content"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{page}");
    let feature_patch = |baseline: &Value, enabled| {
        json!({
            "expected_version":baseline["settings_version"],
            "expected_feature_settings_version":baseline["feature_settings_version"],
            "issues_enabled":enabled, "wiki_enabled":enabled,
        })
    };
    let patch = feature_patch(&before, false);
    assert_eq!(
        req(&outsider, Method::PATCH, repo, patch.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let (left, right) = tokio::join!(
        write(Method::PATCH, repo, patch.clone()),
        write(Method::PATCH, repo, patch),
    );
    assert!(
        (left.0 == StatusCode::OK && right.0 == StatusCode::CONFLICT)
            || (right.0 == StatusCode::OK && left.0 == StatusCode::CONFLICT),
        "settings race: {left:?}, {right:?}"
    );
    let (status, issue_blocked) = read(&format!("{repo}/issues/{}", issue["number"])).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{issue_blocked}");
    assert_eq!(issue_blocked["error"]["code"], "ISSUES_DISABLED");
    let (status, wiki_blocked) = write(
        Method::POST,
        &format!("{repo}/wiki"),
        json!({"title":"Other","content":"Suppressed"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{wiki_blocked}");
    assert_eq!(wiki_blocked["error"]["code"], "WIKI_DISABLED");
    let (_, disabled) = read(repo).await;
    let (status, reenabled) = write(Method::PATCH, repo, feature_patch(&disabled, true)).await;
    assert_eq!(status, StatusCode::OK, "{reenabled}");
    assert_eq!(
        read(&format!("{repo}/issues/{}", issue["number"])).await.1["id"],
        issue["id"]
    );
    assert_eq!(
        read(&format!("{repo}/wiki/Start")).await.1["content"],
        "Initial content"
    );
}
