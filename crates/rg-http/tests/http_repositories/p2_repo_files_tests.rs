//! P2 A: repo content refs/paths/encoding, template content, and repo list
//! filters applied before pagination with server confirmation markers.

use base64::Engine as _;
use serde_json::{json, Value};
use std::path::Path;

use crate::common;

fn gateway(cwd: &Path, args: &[&str]) -> rg_git::cli_gateway::GitOutput {
    rg_git::cli_gateway::global_gateway()
        .as_ref()
        .expect("git gateway")
        .run(args, Some(cwd))
        .unwrap_or_else(|error| panic!("git {:?} could not run: {error}", args))
}

fn git(cwd: &Path, args: &[&str]) {
    let output = gateway(cwd, args);
    assert!(
        output.success(),
        "git {:?} failed: {}",
        args,
        output.stderr_str()
    );
}

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let output = gateway(cwd, args);
    assert!(
        output.success(),
        "git {:?} failed: {}",
        args,
        output.stderr_str()
    );
    output.stdout_str().trim().to_string()
}

fn hash_blob(cwd: &Path, bytes: &[u8]) -> String {
    let temp = tempfile::NamedTempFile::new_in(cwd).unwrap();
    std::fs::write(temp.path(), bytes).unwrap();
    let path = temp.path().to_string_lossy().into_owned();
    let output = gateway(cwd, &["hash-object", "-w", &path]);
    assert!(output.success(), "{}", output.stderr_str());
    let sha = output.stdout_str().trim().to_string();
    drop(temp);
    sha
}

fn add_blob(cwd: &Path, path: &str, bytes: &[u8]) {
    let sha = hash_blob(cwd, bytes);
    git(
        cwd,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{sha},{path}"),
        ],
    );
}

fn write_commit(cwd: &Path, message: &str, parent: Option<&str>) -> String {
    let tree = git_stdout(cwd, &["write-tree"]);
    let mut args = vec!["commit-tree", &tree];
    if let Some(parent) = parent {
        args.push("-p");
        args.push(parent);
    }
    args.extend(["-m", message]);
    git_stdout(cwd, &args)
}

fn push_ref(cwd: &Path, bare: &Path, sha: &str, target: &str) {
    git(
        cwd,
        &[
            "push",
            "-q",
            bare.to_str().unwrap(),
            &format!("{sha}:{target}"),
        ],
    );
}

fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || "-_.~".contains(ch) {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

async fn get_json(
    client: &reqwest::Client,
    url: String,
    token: Option<&str>,
    query: &[(&str, &str)],
) -> (reqwest::StatusCode, Value) {
    let mut req = client.get(&url).query(query);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let response = req.send().await.expect("request");
    let status = response.status();
    let bytes = response.bytes().await.expect("body");
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, value)
}

