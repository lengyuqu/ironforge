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

#[tokio::test]
async fn uploads_are_serialized_retries_are_idempotent_and_only_the_expected_id_is_replaced() {
    let (base, _) = common::spawn_test_app_on_env_db().await;
    let owner = register(&base, "assetwriter").await;
    create_repo(&base, &owner, "demo", true).await;
    let (code, r) = create_release(
        &base,
        &owner,
        "assetwriter",
        "demo",
        json!({"tag_name":"v1","title":"demo"}),
    )
    .await;
    assert_eq!(code, 201);
    let client = Client::new();
    let root = format!("{base}/api/v1/repos/assetwriter/demo/releases");
    let url = format!("{root}/{}/assets", r["id"]);
    let put = |body: &'static str, expected: Option<i64>| {
        let req = match expected {
            None => client.post(&url),
            Some(id) => client
                .put(&url)
                .header("x-expected-asset-id", id.to_string()),
        };
        req.bearer_auth(&owner)
            .header("x-asset-filename", "demo.bin")
            .body(body)
            .send()
    };
    let (a, b) = tokio::join!(put("old", None), put("old", None));
    let a = a
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let b = b
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(a["id"], b["id"]);
    assert!(a.get("storage_key").is_none() && a.get("name_key").is_none());
    let id = a["id"].as_i64().unwrap();
    assert_eq!(put("other", None).await.unwrap().status(), 409);
    assert_eq!(put("other", Some(0)).await.unwrap().status(), 409);
    let get = |path: String| client.get(path).bearer_auth(&owner).send();
    let verify = get(format!("{root}/assets/{id}?verify=true"))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(verify["content_sha256"], a["sha256"]);
    assert_eq!(verify["content_size"], 3);
    assert_eq!(
        get(format!("{root}/assets/{id}"))
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["download_count"],
        0
    );
    assert_eq!(
        client
            .get(format!("{root}/assets/{id}?verify=true"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let (left, right) = tokio::join!(put("a", Some(id)), put("b", Some(id)));
    let mut responses = [left.unwrap(), right.unwrap()];
    responses.sort_by_key(|r| r.status());
    let [success, stale] = responses;
    assert_eq!(success.status(), 201);
    assert_eq!(stale.status(), 409);
    let current = success.json::<Value>().await.unwrap();
    assert_ne!(current["id"], id);
    let assets = get(url.clone())
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    assert_eq!(assets, vec![current.clone()]);
    assert_eq!(
        get(format!("{root}/assets/{id}/download"))
            .await
            .unwrap()
            .status(),
        404
    );
    let body = get(format!("{root}/assets/{}/download", current["id"]))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(matches!(body.as_str(), "a" | "b"));
    assert_eq!(
        client
            .put(&url)
            .bearer_auth(&owner)
            .header("x-asset-filename", "demo.bin")
            .body("blocked")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        get(url).await.unwrap().json::<Value>().await.unwrap()[0]["download_count"],
        1
    );
}

#[tokio::test]
async fn asset_bytes_follow_rename_transfer_and_name_reuse_and_recover_old_locations() {
    use sea_orm::{ActiveModelTrait, IntoActiveModel, Set};
    let (base, db, root) = common::spawn_test_app_with_root().await;
    let token = register(&base, "relmove").await;
    create_repo(&base, &token, "before", true).await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let old = format!("{api}/repos/relmove/before");
    let (status, release) = create_release(
        &base,
        &token,
        "relmove",
        "before",
        json!({"tag_name":"v1","title":"fixture"}),
    )
    .await;
    assert_eq!(status, 201);
    let rid = release["id"].as_i64().unwrap();
    let mut ids = Vec::new();
    for name in ["new", "legacy", "moved", "no-digest"] {
        let metadata = client
            .post(format!("{old}/releases/{rid}/assets"))
            .bearer_auth(&token)
            .header("x-asset-filename", name)
            .body(name)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let id = metadata["id"].as_i64().unwrap();
        ids.push(id);
        if name == "new" {
            continue;
        }
        let row = rg_db::ops::release_ops::find_asset_by_id(&db, id)
            .await
            .unwrap()
            .unwrap();
        let namespace = if name == "legacy" {
            "before"
        } else {
            "earlier"
        };
        let loc = root.join(format!("releases/relmove/{namespace}/{rid}/{id}/{name}"));
        std::fs::create_dir_all(loc.parent().unwrap()).unwrap();
        std::fs::rename(root.join(row.storage_key.as_ref().unwrap()), &loc).unwrap();
        let mut model = row.into_active_model();
        model.storage_key = Set(Some("legacy/relmove/before".into()));
        if name == "no-digest" {
            model.sha256 = Set(None);
        }
        model.update(&db).await.unwrap();
    }
    let info = client
        .get(&old)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    client
        .post(format!("{old}/rename"))
        .bearer_auth(&token)
        .json(&json!({"new_name":"after","expected_version":info["settings_version"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    create_repo(&base, &token, "before", true).await;
    let download = |repo: &str, id: i64| {
        client
            .get(format!("{repo}/releases/assets/{id}/download"))
            .bearer_auth(&token)
            .send()
    };
    assert_eq!(download(&old, ids[0]).await.unwrap().status(), 404);
    let renamed = format!("{api}/repos/relmove/after");
    assert_eq!(
        download(&renamed, ids[0])
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "new"
    );
    client
        .post(format!("{api}/orgs"))
        .bearer_auth(&token)
        .json(&json!({"name":"movegroup"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(format!("{renamed}/transfer"))
        .bearer_auth(&token)
        .json(&json!({"new_owner":"movegroup"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let moved = format!("{api}/repos/movegroup/after");
    for (id, expected) in ids.iter().zip(["new", "legacy", "moved"]) {
        let response = download(&moved, *id).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), expected);
    }
    let repaired = rg_db::ops::release_ops::find_asset_by_id(&db, ids[2])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        repaired.storage_key,
        Some(format!("releases/relmove/earlier/{rid}/{}/moved", ids[2]))
    );
    assert_eq!(download(&moved, ids[3]).await.unwrap().status(), 404);
    let response = client
        .delete(format!("{moved}/releases/assets/{}", ids[2]))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    assert!(!root.join(repaired.storage_key.unwrap()).exists());
}
