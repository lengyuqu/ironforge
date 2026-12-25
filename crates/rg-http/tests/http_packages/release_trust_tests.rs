//! Explicit default-stable release markers and detached publisher
//! attestations: lifecycle, fallback, concurrency, auth, validation, retry and
//! invalidation after asset/identity changes.

use crate::common;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use common::{register_full, spawn_test_app_on_env_db};
use ed25519_dalek::{Signer, SigningKey};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn unique(prefix: &str) -> String {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}{t:x}{n}")
}

const SIGNING_SEED: [u8; 32] = [7u8; 32];

fn build_manifest(
    repo_id: i64,
    release_id: i64,
    instance: &str,
    tag: &str,
    target: &str,
    assets: Vec<Value>,
) -> Value {
    json!({
        "schema": "ironforge.release-manifest.v1",
        "instance": instance,
        "repository_id": repo_id,
        "release_id": release_id,
        "tag_name": tag,
        "target_commitish": target,
        "assets": assets,
    })
}

#[derive(Serialize, Deserialize)]
struct CanonicalAsset {
    id: i64,
    filename: String,
    size: i64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
struct CanonicalManifest {
    schema: String,
    instance: String,
    repository_id: i64,
    release_id: i64,
    tag_name: String,
    target_commitish: String,
    assets: Vec<CanonicalAsset>,
}

fn signing_bytes(manifest: &Value) -> Vec<u8> {
    let parsed: CanonicalManifest = serde_json::from_value(manifest.clone()).unwrap();
    let mut bytes = b"ironforge.release-manifest.v1\n".to_vec();
    bytes.extend_from_slice(&serde_json::to_vec(&parsed).unwrap());
    bytes
}

fn sign_manifest(seed: [u8; 32], manifest: &Value) -> (String, String) {
    let key = SigningKey::from_bytes(&seed);
    let message = signing_bytes(manifest);
    let signature = key.sign(&message);
    (
        STANDARD.encode(key.verifying_key().as_bytes()),
        STANDARD.encode(signature.to_bytes()),
    )
}

async fn create_repo_init(base: &str, token: &str, name: &str, private: bool) -> i64 {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "auto_init": true, "is_private": private}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
}