#[tokio::test]
async fn tree_and_blob_support_refs_paths_binary_encoding_and_exact_sha() {
    let (base, _db, root) = common::spawn_test_app_with_root().await;
    let (token, _) = common::register_full(&base, "p2_content", "p2_content@example.com").await;
    let repo_id = common::create_repo(&base, &token, "files").await;
    assert!(repo_id > 0);
    let bare = root.join("p2_content/files.git");

    let work = tempfile::tempdir().unwrap();
    git(work.path(), &["init", "-q"]);
    git(work.path(), &["config", "user.name", "P2 Test"]);
    git(work.path(), &["config", "user.email", "p2@example.invalid"]);

    let unicode_path = "中文 目录/文件 名#1?.txt";
    let weird_path = "weird:a^b~c{d}.txt";
    let binary = [0u8, 1, 2, 255, 0xFE, 0x10, b'A'];
    let invalid_utf8 = [0xFFu8, 0xFE, b'A', b'B'];
    add_blob(work.path(), unicode_path, "第一行\n第二行\n".as_bytes());
    add_blob(work.path(), weird_path, b"weird path\n");
    add_blob(work.path(), "bin/data.bin", &binary);
    add_blob(work.path(), "invalid-utf8.txt", &invalid_utf8);
    add_blob(work.path(), "empty.txt", b"");
    let sha_a = write_commit(work.path(), "first", None);
    git(work.path(), &["update-ref", "refs/heads/main", &sha_a]);

    // Second commit changes the unicode file only.
    add_blob(work.path(), unicode_path, "第三行\n".as_bytes());
    let sha_b = write_commit(work.path(), "second", Some(&sha_a));

    push_ref(work.path(), &bare, &sha_a, "refs/heads/main");
    push_ref(work.path(), &bare, &sha_b, "refs/heads/feature/中文");
    push_ref(work.path(), &bare, &sha_a, "refs/heads/same");
    push_ref(work.path(), &bare, &sha_a, "refs/heads/ambig");
    push_ref(work.path(), &bare, &sha_b, "refs/tags/ambig");
    push_ref(work.path(), &bare, &sha_a, "refs/tags/v1.0");
    // Annotated tag must peel to its commit.
    git(
        work.path(),
        &["tag", "-a", "v1.0-ann", "-m", "release", &sha_a],
    );
    git(
        work.path(),
        &[
            "push",
            "-q",
            bare.to_str().unwrap(),
            "refs/tags/v1.0-ann:refs/tags/v1.0-ann",
        ],
    );
    // The `same` branch moves to the second commit; the old exact SHA stays.
    rg_git::cli_gateway::global_gateway()
        .as_ref()
        .unwrap()
        .run(
            &[
                "--git-dir",
                bare.to_str().unwrap(),
                "update-ref",
                "refs/heads/same",
                &sha_b,
            ],
            None,
        )
        .unwrap()
        .ensure_success()
        .unwrap();

    let client = reqwest::Client::new();
    let base_url = format!("{base}/api/v1/repos/p2_content/files");

    // Default branch listing exposes path, kind, size and object sha.
    let (status, tree) = get_json(&client, format!("{base_url}/tree"), Some(&token), &[]).await;
    assert_eq!(status, 200, "{tree}");
    let entries = tree["entries"].as_array().expect("entries");
    let dir_entry = entries
        .iter()
        .find(|entry| entry["name"] == "中文 目录")
        .expect("unicode dir entry");
    assert_eq!(dir_entry["kind"], "tree");
    assert_eq!(dir_entry["path"], "中文 目录");
    let bin_entry = entries
        .iter()
        .find(|entry| entry["path"] == "bin")
        .expect("bin dir");
    assert_eq!(bin_entry["kind"], "tree");

    let (status, sub) = get_json(
        &client,
        format!("{base_url}/tree"),
        Some(&token),
        &[("ref", "feature/中文"), ("path", "中文 目录")],
    )
    .await;
    assert_eq!(status, 200, "{sub}");
    let file_entry = sub["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "文件 名#1?.txt")
        .expect("unicode file entry");
    assert_eq!(file_entry["kind"], "blob");
    assert_eq!(file_entry["path"], unicode_path);
    assert_eq!(file_entry["size"], "第三行\n".len() as i64);
    assert!(file_entry["sha"]
        .as_str()
        .is_some_and(|sha| sha.len() == 40));

    // Branch with slash, tag, annotated tag and each commit SHA resolve.
    for (git_ref, expected) in [
        ("main", "第一行\n第二行\n"),
        ("feature/中文", "第三行\n"),
        ("refs/heads/feature/中文", "第三行\n"),
        ("v1.0", "第一行\n第二行\n"),
        ("refs/tags/v1.0-ann", "第一行\n第二行\n"),
        (sha_a.as_str(), "第一行\n第二行\n"),
        (sha_b.as_str(), "第三行\n"),
        // `same` moved to sha_b, but the explicit sha_a did not change.
        ("same", "第三行\n"),
        ("refs/heads/same", "第三行\n"),
    ] {
        let url = format!("{base_url}/blob/{}", encode_path(unicode_path));
        let (status, blob) = get_json(&client, url, Some(&token), &[("ref", git_ref)]).await;
        assert_eq!(status, 200, "ref {git_ref}: {blob}");
        assert_eq!(blob["encoding"], "utf-8", "ref {git_ref}");
        assert_eq!(blob["is_binary"], false, "ref {git_ref}");
        assert_eq!(blob["truncated"], false, "ref {git_ref}");
        assert_eq!(blob["content"], expected, "ref {git_ref}");
        assert_eq!(blob["path"], unicode_path);
    }

    // Same-named branch and tag are refused unless qualified.
    let (status, ambiguous) = get_json(
        &client,
        format!("{base_url}/blob/{}", encode_path(unicode_path)),
        Some(&token),
        &[("ref", "ambig")],
    )
    .await;
    assert_eq!(status, 400, "{ambiguous}");
    assert_eq!(ambiguous["error"]["code"], "BAD_REQUEST");
    let (_, from_branch) = get_json(
        &client,
        format!("{base_url}/blob/{}", encode_path(unicode_path)),
        Some(&token),
        &[("ref", "refs/heads/ambig")],
    )
    .await;
    assert_eq!(from_branch["content"], "第一行\n第二行\n");
    let (_, from_tag) = get_json(
        &client,
        format!("{base_url}/blob/{}", encode_path(unicode_path)),
        Some(&token),
        &[("ref", "refs/tags/ambig")],
    )
    .await;
    assert_eq!(from_tag["content"], "第三行\n");

    // Special characters in paths are literal tree entries, not rev syntax.
    let (status, weird) = get_json(
        &client,
        format!("{base_url}/blob/{}", encode_path(weird_path)),
        Some(&token),
        &[("ref", "main")],
    )
    .await;
    assert_eq!(status, 200, "{weird}");
    assert_eq!(weird["content"], "weird path\n");

    // Binary and invalid-UTF-8 files round-trip as base64 without lossy text.
    for (path, bytes) in [
        ("bin/data.bin", binary.as_slice()),
        ("invalid-utf8.txt", invalid_utf8.as_slice()),
    ] {
        let (status, blob) = get_json(
            &client,
            format!("{base_url}/blob/{}", encode_path(path)),
            Some(&token),
            &[("ref", "main")],
        )
        .await;
        assert_eq!(status, 200, "{blob}");
        assert_eq!(blob["encoding"], "base64");
        assert_eq!(blob["is_binary"], true);
        assert_eq!(blob["truncated"], false);
        assert_eq!(blob["size"], bytes.len() as i64);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(blob["content"].as_str().unwrap())
            .expect("valid base64");
        assert_eq!(decoded, bytes, "path {path}");
    }

    // Empty file is text with size 0, not missing and not binary.
    let (status, empty) = get_json(
        &client,
        format!("{base_url}/blob/empty.txt"),
        Some(&token),
        &[("ref", "main")],
    )
    .await;
    assert_eq!(status, 200, "{empty}");
    assert_eq!(empty["size"], 0);
    assert_eq!(empty["content"], "");
    assert_eq!(empty["encoding"], "utf-8");
    assert_eq!(empty["is_binary"], false);

    // Directory path is not a file; missing path/ref stay 404 JSON.
    let (status, _) = get_json(
        &client,
        format!("{base_url}/blob/{}", encode_path("中文 目录")),
        Some(&token),
        &[("ref", "main")],
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = get_json(
        &client,
        format!("{base_url}/blob/missing.txt"),
        Some(&token),
        &[("ref", "main")],
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = get_json(
        &client,
        format!("{base_url}/tree"),
        Some(&token),
        &[("ref", "no-such-ref")],
    )
    .await;
    assert_eq!(status, 404);

    // An archived repository stays readable.
    let archive = client
        .post(format!("{base_url}/archive"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(archive.status().is_success(), "archive failed");
    let (status, blob) = get_json(
        &client,
        format!("{base_url}/blob/{}", encode_path(unicode_path)),
        Some(&token),
        &[("ref", sha_a.as_str())],
    )
    .await;
    assert_eq!(status, 200, "{blob}");
    assert_eq!(blob["content"], "第一行\n第二行\n");
}

#[tokio::test]
async fn template_content_routes_return_metadata_and_content() {
    let base_url = {
        let (base, _db, _root) = common::spawn_test_app_with_root().await;
        base
    };
    let client = reqwest::Client::new();

    let (status, list) = get_json(
        &client,
        format!("{base_url}/api/v1/repos/templates/gitignores"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{list}");
    assert!(list["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["key"] == "rust"));

    let (status, content) = get_json(
        &client,
        format!("{base_url}/api/v1/repos/templates/gitignores/rust"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{content}");
    assert_eq!(content["key"], "rust");
    assert_eq!(content["name"], "Rust");
    assert!(!content["description"].as_str().unwrap().is_empty());
    assert!(content["content"].as_str().unwrap().contains("target"));

    let (status, license) = get_json(
        &client,
        format!("{base_url}/api/v1/repos/templates/licenses/mit"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 200, "{license}");
    assert_eq!(license["key"], "mit");
    assert!(license["content"].as_str().unwrap().contains("MIT License"));

    let (status, missing) = get_json(
        &client,
        format!("{base_url}/api/v1/repos/templates/gitignores/not-a-template"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, 404, "{missing}");
    assert_eq!(missing["error"]["code"], "NOT_FOUND");
}

async fn create_repo_json(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    body: Value,
) -> (reqwest::StatusCode, Value) {
    let response = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or_else(|_| json!({}));
    (status, value)
}

#[tokio::test]
async fn repo_list_filters_apply_before_pagination_and_respect_visibility() {
    let (base, _db, _root) = common::spawn_test_app_with_root().await;
    let (owner, _) = common::register_full(&base, "p2_filter", "p2_filter@example.com").await;
    let (stranger, _) =
        common::register_full(&base, "p2_stranger", "p2_stranger@example.com").await;
    let client = reqwest::Client::new();

    for (name, private, archived) in [
        ("alpha", false, false),
        ("beta", true, false),
        ("gamma", true, true),
    ] {
        let (status, repo) = create_repo_json(
            &client,
            &base,
            &owner,
            json!({"name": name, "is_private": private}),
        )
        .await;
        assert_eq!(status, 201, "{repo}");
        if archived {
            let resp = client
                .post(format!("{base}/api/v1/repos/p2_filter/{name}/archive"))
                .bearer_auth(&owner)
                .send()
                .await
                .unwrap();
            assert!(resp.status().is_success());
        }
    }
    // A public fork owned by the same owner.
    let (status, _) = create_repo_json(
        &client,
        &base,
        &owner,
        json!({"name": "upstream", "is_private": false}),
    )
    .await;
    assert_eq!(status, 201);
    let fork = client
        .post(format!("{base}/api/v1/repos/p2_filter/upstream/fork"))
        .bearer_auth(&stranger)
        .send()
        .await
        .unwrap();
    assert_eq!(fork.status(), 202, "fork failed");
    // Fork lives under p2_stranger; list owner p2_filter for non-fork checks
    // and list p2_stranger for the fork filter.
    let (status, all) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2_filter"),
        Some(&owner),
        &[],
    )
    .await;
    assert_eq!(status, 200, "{all}");
    assert_eq!(all["data"].as_array().unwrap().len(), 4);
    assert!(all.get("applied_filters").is_none());

    let (status, public) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2_filter"),
        Some(&owner),
        &[("visibility", "public")],
    )
    .await;
    assert_eq!(status, 200, "{public}");
    assert_eq!(public["data"].as_array().unwrap().len(), 2);
    assert_eq!(public["pagination"]["total"], 2);
    assert!(public["applied_filters"]
        .as_array()
        .unwrap()
        .contains(&json!("visibility")));

    // One page of size 1 must contain the only matching row: filters and
    // total run before pagination, not after taking a limited first page.
    let (status, one) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2_filter"),
        Some(&owner),
        &[
            ("visibility", "private"),
            ("archived", "true"),
            ("per_page", "1"),
        ],
    )
    .await;
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["data"].as_array().unwrap().len(), 1);
    assert_eq!(one["data"][0]["name"], "gamma");
    assert_eq!(one["pagination"]["total"], 1);
    let applied: Vec<&str> = one["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(applied, vec!["visibility", "archived"]);

    // Stranger requesting private sees an empty page, not the owner's rows.
    let (status, hidden) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2_filter"),
        Some(&stranger),
        &[("visibility", "private")],
    )
    .await;
    assert_eq!(status, 200, "{hidden}");
    assert_eq!(hidden["data"].as_array().unwrap().len(), 0);
    assert_eq!(hidden["pagination"]["total"], 0);

    // Fork filter: p2_stranger owns one fork; p2_filter has none.
    let (status, forks) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2_stranger"),
        Some(&stranger),
        &[("fork", "true")],
    )
    .await;
    assert_eq!(status, 200, "{forks}");
    assert_eq!(forks["data"].as_array().unwrap().len(), 1);
    assert_eq!(forks["data"][0]["name"], "upstream");
    let (status, non_forks) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2_stranger"),
        Some(&stranger),
        &[("fork", "false")],
    )
    .await;
    assert_eq!(status, 200, "{non_forks}");
    assert_eq!(non_forks["data"].as_array().unwrap().len(), 0);

    // Invalid values are explicit 400 errors, not silently ignored.
    for query in [
        vec![("visibility", "secret")],
        vec![("archived", "maybe")],
        vec![("fork", "2")],
    ] {
        let (status, body) = get_json(
            &client,
            format!("{base}/api/v1/repos/p2_filter"),
            Some(&owner),
            &query,
        )
        .await;
        assert_eq!(status, 400, "{query:?}: {body}");
        assert_eq!(body["error"]["code"], "BAD_REQUEST");
    }

    // Organization listing applies the same filters before pagination.
    let org = client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner)
        .json(&json!({"name": "p2org", "display_name": "P2 Org"}))
        .send()
        .await
        .unwrap();
    assert_eq!(org.status(), 201, "create org failed");
    for (name, private) in [("org-public", false), ("org-private", true)] {
        let (status, body) = create_repo_json(
            &client,
            &base,
            &owner,
            json!({"name": name, "is_private": private, "org": "p2org"}),
        )
        .await;
        assert_eq!(status, 201, "{body}");
    }
    let (status, org_private) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2org"),
        Some(&owner),
        &[("visibility", "private"), ("per_page", "1")],
    )
    .await;
    assert_eq!(status, 200, "{org_private}");
    assert_eq!(org_private["data"].as_array().unwrap().len(), 1);
    assert_eq!(org_private["data"][0]["name"], "org-private");
    let (status, org_hidden) = get_json(
        &client,
        format!("{base}/api/v1/repos/p2org"),
        Some(&stranger),
        &[("visibility", "private")],
    )
    .await;
    assert_eq!(status, 200, "{org_hidden}");
    assert_eq!(org_hidden["data"].as_array().unwrap().len(), 0);
}
