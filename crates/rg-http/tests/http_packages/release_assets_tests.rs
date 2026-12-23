//! Release target resolution, tag source, generated notes and source archive
//! contracts used by the P2 release-assets group.

use crate::common;

use common::{register_user, spawn_test_app};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

const PW: &str = "Qz7$wRtm";

async fn register(base: &str, name: &str) -> String {
    register_user(base, name, &format!("{name}@example.com"), PW).await
}

async fn create_repo(base: &str, token: &str, name: &str, private: bool) -> i64 {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "auto_init": true, "is_private": private}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create repo failed: {}", resp.status());
    resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
}

async fn add_file(
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    path: &str,
    content: &str,
) -> String {
    let resp = Client::new()
        .post(format!(
            "{base}/api/v1/repos/{owner}/{repo}/contents/{path}"
        ))
        .bearer_auth(token)
        .json(&json!({"message": format!("add {path}"), "content": content}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "add file failed: {}", resp.status());
    resp.json::<Value>().await.unwrap()["commit_sha"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn create_release(
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    body: Value,
) -> (StatusCode, Value) {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/releases"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let value = resp.json().await.unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn release_create_resolves_target_ref_and_sha_and_rejects_unknown() {
    let base = spawn_test_app().await;
    let owner = register(&base, "tgtowner").await;
    create_repo(&base, &owner, "tgtrepo", false).await;

    // Default target resolves the default branch to its commit SHA.
    let (status, first) = create_release(
        &base,
        &owner,
        "tgtowner",
        "tgtrepo",
        json!({"tag_name": "v1", "title": "v1"}),
    )
    .await;
    assert_eq!(status, 201, "{first}");
    let first_sha = first["target_commitish"].as_str().unwrap().to_string();
    assert_eq!(first_sha.len(), 40, "{first_sha}");

    // A new commit moves the branch; a release pinned to the old SHA keeps it.
    let main_sha = add_file(&base, &owner, "tgtowner", "tgtrepo", "a.txt", "first").await;
    assert_ne!(main_sha, first_sha);
    let (status, branch_release) = create_release(
        &base,
        &owner,
        "tgtowner",
        "tgtrepo",
        json!({"tag_name": "train/v2", "title": "v2", "target_commitish": "main"}),
    )
    .await;
    assert_eq!(status, 201, "{branch_release}");
    assert_eq!(branch_release["target_commitish"], main_sha);

    let _ = add_file(&base, &owner, "tgtowner", "tgtrepo", "b.txt", "second").await;
    let (status, pinned) = create_release(
        &base,
        &owner,
        "tgtowner",
        "tgtrepo",
        json!({
            "tag_name": "train/v1",
            "title": "pinned",
            "target_commitish": first_sha
        }),
    )
    .await;
    assert_eq!(status, 201, "{pinned}");
    assert_eq!(pinned["target_commitish"], first_sha);

    // An explicit bogus target is refused before a release row is written.
    let (status, refused) = create_release(
        &base,
        &owner,
        "tgtowner",
        "tgtrepo",
        json!({"tag_name": "v9", "title": "bad", "target_commitish": "no-such-ref"}),
    )
    .await;
    assert_eq!(status, 400, "{refused}");
    let list = Client::new()
        .get(format!("{base}/api/v1/repos/tgtowner/tgtrepo/releases"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(list["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["tag_name"] != "v9"));
}

#[tokio::test]
async fn tag_source_and_generate_notes_report_commits_and_no_changes() {
    let base = spawn_test_app().await;
    let owner = register(&base, "srcowner").await;
    create_repo(&base, &owner, "srcrepo", true).await;
    let second = add_file(&base, &owner, "srcowner", "srcrepo", "a.txt", "hello").await;

    // Lightweight tag via the existing refs API.
    let tagged = Client::new()
        .post(format!("{base}/api/v1/repos/srcowner/srcrepo/refs/tags"))
        .bearer_auth(&owner)
        .json(&json!({"name": "v1", "source": second}))
        .send()
        .await
        .unwrap();
    assert_eq!(tagged.status(), 201, "tag failed: {}", tagged.status());

    let source = Client::new()
        .get(format!("{base}/api/v1/repos/srcowner/srcrepo/git/tags/v1"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(source.status(), 200);
    let source: Value = source.json().await.unwrap();
    assert_eq!(source["tag"], "v1");
    assert_eq!(source["commit_sha"], second);
    assert_eq!(source["annotated"], false);
    assert!(source["message"].as_str().unwrap().contains("add a.txt"));

    let missing = Client::new()
        .get(format!(
            "{base}/api/v1/repos/srcowner/srcrepo/git/tags/nope"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);

    // Permission boundary: anonymous 401, outsider 403 on the private repo.
    let anonymous = Client::new()
        .get(format!("{base}/api/v1/repos/srcowner/srcrepo/git/tags/v1"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    let outsider = register(&base, "srcoutsider").await;
    let denied = Client::new()
        .get(format!("{base}/api/v1/repos/srcowner/srcrepo/git/tags/v1"))
        .bearer_auth(&outsider)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);

    let notes = Client::new()
        .post(format!(
            "{base}/api/v1/repos/srcowner/srcrepo/releases/generate-notes"
        ))
        .bearer_auth(&owner)
        .json(&json!({"tag_name": "v1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(notes.status(), 200);
    let notes: Value = notes.json().await.unwrap();
    assert!(notes["commit_count"].as_u64().unwrap() >= 2, "{notes}");
    assert!(notes["body"].as_str().unwrap().contains("## Changes"));

    // Publish v1 from the tagged commit, then add a commit for v2.
    let (status, created) = create_release(
        &base,
        &owner,
        "srcowner",
        "srcrepo",
        json!({"tag_name": "v1", "title": "v1", "target_commitish": "v1"}),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["target_commitish"], second);
    let third = add_file(&base, &owner, "srcowner", "srcrepo", "b.txt", "world").await;
    let notes = Client::new()
        .post(format!(
            "{base}/api/v1/repos/srcowner/srcrepo/releases/generate-notes"
        ))
        .bearer_auth(&owner)
        .json(&json!({"tag_name": "v2"}))
        .send()
        .await
        .unwrap();
    assert_eq!(notes.status(), 200);
    let notes: Value = notes.json().await.unwrap();
    assert_eq!(notes["previous_tag_name"], "v1");
    assert_eq!(notes["commit_count"], 1, "{notes}");
    assert!(notes["body"]
        .as_str()
        .unwrap()
        .contains("## Changes since v1"));

    // Same target as the previous release: explicit no-changes body.
    let same = Client::new()
        .post(format!(
            "{base}/api/v1/repos/srcowner/srcrepo/releases/generate-notes"
        ))
        .bearer_auth(&owner)
        .json(&json!({"tag_name": "v2-copy", "target_commitish": "v1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(same.status(), 200);
    let same: Value = same.json().await.unwrap();
    assert_eq!(same["commit_count"], 0, "{same}");
    assert!(same["body"]
        .as_str()
        .unwrap()
        .contains("No changes since v1"));

    // A bogus explicit start tag is a 404.
    let bad_prev = Client::new()
        .post(format!(
            "{base}/api/v1/repos/srcowner/srcrepo/releases/generate-notes"
        ))
        .bearer_auth(&owner)
        .json(&json!({"tag_name": "v3", "previous_tag_name": "missing"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_prev.status(), 404);
    let _ = third;
}

#[tokio::test]
async fn release_archive_is_built_from_the_resolved_target_commit() {
    let base = spawn_test_app().await;
    let owner = register(&base, "arcowner").await;
    create_repo(&base, &owner, "arcrepo", true).await;
    let first = add_file(&base, &owner, "arcowner", "arcrepo", "a.txt", "first").await;

    let (status, release) = create_release(
        &base,
        &owner,
        "arcowner",
        "arcrepo",
        json!({"tag_name": "v1", "title": "v1", "target_commitish": first}),
    )
    .await;
    assert_eq!(status, 201, "{release}");
    let id = release["id"].as_i64().unwrap();
    // Move the branch after the release; the archive must stay on `first`.
    let moved = add_file(&base, &owner, "arcowner", "arcrepo", "b.txt", "second").await;
    assert_ne!(moved, first);

    let client = Client::new();
    let archive_url =
        format!("{base}/api/v1/repos/arcowner/arcrepo/releases/{id}/archive/source.zip");
    let resp = client
        .get(&archive_url)
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("x-commit-sha")
            .and_then(|v| v.to_str().ok()),
        Some(first.as_str())
    );
    let release_bytes = resp.bytes().await.unwrap();

    // Identical to the plain archive endpoint pinned at the release target.
    let pinned = client
        .get(format!(
            "{base}/api/v1/repos/arcowner/arcrepo/archive/{first}.zip"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(release_bytes, pinned);
    let moved_archive = client
        .get(format!(
            "{base}/api/v1/repos/arcowner/arcrepo/archive/{moved}.zip"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_ne!(release_bytes, moved_archive);

    // Private repository boundary and unsupported format.
    assert_eq!(client.get(&archive_url).send().await.unwrap().status(), 401);
    let outsider = register(&base, "arcoutsider").await;
    assert_eq!(
        client
            .get(&archive_url)
            .bearer_auth(&outsider)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let bad = client
        .get(format!(
            "{base}/api/v1/repos/arcowner/arcrepo/releases/{id}/archive/source.rar"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
}

#[tokio::test]
async fn ambiguous_release_target_needs_a_namespace_and_tag_lookup_is_literal() {
    let base = spawn_test_app().await;
    let owner = register(&base, "release-refs").await;
    create_repo(&base, &owner, "demo", false).await;
    let repo = format!("{base}/api/v1/repos/release-refs/demo");
    let tag = add_file(&base, &owner, "release-refs", "demo", "tag.txt", "tag").await;
    let branch = add_file(
        &base,
        &owner,
        "release-refs",
        "demo",
        "branch.txt",
        "branch",
    )
    .await;
    let client = Client::new();
    let response = client
        .post(format!("{repo}/refs/tags"))
        .bearer_auth(&owner)
        .json(&json!({"name":"main","source":tag}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    let (code, _) = create_release(
        &base,
        &owner,
        "release-refs",
        "demo",
        json!({"tag_name":"ambiguous","title":"release","target_commitish":"main"}),
    )
    .await;
    assert_eq!(code, 400);
    for (target, previous, status) in [
        (Some("main"), None, 400),
        (None, Some("main~1"), 404),
        (None, Some("main"), 200),
    ] {
        let response = client
            .post(format!("{repo}/releases/generate-notes"))
            .bearer_auth(&owner)
            .json(&json!({
                "tag_name": "preview",
                "target_commitish": target,
                "previous_tag_name": previous
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 200 {
            assert_eq!(response.json::<Value>().await.unwrap()["commit_count"], 1);
        }
    }
    for (name, target, expected) in [
        ("by-branch", Some("refs/heads/main"), &branch),
        ("by-tag", Some("refs/tags/main"), &tag),
        ("default", None, &branch),
    ] {
        let (code, body) = create_release(
            &base,
            &owner,
            "release-refs",
            "demo",
            json!({"tag_name":name,"title":name,"target_commitish":target}),
        )
        .await;
        assert_eq!(code, 201, "{body}");
        assert_eq!(body["target_commitish"], expected.as_str());
    }
    // A tag endpoint must not evaluate a revision expression as another tag.
    let response = client
        .get(format!("{repo}/git/tags/main~1"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
}

#[tokio::test]
async fn notes_follow_the_previous_release_commit_without_a_git_tag() {
    let base = spawn_test_app().await;
    let owner = register(&base, "notes-pin").await;
    create_repo(&base, &owner, "demo", true).await;
    let first = add_file(&base, &owner, "notes-pin", "demo", "first.txt", "a").await;
    let (status, _) = create_release(
        &base,
        &owner,
        "notes-pin",
        "demo",
        json!({"tag_name":"v1","title":"published","target_commitish":first}),
    )
    .await;
    assert_eq!(status, 201);
    let client = Client::new();
    let repo = format!("{base}/api/v1/repos/notes-pin/demo");
    let notes = |previous: Option<&str>| {
        client
            .post(format!("{repo}/releases/generate-notes"))
            .bearer_auth(&owner)
            .json(&json!({"tag_name":"v2","previous_tag_name":previous}))
            .send()
    };
    let response = notes(None).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().await.unwrap()["commit_count"], 0);
    assert_eq!(notes(Some("v1")).await.unwrap().status(), 404);

    let second = add_file(&base, &owner, "notes-pin", "demo", "second.txt", "b").await;
    let response = client
        .post(format!("{repo}/refs/tags"))
        .bearer_auth(&owner)
        .json(&json!({"name":"v1","source":second}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    // A tag created later must not silently move an implicit release range.
    for (previous, count) in [(None, 1), (Some("v1"), 0)] {
        let data = notes(previous)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(data["previous_tag_name"], "v1");
        assert_eq!(data["commit_count"], count);
    }
}