async fn create_release(
    client: &Client,
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    body: Value,
) -> (StatusCode, Value) {
    let resp = client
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

async fn patch_release(
    client: &Client,
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    id: i64,
    body: Value,
) -> (StatusCode, Value) {
    let resp = client
        .patch(format!("{base}/api/v1/repos/{owner}/{repo}/releases/{id}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let value = resp.json().await.unwrap_or(Value::Null);
    (status, value)
}

#[allow(clippy::too_many_arguments)]
async fn upload_asset(
    client: &Client,
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    release_id: i64,
    filename: &str,
    bytes: &[u8],
) -> Value {
    let resp = client
        .post(format!(
            "{base}/api/v1/repos/{owner}/{repo}/releases/{release_id}/assets"
        ))
        .bearer_auth(token)
        .header("x-asset-filename", filename)
        .header("content-type", "application/octet-stream")
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body
}

fn asset_manifest_row(asset: &Value) -> Value {
    json!({
        "id": asset["id"].as_i64().unwrap(),
        "filename": asset["filename"].as_str().unwrap(),
        "size": asset["size"].as_i64().unwrap(),
        "sha256": asset["sha256"].as_str().unwrap(),
    })
}

#[tokio::test]
async fn explicit_latest_lifecycle_validation_and_fallback() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let owner_name = unique("lo");
    let (owner, _) = register_full(&base, &owner_name, &format!("{owner_name}@example.com")).await;
    let repo_name = unique("lr");
    create_repo_init(&base, &owner, &repo_name, false).await;
    let client = Client::new();

    let empty = client
        .get(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_name}/releases"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(empty.get("effective_latest_id"), Some(&Value::Null));

    let (status, v1) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        json!({"tag_name": "v1.0.0", "title": "v1"}),
    )
    .await;
    assert_eq!(status, 201, "{v1}");
    assert_eq!(v1["is_latest"], false);
    let (status, v2) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        json!({"tag_name": "v2.0.0", "title": "v2"}),
    )
    .await;
    assert_eq!(status, 201, "{v2}");
    let (status, rc) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        json!({"tag_name": "v3.0.0-rc", "title": "rc", "is_prerelease": true}),
    )
    .await;
    assert_eq!(status, 201, "{rc}");
    let (status, draft) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        json!({"tag_name": "v4-draft", "title": "draft", "is_draft": true}),
    )
    .await;
    assert_eq!(status, 201, "{draft}");

    // Pin an older stable release explicitly.
    let (status, pinned) = patch_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        v1["id"].as_i64().unwrap(),
        json!({"is_latest": true}),
    )
    .await;
    assert_eq!(status, 200, "{pinned}");
    assert_eq!(pinned["is_latest"], true);
    for page in [1, 2] {
        let result: Value = client
            .get(format!(
                "{base}/api/v1/repos/{owner_name}/{repo_name}/releases?per_page=2&page={page}"
            ))
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["effective_latest_id"], v1["id"]);
        let items = result["data"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items.iter().any(|r| r["id"] == v1["id"]), page == 2);
    }
    let (status, newer) = patch_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        v2["id"].as_i64().unwrap(),
        json!({"is_latest": true}),
    )
    .await;
    assert_eq!(status, 200, "{newer}");
    assert_eq!(newer["is_latest"], true);
    let old_after = client
        .get(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_name}/releases/{}",
            v1["id"]
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(old_after["is_latest"], false);

    // Clear restores automatic selection (no explicit marker anywhere).
    let (status, cleared) = patch_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        v2["id"].as_i64().unwrap(),
        json!({"is_latest": false}),
    )
    .await;
    assert_eq!(status, 200, "{cleared}");
    assert_eq!(cleared["is_latest"], false);
    let list: Value = client
        .get(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_name}/releases"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["effective_latest_id"], v2["id"]);
    assert!(list["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|release| release["is_latest"] == false));

    // Drafts and pre-releases can never be explicit latest.
    for target in [&draft, &rc] {
        let (status, refused) = patch_release(
            &client,
            &base,
            &owner,
            &owner_name,
            &repo_name,
            target["id"].as_i64().unwrap(),
            json!({"is_latest": true}),
        )
        .await;
        assert_eq!(status, 400, "{refused}");
    }
    let (status, refused) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        json!({"tag_name": "v5-draft", "title": "d", "is_draft": true, "is_latest": true}),
    )
    .await;
    assert_eq!(status, 400, "{refused}");

    // Turning the pinned release into a pre-release clears its marker.
    let (status, _) = patch_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        v1["id"].as_i64().unwrap(),
        json!({"is_latest": true}),
    )
    .await;
    assert_eq!(status, 200);
    let (status, demoted) = patch_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        v1["id"].as_i64().unwrap(),
        json!({"is_prerelease": true}),
    )
    .await;
    assert_eq!(status, 200, "{demoted}");
    assert_eq!(demoted["is_latest"], false);

    // Trailing marker can be cleared explicitly.
    let (status, _) = patch_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        v2["id"].as_i64().unwrap(),
        json!({"is_latest": true}),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = patch_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        v2["id"].as_i64().unwrap(),
        json!({"is_latest": false}),
    )
    .await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn concurrent_latest_assignments_leave_exactly_one_marker() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let owner_name = unique("co");
    let (owner, _) = register_full(&base, &owner_name, &format!("{owner_name}@example.com")).await;
    let repo_name = unique("cr");
    create_repo_init(&base, &owner, &repo_name, false).await;
    let client = Client::new();
    let mut ids = Vec::new();
    for i in 0..6 {
        let (status, value) = create_release(
            &client,
            &base,
            &owner,
            &owner_name,
            &repo_name,
            json!({"tag_name": format!("v{i}.0.0"), "title": format!("v{i}")}),
        )
        .await;
        assert_eq!(status, 201, "{value}");
        ids.push(value["id"].as_i64().unwrap());
    }
    let mut tasks = Vec::new();
    for id in ids {
        let base = base.clone();
        let owner = owner.clone();
        let owner_name = owner_name.clone();
        let repo_name = repo_name.clone();
        tasks.push(tokio::spawn(async move {
            let client = Client::new();
            let resp = client
                .patch(format!(
                    "{base}/api/v1/repos/{owner_name}/{repo_name}/releases/{id}"
                ))
                .bearer_auth(&owner)
                .json(&json!({"is_latest": true}))
                .send()
                .await
                .unwrap();
            resp.status().as_u16()
        }));
    }
    for task in tasks {
        let status = task.await.unwrap();
        assert_eq!(status, 200, "conditional latest update should serialize");
    }
    let list: Value = client
        .get(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_name}/releases"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let marked: Vec<_> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|release| release["is_latest"] == true)
        .collect();
    assert_eq!(marked.len(), 1, "exactly one explicit latest: {list}");
}

