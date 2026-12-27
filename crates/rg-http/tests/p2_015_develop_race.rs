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

#[tokio::test]
async fn branch_lifecycle_tracks_the_target_and_unblocks_issue_transfer() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let owner = "develop_lifecycle";
    let (token, _) = register_full(&base, owner, "develop_lifecycle@example.test").await;
    let client = Client::new();
    let root = format!("{base}/api/v1/repos");
    for name in ["source", "target", "other"] {
        let response = client
            .post(&root)
            .bearer_auth(&token)
            .json(&json!({"name":name,"auto_init":true,"is_private":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let source = format!("{root}/{owner}/source");
    let target = format!("{root}/{owner}/target");
    let post = |path: String, data: Value| client.post(path).bearer_auth(&token).json(&data).send();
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
    let (_, first) = create_issue(&base, &token, owner, "source", "Cross repo").await;
    let (_, second) = create_issue(&base, &token, owner, "source", "Same repo").await;
    let develop = |number, repo: &str, name: &str| {
        post(
            format!("{source}/issues/{number}/develop"),
            json!({"name":name,"branch_repo":format!("{owner}/{repo}")}),
        )
    };
    let long_name = format!("{}/{}", "a".repeat(140), "b".repeat(120));
    assert_eq!(
        develop(first, "target", &long_name).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let created = develop(first, "target", "work")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    for (n, repo, name) in [(second, "source", "work"), (first, "other", "busy")] {
        assert_eq!(
            develop(n, repo, name).await.unwrap().status(),
            StatusCode::CREATED
        );
    }
    let links = |n| get(format!("{source}/issues/{n}/branches"));
    let rename = |new_name: &str, dry_run, sha: &str| {
        post(
            format!("{target}/refs/branches/rename"),
            json!({"name":"work","new_name":new_name,"expected_sha":sha,"dry_run":dry_run}),
        )
    };
    let sha = created["sha"].as_str().unwrap();
    assert_eq!(
        rename("busy", false, sha).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        rename("next", false, &"1".repeat(40))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert!(rename("next", true, sha)
        .await
        .unwrap()
        .status()
        .is_success());
    assert!(links(first).await["branches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|link| link["name"] == "work"));
    assert!(rename("next", false, sha)
        .await
        .unwrap()
        .status()
        .is_success());
    assert!(links(first).await["branches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|link| link["name"] == "next"));
    assert_eq!(links(second).await["branches"][0]["name"], "work");
    let delete = |repo: &str, name: &str, dry_run| {
        client
            .delete(format!(
                "{root}/{owner}/{repo}/branches/{name}?dry_run={dry_run}"
            ))
            .bearer_auth(&token)
            .send()
    };
    assert_eq!(
        delete("target", "next", true).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(links(first).await["branches"].as_array().unwrap().len(), 2);
    assert_eq!(
        delete("target", "next", false).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(links(first).await["branches"][0]["name"], "busy");
    assert_eq!(
        delete("other", "busy", false).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(links(first).await["branches"], json!([]));
    assert_eq!(links(second).await["branches"][0]["name"], "work");
    // Retired repositories are absent from the list. Their links must not
    // keep an invisible reservation on the name or block an issue transfer.
    for (n, name) in [(first, "leftover"), (second, "reusable")] {
        assert_eq!(
            develop(n, "other", name).await.unwrap().status(),
            StatusCode::CREATED
        );
    }
    assert!(client
        .delete(format!("{root}/{owner}/other"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    assert_eq!(links(first).await["branches"], json!([]));
    assert_eq!(
        develop(second, "target", "reusable")
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    assert!(post(
        format!("{source}/issues/{first}/transfer"),
        json!({"new_owner":owner, "repo_name":"target"})
    )
    .await
    .unwrap()
    .status()
    .is_success());
}
