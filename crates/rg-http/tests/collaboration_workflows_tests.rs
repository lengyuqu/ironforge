mod common;

use std::path::Path;

use common::{create_issue, register_full, spawn_test_app_with_root};
use reqwest::{Client, RequestBuilder, StatusCode};
use rg_git::ops::{commit_tree_edits, update_ref, CommitTreeOutcome, TreeEdit};
use serde_json::{json, Value};

async fn json_response(request: RequestBuilder, status: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(actual, status, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn commit(path: &Path, branch: &str, filename: &str, message: &str) -> String {
    let outcome = commit_tree_edits(
        path,
        branch,
        None,
        &[TreeEdit::SetFile {
            path: filename.into(),
            content: format!("{message}\n").into_bytes(),
            expected_blob_sha: None,
        }],
        message,
        "Workflow fixture",
        "workflow@example.com",
        true,
    )
    .unwrap();
    match outcome {
        CommitTreeOutcome::Committed(sha) => sha,
        other => panic!("could not commit fixture: {other:?}"),
    }
}

#[tokio::test]
async fn branch_preview_and_related_runs_use_the_correct_commits() {
    let (base, db, repo_root) = spawn_test_app_with_root().await;
    let (owner, owner_id) = register_full(&base, "flow-owner", "flow-owner@example.com").await;
    let (reviewer, reviewer_id) =
        register_full(&base, "flow-reviewer", "flow-reviewer@example.com").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let repo = format!("{api}/repos/flow-owner/flow-demo");
    let created = json_response(
        client
            .post(format!("{api}/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "flow-demo", "default_branch": "trunk", "is_private": true})),
        StatusCode::CREATED,
    )
    .await;
    let repo_id = created["id"].as_i64().unwrap();
    let path = repo_root.join("flow-owner/flow-demo.git");
    let common = commit(&path, "trunk", "root.txt", "Start");
    update_ref(&path, "refs/heads/feature/docs", &common, "fixture").unwrap();
    let trunk = commit(&path, "trunk", "base-only.txt", "Only on trunk");
    let head = commit(&path, "feature/docs", "docs/guide.md", "Add guide");
    update_ref(&path, "refs/heads/duplicate", &trunk, "fixture").unwrap();

    let compare = |token: &str, source: &str| {
        client
            .get(format!("{repo}/pulls/compare"))
            .bearer_auth(token)
            .query(&[("base", "trunk"), ("head", source)])
    };
    assert_eq!(
        compare(&reviewer, "feature/docs")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let preview = json_response(compare(&owner, "feature/docs"), StatusCode::OK).await;
    assert_eq!(preview["base_sha"], trunk);
    assert_eq!(preview["head_sha"], head);
    assert_eq!(
        preview["commits"],
        json!([{"sha": head, "title": "Add guide"}])
    );
    assert_eq!(preview["diff"]["stats"]["files_changed"], 1);
    assert_eq!(preview["diff"]["files_changed"][0]["path"], "docs/guide.md");
    assert!(preview["diff"]["files_changed"][0]["patch"]
        .as_str()
        .unwrap()
        .contains("+Add guide"));
    assert_eq!(preview["existing_open_pull_requests"], json!([]));
    let empty = json_response(compare(&owner, "duplicate"), StatusCode::OK).await;
    assert_eq!(empty["commits"], json!([]));
    assert_eq!(empty["diff"]["stats"]["files_changed"], 0);

    let pull = json_response(
        client
            .post(format!("{repo}/pulls"))
            .bearer_auth(&owner)
            .json(&json!({"title": "Add guide", "base": "trunk", "head": "feature/docs"})),
        StatusCode::CREATED,
    )
    .await;
    let number = pull["number"].as_i64().unwrap();
    let pull_url = format!("{repo}/pulls/{number}");
    let existing = json_response(compare(&owner, "feature/docs"), StatusCode::OK).await;
    assert_eq!(existing["existing_open_pull_requests"], json!([number]));
    let diff = json_response(
        client.get(format!("{pull_url}/diff")).bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["diff"], diff);

    let released = rg_db::ops::pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &trunk,
        "refs/heads/trunk",
        "manual",
        Some(owner_id),
    )
    .await
    .unwrap();
    let checked = rg_db::ops::pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &head,
        "refs/heads/feature/docs",
        "manual",
        Some(reviewer_id),
    )
    .await
    .unwrap();
    rg_db::ops::pipeline_ops::update_pipeline_status(&db, checked.id, "failed", None, None)
        .await
        .unwrap();

    let checks = json_response(
        client
            .get(format!("{pull_url}/pipelines"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(checks, json!([{"id": checked.id, "status": "failed"}]));
    update_ref(&path, "refs/tags/v1.0.0", &trunk, "fixture").unwrap();
    let release = json_response(
        client.post(format!("{repo}/releases")).bearer_auth(&owner)
            .json(&json!({"title": "Workflow release", "tag_name": "v1.0.0", "target_commitish": "trunk"})),
        StatusCode::CREATED,
    ).await;
    let release_id = release["id"].as_i64().unwrap();
    let release_runs = json_response(
        client
            .get(format!("{repo}/releases/{release_id}/pipelines"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        release_runs,
        json!([{"id": released.id, "status": "pending"}])
    );

    json_response(
        client
            .post(format!("{repo}/collaborators"))
            .bearer_auth(&owner)
            .json(&json!({"user_id": reviewer_id, "permission": "read"})),
        StatusCode::CREATED,
    )
    .await;
    let (issue_id, _) = create_issue(
        &base,
        &owner,
        "flow-owner",
        "flow-demo",
        "Write documentation",
    )
    .await;
    rg_db::ops::issue_assignee_ops::set_assignees(&db, issue_id, &[reviewer_id])
        .await
        .unwrap();
    json_response(
        client
            .post(format!("{pull_url}/reviewers"))
            .bearer_auth(&owner)
            .json(&json!({"username": "flow-reviewer"})),
        StatusCode::CREATED,
    )
    .await;

    let work = || {
        client
            .get(format!("{api}/users/me/work"))
            .bearer_auth(&reviewer)
    };
    let inbox = json_response(work(), StatusCode::OK).await;
    assert_eq!(inbox["assigned_issues"][0]["title"], "Write documentation");
    assert_eq!(inbox["requested_reviews"][0]["title"], "Add guide");
    assert_eq!(inbox["failed_runs"][0]["number"], checked.id);

    json_response(
        client
            .post(format!("{pull_url}/reviews"))
            .bearer_auth(&reviewer)
            .json(&json!({"action": "approve"})),
        StatusCode::CREATED,
    )
    .await;
    let after_review = json_response(work(), StatusCode::OK).await;
    assert_eq!(after_review["requested_reviews"], json!([]));

    let revoked = client
        .delete(format!("{repo}/collaborators/{reviewer_id}"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert!(revoked.status().is_success());
    assert_eq!(
        json_response(work(), StatusCode::OK).await,
        json!({"assigned_issues": [], "requested_reviews": [], "failed_runs": []})
    );
}
