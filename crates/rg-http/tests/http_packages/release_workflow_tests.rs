//! Release notes generation and single-asset deletion.

use crate::common;
use common::{create_repo, register_full, spawn_test_app};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

async fn create_repo_init(base: &str, token: &str, name: &str) -> i64 {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "auto_init": true, "is_private": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
}

#[allow(clippy::too_many_arguments)]
async fn create_file(
    client: &Client,
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    path: &str,
    content: &str,
    message: &str,
) -> String {
    let resp = client
        .post(format!(
            "{base}/api/v1/repos/{owner}/{repo}/contents/{path}"
        ))
        .bearer_auth(token)
        .json(&json!({"branch": "main", "message": message, "content": content}))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    body["commit_sha"].as_str().unwrap().to_string()
}

async fn create_tag(client: &Client, base: &str, token: &str, owner: &str, repo: &str, name: &str) {
    let resp = client
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/refs/tags"))
        .bearer_auth(token)
        .json(&json!({"name": name, "source": "refs/heads/main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
}

async fn create_release(
    client: &Client,
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    tag: &str,
    draft: bool,
) -> Value {
    let resp = client
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/releases"))
        .bearer_auth(token)
        .json(&json!({
            "tag_name": tag,
            "title": tag,
            "body": "manual notes",
            "is_draft": draft,
            "is_prerelease": false
        }))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn generate_notes_is_reproducible_and_handles_first_range_invalid_and_empty() {
    let base = spawn_test_app().await;
    let (token, _) = register_full(&base, "notes_owner", "notes_owner@example.com").await;
    let (_reader_token, reader_id) =
        register_full(&base, "notes_reader", "notes_reader@example.com").await;
    let _repo_id = create_repo_init(&base, &token, "notes-repo").await;
    let client = Client::new();

    create_file(
        &client,
        &base,
        &token,
        "notes_owner",
        "notes-repo",
        "a.txt",
        "a\n",
        "Add feature A",
    )
    .await;
    create_tag(&client, &base, &token, "notes_owner", "notes-repo", "v1.0").await;

    let notes_url = format!("{base}/api/v1/repos/notes_owner/notes-repo/releases/generate-notes");
    let first: Value = client
        .post(&notes_url)
        .bearer_auth(&token)
        .json(&json!({"tag_name": "v1.0"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(first["previous_tag_name"].is_null());
    assert_eq!(first["tag_name"], "v1.0");
    let first_body = first["body"].as_str().unwrap();
    assert!(first_body.starts_with("## Changes\n"), "{first_body}");
    assert!(first_body.contains("Add feature A"), "{first_body}");

    // Deterministic: the same repository state produces the same document.
    let again: Value = client
        .post(&notes_url)
        .bearer_auth(&token)
        .json(&json!({"tag_name": "v1.0"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["body"], again["body"]);
    assert_eq!(first["commit_count"], again["commit_count"]);

    // Published release becomes the start point for the next version.
    create_release(
        &client,
        &base,
        &token,
        "notes_owner",
        "notes-repo",
        "v1.0",
        false,
    )
    .await;
    // Drafts must never be selected as the previous release.
    create_release(
        &client,
        &base,
        &token,
        "notes_owner",
        "notes-repo",
        "v9.9-draft",
        true,
    )
    .await;
    create_file(
        &client,
        &base,
        &token,
        "notes_owner",
        "notes-repo",
        "b.txt",
        "b\n",
        "Fix bug B",
    )
    .await;
    create_tag(&client, &base, &token, "notes_owner", "notes-repo", "v1.1").await;

    let second: Value = client
        .post(&notes_url)
        .bearer_auth(&token)
        .json(&json!({"tag_name": "v1.1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["previous_tag_name"], "v1.0");
    let second_body = second["body"].as_str().unwrap();
    assert!(
        second_body.starts_with("## Changes since v1.0\n"),
        "{second_body}"
    );
    assert!(second_body.contains("Fix bug B"), "{second_body}");
    assert!(!second_body.contains("Add feature A"), "{second_body}");
    assert_eq!(second["commit_count"], 1);

    // Explicit start tag gives the same range.
    let explicit: Value = client
        .post(&notes_url)
        .bearer_auth(&token)
        .json(&json!({"tag_name": "v1.1", "previous_tag_name": "v1.0"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(explicit["body"], second["body"]);

    // No new commits since the start tag.
    let empty: Value = client
        .post(&notes_url)
        .bearer_auth(&token)
        .json(&json!({"tag_name": "v1.1", "previous_tag_name": "v1.1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty["commit_count"], 0);
    assert_eq!(
        empty["body"],
        "## Changes since v1.1\n\nNo changes since v1.1."
    );

    // Invalid start tag is a 404 and creates nothing.
    let invalid_tag = client
        .post(&notes_url)
        .bearer_auth(&token)
        .json(&json!({"tag_name": "v1.2", "previous_tag_name": "no-such-tag"}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_tag.status(), StatusCode::NOT_FOUND);
    let invalid_target = client
        .post(&notes_url)
        .bearer_auth(&token)
        .json(&json!({"tag_name": "v1.2", "target_commitish": "no-such-branch"}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_target.status(), StatusCode::BAD_REQUEST);

    // Read-only user cannot preview notes (the route requires write access).
    client
        .post(format!(
            "{base}/api/v1/repos/notes_owner/notes-repo/collaborators"
        ))
        .bearer_auth(&token)
        .json(&json!({"user_id": reader_id, "permission": "read"}))
        .send()
        .await
        .unwrap();
    let denied = client
        .post(&notes_url)
        .bearer_auth(&_reader_token)
        .json(&json!({"tag_name": "v1.1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn deleting_one_asset_keeps_the_other_files_of_the_release() {
    let base = spawn_test_app().await;
    let (token, _) = register_full(&base, "asset_owner", "asset_owner@example.com").await;
    let (reader_token, reader_id) =
        register_full(&base, "asset_reader", "asset_reader@example.com").await;
    create_repo(&base, &token, "asset-repo").await;
    let client = Client::new();
    let release = create_release(
        &client,
        &base,
        &token,
        "asset_owner",
        "asset-repo",
        "v1.0",
        false,
    )
    .await;
    let release_id = release["id"].as_i64().unwrap();
    let assets_url =
        format!("{base}/api/v1/repos/asset_owner/asset-repo/releases/{release_id}/assets");
    for (name, bytes) in [
        ("one.bin", b"first".as_slice()),
        ("two.bin", b"second".as_slice()),
    ] {
        let resp = client
            .post(&assets_url)
            .bearer_auth(&token)
            .header("x-asset-filename", name)
            .header("content-type", "application/octet-stream")
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }
    let assets: Vec<Value> = client
        .get(&assets_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(assets.len(), 2);
    let one = assets
        .iter()
        .find(|asset| asset["filename"] == "one.bin")
        .unwrap();
    let two = assets
        .iter()
        .find(|asset| asset["filename"] == "two.bin")
        .unwrap();
    let one_id = one["id"].as_i64().unwrap();
    let two_id = two["id"].as_i64().unwrap();

    // A read-only collaborator may download but not delete.
    client
        .post(format!(
            "{base}/api/v1/repos/asset_owner/asset-repo/collaborators"
        ))
        .bearer_auth(&token)
        .json(&json!({"user_id": reader_id, "permission": "read"}))
        .send()
        .await
        .unwrap();
    let denied = client
        .delete(format!(
            "{base}/api/v1/repos/asset_owner/asset-repo/releases/assets/{one_id}"
        ))
        .bearer_auth(&reader_token)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let deleted = client
        .delete(format!(
            "{base}/api/v1/repos/asset_owner/asset-repo/releases/assets/{one_id}"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    let remaining: Vec<Value> = client
        .get(&assets_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["filename"], "two.bin");
    let download = client
        .get(format!(
            "{base}/api/v1/repos/asset_owner/asset-repo/releases/assets/{two_id}/download"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(download.bytes().await.unwrap().as_ref(), b"second");
    let gone = client
        .get(format!(
            "{base}/api/v1/repos/asset_owner/asset-repo/releases/assets/{one_id}/download"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    // A second delete of the same asset is a clean 404, not a second success.
    let again = client
        .delete(format!(
            "{base}/api/v1/repos/asset_owner/asset-repo/releases/assets/{one_id}"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::NOT_FOUND);
}
