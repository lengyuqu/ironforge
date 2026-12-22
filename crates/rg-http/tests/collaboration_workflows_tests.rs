mod common;

use std::path::Path;

use common::{create_issue, register_full, register_user, spawn_test_app_with_root};
use reqwest::{Client, RequestBuilder, StatusCode};
use rg_git::ops::{commit_tree_edits, update_ref, CommitTreeOutcome, TreeEdit};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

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
    let pending = || {
        client
            .get(format!("{repo}/review-requests"))
            .bearer_auth(&reviewer)
    };
    let items = json_response(pending(), StatusCode::OK).await;
    assert_eq!(items["pagination"]["total"], 1);
    assert_eq!(items["data"][0]["number"], number);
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

    assert_eq!(
        json_response(pending(), StatusCode::OK).await["data"],
        json!([])
    );
    // Approval of the previous head must not satisfy a new revision.
    let new_head = commit(&path, "feature/docs", "extra.txt", "Update guide");
    rg_db::ops::pull_request_ops::update_open_head_sha(&db, repo_id, "feature/docs", &new_head)
        .await
        .unwrap();
    assert_eq!(
        json_response(pending(), StatusCode::OK).await["data"][0]["number"],
        number
    );

    let revoked = client
        .delete(format!("{repo}/collaborators/{reviewer_id}"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert!(revoked.status().is_success());
    assert_eq!(
        pending().send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        json_response(work(), StatusCode::OK).await,
        json!({"assigned_issues": [], "requested_reviews": [], "failed_runs": []})
    );
}

#[tokio::test]
async fn oci_standard_manifest_and_tags_work_through_the_registry_routes() {
    let (base, db, repo_root) = spawn_test_app_with_root().await;
    let client = Client::new();
    let ping = client.get(format!("{base}/v2/")).send().await.unwrap();
    assert_eq!(ping.status(), StatusCode::UNAUTHORIZED);
    let challenge = ping.headers()["www-authenticate"].to_str().unwrap();
    let realm = challenge
        .split("realm=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(realm, format!("{base}/v2/auth/token"));
    let token = json_response(client.get(realm), StatusCode::OK).await;
    let anonymous_ping = client
        .get(format!("{base}/v2/"))
        .bearer_auth(token["token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous_ping.status(), StatusCode::UNAUTHORIZED);

    let password = format!("Aa9!{}", uuid::Uuid::new_v4());
    let owner = register_user(&base, "flow-image", "flow-image@example.com", &password).await;
    let token = json_response(
        client
            .get(realm)
            .basic_auth("flow-image", Some(password.as_str())),
        StatusCode::OK,
    )
    .await;
    let authenticated_ping = client
        .get(format!("{base}/v2/"))
        .bearer_auth(token["token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(authenticated_ping.status(), StatusCode::OK);
    let api = format!("{base}/api/v1/repos");
    json_response(
        client
            .post(&api)
            .bearer_auth(&owner)
            .json(&json!({"name": "demo", "is_private": true})),
        StatusCode::CREATED,
    )
    .await;

    let image = format!("{base}/v2/flow-image/demo");
    let upload = client
        .post(format!("{image}/blobs/uploads/"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(
        upload.status(),
        StatusCode::ACCEPTED,
        "{}",
        upload.text().await.unwrap()
    );
    let location = upload.headers()["location"].to_str().unwrap();
    let upload_id = upload.headers()["docker-upload-uuid"].to_str().unwrap();
    let session = rg_db::ops::oci_ops::find_upload(&db, upload_id)
        .await
        .unwrap()
        .unwrap();
    assert!(Path::new(&session.upload_path).starts_with(repo_root.join("_oci_uploads")));
    let config = b"{\"architecture\":\"arm64\",\"os\":\"linux\",\"rootfs\":{\"type\":\"layers\",\"diff_ids\":[]}}";
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(config)));
    let completed = client
        .put(format!("{base}{location}"))
        .query(&[("digest", &digest)])
        .bearer_auth(&owner)
        .body(config.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(completed.status(), StatusCode::CREATED);

    let media_type = "application/vnd.oci.image.manifest.v1+json";
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": media_type,
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": digest,
            "size": config.len(),
        },
        "layers": [],
    })
    .to_string();
    let manifest_url = format!("{image}/manifests/v1.0");
    let pushed = client
        .put(&manifest_url)
        .header("content-type", media_type)
        .bearer_auth(&owner)
        .body(manifest.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(
        pushed.status(),
        StatusCode::CREATED,
        "{}",
        pushed.text().await.unwrap()
    );
    let denied = client.head(&manifest_url).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let scope = "repository:flow-image/demo:pull";
    assert!(denied.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .contains(scope));
    let scoped_token = json_response(
        client
            .get(realm)
            .query(&[("scope", scope)])
            .basic_auth("flow-image", Some(password)),
        StatusCode::OK,
    )
    .await;
    let pulled = client
        .get(&manifest_url)
        .bearer_auth(scoped_token["token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(pulled.status(), StatusCode::OK);
    assert_eq!(pulled.text().await.unwrap(), manifest);

    let tags_url = format!("{api}/flow-image/demo/packages/container-tags");
    assert_eq!(
        client.get(&tags_url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let tags = json_response(client.get(&tags_url).bearer_auth(owner), StatusCode::OK).await;
    assert_eq!(tags, json!({"image": "flow-image/demo", "tags": ["v1.0"]}));
}

#[tokio::test]
async fn review_requests_filter_by_repository_before_pagination_and_dashboard_limits() {
    let (base, _, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "inbox-owner", "owner@example.com").await;
    let (reviewer, _) = register_full(&base, "inbox-reader", "reader@example.com").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let repos = format!("{api}/repos/inbox-owner");
    for (name, count) in [("quiet", 1), ("busy", 10)] {
        common::create_repo(&base, &owner, name).await;
        let repo = format!("{repos}/{name}");
        let path = root.join(format!("inbox-owner/{name}.git"));
        let base_sha = commit(&path, "main", "root", "Start");
        for i in 1..=count {
            let branch = format!("topic-{i}");
            update_ref(&path, &format!("refs/heads/{branch}"), &base_sha, "fixture").unwrap();
            commit(&path, &branch, "change", &branch);
            let pr = json_response(
                client
                    .post(format!("{repo}/pulls"))
                    .bearer_auth(&owner)
                    .json(&json!({"title":branch,"head":branch,"base":"main"})),
                StatusCode::CREATED,
            )
            .await;
            let number = pr["number"].as_i64().unwrap();
            json_response(
                client
                    .post(format!("{repo}/pulls/{number}/reviewers"))
                    .bearer_auth(&owner)
                    .json(&json!({"username":"inbox-reader"})),
                StatusCode::CREATED,
            )
            .await;
        }
    }
    let dashboard = json_response(
        client
            .get(format!("{api}/users/me/work"))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(dashboard["requested_reviews"].as_array().unwrap().len(), 8);
    let quiet = format!("{repos}/quiet/review-requests");
    assert_eq!(
        client.get(&quiet).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let mine = json_response(client.get(&quiet).bearer_auth(&owner), StatusCode::OK).await;
    assert_eq!(mine["data"], json!([]));
    let pending = json_response(client.get(&quiet).bearer_auth(&reviewer), StatusCode::OK).await;
    assert_eq!(
        pending["data"],
        json!([{"owner":"inbox-owner","repo":"quiet","number":1,"title":"topic-1"}])
    );
    let mut numbers = Vec::new();
    for page in 1..=2 {
        let result = json_response(
            client
                .get(format!(
                    "{repos}/busy/review-requests?page={page}&per_page=6"
                ))
                .bearer_auth(&reviewer),
            StatusCode::OK,
        )
        .await;
        assert_eq!(result["pagination"]["total"], 10);
        assert_eq!(result["pagination"]["has_next"], page == 1);
        numbers.extend(
            result["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|pr| pr["number"].as_i64().unwrap()),
        );
    }
    assert_eq!(numbers, (1..=10).rev().collect::<Vec<_>>());
}
