//! A development branch name is unique within an issue, even across repositories.
mod common;

use common::{create_issue, register_full, spawn_test_app_on_env_db};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

#[tokio::test]
async fn competing_targets_leave_only_the_winning_ref_and_link() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let owner = "develop_race";
    let (token, _) = register_full(&base, owner, "develop_race@example.test").await;
    let client = Client::new();
    let root = format!("{base}/api/v1/repos");
    for name in ["source", "left", "right"] {
        let response = client
            .post(&root)
            .bearer_auth(&token)
            .json(&json!({"name":name,"auto_init":true,"default_branch":"main","is_private":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let (_, number) = create_issue(&base, &token, owner, "source", "Competing targets").await;
    let issue = format!("{root}/{owner}/source/issues/{number}");
    let create = |repo: &str| {
        client
            .post(format!("{issue}/develop"))
            .bearer_auth(&token)
            .json(&json!({"name":"feature/shared", "branch_repo": format!("{owner}/{repo}")}))
            .send()
    };
    let (left, right) = tokio::join!(create("left"), create("right"));
    let (left, right) = (left.unwrap(), right.unwrap());
    let winner = match (left.status(), right.status()) {
        (StatusCode::CREATED, StatusCode::CONFLICT) => "left",
        (StatusCode::CONFLICT, StatusCode::CREATED) => "right",
        statuses => panic!("expected one branch and one conflict, got {statuses:?}"),
    };
    let get = |path: String| async {
        client
            .get(path)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let links = get(format!("{issue}/branches")).await;
    assert_eq!(links["branches"].as_array().unwrap().len(), 1);
    assert_eq!(
        links["branches"][0]["branch_repo"],
        format!("{owner}/{winner}")
    );
    for name in ["source", "left", "right"] {
        let branches = get(format!("{root}/{owner}/{name}/branches")).await;
        let names = branches.as_array().unwrap();
        assert!(names.contains(&json!("main")));
        assert_eq!(
            names.contains(&json!("feature/shared")),
            name == winner,
            "{name}"
        );
    }
}