#[tokio::test]
async fn attestation_auth_validation_retry_invalidation_and_rename() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let owner_name = unique("ao");
    let outsider_name = unique("au");
    let (owner, _) = register_full(&base, &owner_name, &format!("{owner_name}@example.com")).await;
    let (outsider, _) = register_full(
        &base,
        &outsider_name,
        &format!("{outsider_name}@example.com"),
    )
    .await;
    let repo_name = unique("ar");
    let repo_id = create_repo_init(&base, &owner, &repo_name, false).await;
    let client = Client::new();
    let (status, release) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        json!({"tag_name": "v1.0.0", "title": "v1"}),
    )
    .await;
    assert_eq!(status, 201, "{release}");
    let release_id = release["id"].as_i64().unwrap();
    let target = release["target_commitish"].as_str().unwrap().to_string();
    let asset = upload_asset(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_name,
        release_id,
        "app.bin",
        b"release bytes",
    )
    .await;
    let instance = "https://forge.example";
    let manifest = build_manifest(
        repo_id,
        release_id,
        instance,
        "v1.0.0",
        &target,
        vec![asset_manifest_row(&asset)],
    );
    let (public_key, signature) = sign_manifest(SIGNING_SEED, &manifest);
    let body = json!({
        "manifest": manifest,
        "algorithm": "ed25519",
        "public_key": public_key,
        "signature": signature,
    });
    let url =
        format!("{base}/api/v1/repos/{owner_name}/{repo_name}/releases/{release_id}/attestations");
    // Authentication and repository write authorization.
    assert_eq!(
        client.post(&url).json(&body).send().await.unwrap().status(),
        401
    );
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&outsider)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let first = client
        .post(&url)
        .bearer_auth(&owner)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 201);
    let first: Value = first.json().await.unwrap();
    assert_eq!(first["current"], true);
    assert_eq!(first["trust"], "not_evaluated");
    let replay = client
        .post(&url)
        .bearer_auth(&owner)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 200);
    let replay: Value = replay.json().await.unwrap();
    assert_eq!(replay["id"], first["id"]);

    // A different valid key adds a second attestation for the same manifest.
    let (_, other_sig) = sign_manifest([9u8; 32], &manifest);
    let other_key = {
        let key = SigningKey::from_bytes(&[9u8; 32]);
        STANDARD.encode(key.verifying_key().as_bytes())
    };
    let second = client
        .post(&url)
        .bearer_auth(&owner)
        .json(&json!({
            "manifest": manifest,
            "algorithm": "ed25519",
            "public_key": other_key,
            "signature": other_sig,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 201);

    // Invalid signature / unsupported algorithm / stale manifest.
    let mut bad = body.clone();
    bad["signature"] = json!(STANDARD.encode([0u8; 64]));
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&owner)
            .json(&bad)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let mut bad_algo = body.clone();
    bad_algo["algorithm"] = json!("rsa-sha256");
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&owner)
            .json(&bad_algo)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let mut stale = manifest.clone();
    stale["assets"][0]["sha256"] = json!("0".repeat(64));
    let (_, stale_sig) = sign_manifest(SIGNING_SEED, &stale);
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&owner)
            .json(&json!({
                "manifest": stale,
                "algorithm": "ed25519",
                "public_key": public_key,
                "signature": stale_sig,
            }))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let mut wrong_repo = manifest.clone();
    wrong_repo["repository_id"] = json!(repo_id + 999);
    let (_, wrong_sig) = sign_manifest(SIGNING_SEED, &wrong_repo);
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&owner)
            .json(&json!({
                "manifest": wrong_repo,
                "algorithm": "ed25519",
                "public_key": public_key,
                "signature": wrong_sig,
            }))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );

    // Read authorization: public readable; private needs read access.
    let list: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["attestations"].as_array().unwrap().len(), 2);
    assert!(list["attestations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["current"] == true));

    // Renaming the repository keeps repository id and makes the proof continue.
    let repo_state: Value = client
        .get(format!("{base}/api/v1/repos/{owner_name}/{repo_name}"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let version = repo_state["settings_version"].as_str().unwrap();
    let renamed = unique("an");
    let resp = client
        .post(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_name}/rename"
        ))
        .bearer_auth(&owner)
        .json(&json!({"new_name": renamed, "expected_version": version}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let after_rename: Value = client
        .get(format!(
            "{base}/api/v1/repos/{owner_name}/{renamed}/releases/{release_id}/attestations"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_rename["attestations"][0]["current"], true);
    assert_eq!(
        after_rename["attestations"][0]["manifest"]["repository_id"],
        repo_id
    );

    // Overwriting an asset changes the manifest; old proofs stop being current.
    let replaced = client
        .put(format!(
            "{base}/api/v1/repos/{owner_name}/{renamed}/releases/{release_id}/assets"
        ))
        .bearer_auth(&owner)
        .header("x-asset-filename", "app.bin")
        .header(
            "x-expected-asset-id",
            asset["id"].as_i64().unwrap().to_string(),
        )
        .header("content-type", "application/octet-stream")
        .body(b"new release bytes".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(replaced.status(), 201);
    let replaced: Value = replaced.json().await.unwrap();
    assert_ne!(replaced["id"], asset["id"]);
    let stale_list: Value = client
        .get(format!(
            "{base}/api/v1/repos/{owner_name}/{renamed}/releases/{release_id}/attestations"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(stale_list["attestations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["current"] == false));

    // The new manifest accepts a new signature; the old one stays stale.
    let new_manifest = build_manifest(
        repo_id,
        release_id,
        instance,
        "v1.0.0",
        &target,
        vec![asset_manifest_row(&replaced)],
    );
    let (_, new_sig) = sign_manifest(SIGNING_SEED, &new_manifest);
    let new_url =
        format!("{base}/api/v1/repos/{owner_name}/{renamed}/releases/{release_id}/attestations");
    let posted = client
        .post(&new_url)
        .bearer_auth(&owner)
        .json(&json!({
            "manifest": new_manifest,
            "algorithm": "ed25519",
            "public_key": public_key,
            "signature": new_sig,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 201);
    let mixed: Value = client
        .get(&new_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = mixed["attestations"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|row| row["current"] == true).count(), 1);
    assert_eq!(rows.iter().filter(|row| row["current"] == false).count(), 2);

    // Changing the stored target or tag also invalidates (no tag-edit route
    // exists yet; mutate the release row directly to prove the manifest binding).
    use sea_orm::ConnectionTrait;
    db.execute_unprepared(&format!(
        "UPDATE releases SET target_commitish = '{}' WHERE id = {release_id}",
        "f".repeat(40)
    ))
    .await
    .unwrap();
    let moved: Value = client
        .get(&new_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(moved["attestations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["current"] == false));

    // Private repository attestation list requires read access.
    let private_name = unique("ap");
    let private_id = create_repo_init(&base, &owner, &private_name, true).await;
    let (status, private_release) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &private_name,
        json!({"tag_name": "v1", "title": "v1"}),
    )
    .await;
    assert_eq!(status, 201);
    let private_url = format!(
        "{base}/api/v1/repos/{owner_name}/{private_name}/releases/{}/attestations",
        private_release["id"]
    );
    assert_eq!(client.get(&private_url).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .get(&private_url)
            .bearer_auth(&outsider)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .get(&private_url)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let _ = private_id;
}

#[tokio::test]
async fn cross_repo_manifest_is_rejected_and_deleted_release_cleans_attestations() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let owner_name = unique("xo");
    let (owner, _) = register_full(&base, &owner_name, &format!("{owner_name}@example.com")).await;
    let repo_a = unique("xa");
    let repo_b = unique("xb");
    let repo_a_id = create_repo_init(&base, &owner, &repo_a, false).await;
    let repo_b_id = create_repo_init(&base, &owner, &repo_b, false).await;
    let client = Client::new();
    let (_, ra) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_a,
        json!({"tag_name": "v1", "title": "v1"}),
    )
    .await;
    let (_, rb) = create_release(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_b,
        json!({"tag_name": "v1", "title": "v1"}),
    )
    .await;
    let asset = upload_asset(
        &client,
        &base,
        &owner,
        &owner_name,
        &repo_a,
        ra["id"].as_i64().unwrap(),
        "a.bin",
        b"a",
    )
    .await;
    let m = build_manifest(
        repo_a_id,
        ra["id"].as_i64().unwrap(),
        "https://a.example",
        "v1",
        ra["target_commitish"].as_str().unwrap(),
        vec![asset_manifest_row(&asset)],
    );
    let (public_key, signature) = sign_manifest(SIGNING_SEED, &m);
    let posted = client
        .post(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_a}/releases/{}/attestations",
            ra["id"]
        ))
        .bearer_auth(&owner)
        .json(&json!({
            "manifest": m,
            "algorithm": "ed25519",
            "public_key": public_key,
            "signature": signature,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 201);

    // Same signed manifest cannot be replayed onto another repository/release.
    let cross = client
        .post(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_b}/releases/{}/attestations",
            rb["id"]
        ))
        .bearer_auth(&owner)
        .json(&json!({
            "manifest": m,
            "algorithm": "ed25519",
            "public_key": public_key,
            "signature": signature,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 409);
    let _ = repo_b_id;

    // Deleting the release removes its attestation rows (no orphans).
    let deleted = client
        .delete(format!(
            "{base}/api/v1/repos/{owner_name}/{repo_a}/releases/{}",
            ra["id"]
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
    use sea_orm::ConnectionTrait;
    let row = db
        .query_one_raw(sea_orm::Statement::from_string(
            db.get_database_backend(),
            format!(
                "SELECT id FROM release_attestations WHERE release_id = {}",
                ra["id"]
            ),
        ))
        .await
        .unwrap();
    assert!(
        row.is_none(),
        "attestation rows must be deleted with release"
    );
}
