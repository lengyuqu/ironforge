//! Honest error semantics for the repo-content, release and wiki endpoints.
//!
//! Before this work those handlers collapsed every service failure into
//! `400 Bad Request` (or an accidental 404/500) and echoed the underlying
//! cause (SQL text, filesystem paths, gix errors) to the client. These tests
//! pin the contract: caller mistakes keep their specific 4xx status, and an
//! unexpected failure is a sanitised 500 that never contains the cause.

use crate::common;

use std::path::PathBuf;

use reqwest::StatusCode;
use sea_orm::ConnectionTrait;
use serde_json::{json, Value};

const PW: &str = "Qz7$wRtm";

struct App {
    base: String,
    repo_root: PathBuf,
    db: rg_db::DatabaseConnection,
    client: reqwest::Client,
    _dir: tempfile::TempDir,
}

#[tokio::test]
async fn commit_diff_respects_parent_number_repository_access_and_display_limits() {
    let app = spawn().await;
    let owner = app.user("changeowner").await;
    let reader = app.user("changereader").await;
    let repo_url = "/repos/changeowner/changes";
    let (status, _) = app
        .post(
            "/repos",
            &owner,
            json!({"name":"changes", "is_private":true, "auto_init":true}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let repo_dir = app.repo_root.join("changeowner/changes.git");
    let git = |args: &[&str]| {
        let output = rg_git::cli_gateway::global_gateway()
            .as_ref()
            .unwrap()
            .run(args, Some(&repo_dir))
            .unwrap();
        output.ensure_success().unwrap();
        output.stdout_str().trim().to_owned()
    };
    let root = git(&["rev-parse", "refs/heads/main"]);
    git(&["branch", "side", &root]);
    let get_diff = |sha: &str, query: &str| format!("{repo_url}/commits/{sha}/diff{query}");
    let root_diff_url = get_diff(&root[..8], "");
    assert_eq!(
        app.get(&root_diff_url, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.get(&root_diff_url, Some(&reader)).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = app.get(&root_diff_url, Some(&owner)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let initial: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(initial["commit_sha"], root);
    assert!(initial["parent_sha"].is_null());
    assert_eq!(initial["files_changed"][0]["status"], "added");

    let (status, body) = app.post(&format!("{repo_url}/commits"), &owner, json!({
        "branch":"main", "expected_sha":root, "message":"Change the main branch",
        "files":[
            {"operation":"create", "path":"with space.txt", "content":"++ a line beginning with plus signs\n"},
            {"operation":"create", "path":"oversized.txt", "content":"x".repeat(256 * 1024 + 1)}
        ]
    })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .post(
            &format!("{repo_url}/contents/side.txt"),
            &owner,
            json!({
                "branch":"side", "message":"Change the side branch", "content":"Side-only line\n"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let main = git(&["rev-parse", "refs/heads/main"]);
    let side = git(&["rev-parse", "refs/heads/side"]);
    let tree = git(&["merge-tree", "--write-tree", &main, &side]);
    let merge = git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit-tree",
        &tree,
        "-p",
        &main,
        "-p",
        &side,
        "-m",
        "Merge branch side",
    ]);

    let (status, body) = app.get(&get_diff(&merge, ""), Some(&owner)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(first["parent_sha"], main);
    assert_eq!(first["files_changed"][0]["path"], "side.txt");
    assert_eq!(first["stats"]["total_additions"], 1);

    let (status, body) = app.get(&get_diff(&merge, "?parent=2"), Some(&owner)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(second["parent_sha"], side);
    let files = second["files_changed"].as_array().unwrap();
    assert_eq!(files[0]["path"], "oversized.txt");
    assert_eq!(files[0]["patch_omitted"], true);
    assert_eq!(files[0]["lines"], json!([]));
    assert_eq!(files[1]["path"], "with space.txt");
    assert!(files[1]["lines"].as_array().unwrap().contains(&json!({
        "kind":"addition", "content":"++ a line beginning with plus signs", "old_line":null, "new_line":1,
    })));
    assert_eq!(
        app.get(&get_diff(&merge, "?parent=3"), Some(&owner))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.get(&get_diff(&"f".repeat(40), ""), Some(&owner))
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    git(&["branch", "bulk", &main]);
    let files: Vec<_> = (0..101)
        .map(|index| json!({"operation":"create", "path":format!("bulk/{index:03}.txt"), "content":"line\n"}))
        .collect();
    let (status, body) = app
        .post(
            &format!("{repo_url}/commits"),
            &owner,
            json!({
                "branch":"bulk", "expected_sha":main, "message":"Add many files", "files":files
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bulk = git(&["rev-parse", "refs/heads/bulk"]);
    let (status, body) = app.get(&get_diff(&bulk, ""), Some(&owner)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let limited: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(limited["files_truncated"], true);
    assert_eq!(limited["files_changed"].as_array().unwrap().len(), 100);
}

#[tokio::test]
async fn configured_default_branch_is_browsable_with_an_unborn_legacy_head() {
    let app = spawn().await;
    let owner = app.user("branchowner").await;
    let (status, _) = app
        .post(
            "/repos",
            &owner,
            json!({"name":"branchrepo", "default_branch":"trunk"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let head = app.repo_root.join("branchowner/branchrepo.git/HEAD");
    assert_eq!(
        std::fs::read_to_string(&head).unwrap().trim(),
        "ref: refs/heads/trunk"
    );
    let path = "/repos/branchowner/branchrepo";
    let (status, initialized) = app
        .post(&format!("{path}/contents/README.md"), &owner,
            json!({"branch":"trunk", "message":"Initialize trunk", "content":"Repository workflow"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    let initialized: Value = serde_json::from_str(&initialized).unwrap();
    std::fs::write(&head, "ref: refs/heads/legacy-unborn\n").unwrap();
    rg_git::cli_gateway::global_gateway()
        .as_ref()
        .unwrap()
        .run_or_bail(
            &[
                "--git-dir",
                head.parent().unwrap().to_str().unwrap(),
                "-c",
                "user.name=Repository Fixture",
                "-c",
                "user.email=fixture@example.test",
                "tag",
                "-a",
                "workflow-tag",
                "-m",
                "Workflow fixture",
                "refs/heads/trunk",
            ],
            None,
        )
        .unwrap();

    for (endpoint, expected) in [
        ("tree", "README.md"),
        ("blob/README.md", "Repository workflow"),
        ("log", "Initialize trunk"),
        ("blame/README.md", "Repository workflow"),
    ] {
        let (status, body) = app.get(&format!("{path}/{endpoint}"), None).await;
        assert_eq!(status, StatusCode::OK, "{endpoint}: {body}");
        assert!(body.contains(expected), "{endpoint}: {body}");
        let (status, body) = app
            .get(
                &format!("{path}/{endpoint}?ref=refs%2Ftags%2Fworkflow-tag"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "tag {endpoint}: {body}");
        assert!(body.contains(expected), "tag {endpoint}: {body}");
        if endpoint.starts_with("blob/") {
            let blob: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(blob["commit_sha"], initialized["commit_sha"]);
            assert_ne!(blob["sha"], blob["commit_sha"]);
        }
    }
    let archive = app
        .client
        .get(app.url(&format!("{path}/archive/refs%2Ftags%2Fworkflow-tag.zip")))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(archive.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .contains("branchrepo-workflow-tag.zip"));
    assert!(archive.bytes().await.unwrap().starts_with(b"PK"));
}

#[tokio::test]
async fn repository_history_pages_and_blob_links_keep_the_original_tip() {
    let app = spawn().await;
    let token = app.user("historyowner").await;
    let repo = "/repos/historyowner/history";
    let (status, _) = app.post("/repos", &token, json!({"name":"history"})).await;
    assert_eq!(status, StatusCode::CREATED);

    let file = format!("{repo}/blob/guide.md");
    let contents = format!("{repo}/contents/guide.md");
    let (status, first) = app
        .post(
            &contents,
            &token,
            json!({"content":"first", "message":"Add guide"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first: Value = serde_json::from_str(&first).unwrap();
    // Writes to main must resolve the branch even when a same-name tag points to an older tree.
    rg_git::ops::update_ref(
        &app.repo_root.join("historyowner/history.git"),
        "refs/tags/main",
        first["commit_sha"].as_str().unwrap(),
        "create history fixture tag",
    )
    .unwrap();
    let (_, blob) = app.get(&file, None).await;
    let blob: Value = serde_json::from_str(&blob).unwrap();

    let (status, other) = app
        .post(
            &format!("{repo}/contents/other.md"),
            &token,
            json!({"content":"other", "message":"Add unrelated file"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{other}");
    let other: Value = serde_json::from_str(&other).unwrap();

    let (status, second) = app
        .post(
            &contents,
            &token,
            json!({"content":"second", "message":"Update guide", "sha":blob["sha"]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let second: Value = serde_json::from_str(&second).unwrap();
    let (_, current_blob) = app.get(&file, None).await;
    let current_blob: Value = serde_json::from_str(&current_blob).unwrap();

    let (status, page_one) = app
        .get(&format!("{repo}/log?path=guide.md&limit=1"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page_one}");
    let page_one: Value = serde_json::from_str(&page_one).unwrap();
    let tip = page_one["commit_sha"].as_str().unwrap();
    assert_eq!(page_one["commit_sha"], second["commit_sha"]);
    assert_eq!(current_blob["commit_sha"], second["commit_sha"]);
    assert_eq!(page_one["commits"][0]["sha"], second["commit_sha"]);
    assert_eq!(page_one["has_more"], true);

    let (status, pushed) = app
        .post(
            &contents,
            &token,
            json!({"content":"new tip", "message":"Advance branch", "sha":current_blob["sha"]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{pushed}");

    let (status, old_blob) = app.get(&format!("{file}?ref={tip}"), None).await;
    assert_eq!(status, StatusCode::OK, "{old_blob}");
    let old_blob: Value = serde_json::from_str(&old_blob).unwrap();
    assert_eq!(old_blob["content"], "second");
    assert_eq!(old_blob["commit_sha"], tip);

    let (status, page_two) = app
        .get(
            &format!("{repo}/log?ref={tip}&path=guide.md&limit=1&offset=1"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page_two}");
    let page_two: Value = serde_json::from_str(&page_two).unwrap();
    assert_eq!(page_two["commits"].as_array().unwrap().len(), 1);
    assert_eq!(page_two["commits"][0]["sha"], first["commit_sha"]);
    assert_eq!(page_two["has_more"], false);

    let (status, unfiltered) = app
        .get(&format!("{repo}/log?ref={tip}&limit=1&offset=1"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{unfiltered}");
    let unfiltered: Value = serde_json::from_str(&unfiltered).unwrap();
    assert_eq!(unfiltered["commits"][0]["sha"], other["commit_sha"]);
    assert_eq!(unfiltered["has_more"], true);

    let (_, branch_blob) = app.get(&file, None).await;
    let branch_blob: Value = serde_json::from_str(&branch_blob).unwrap();
    let sha = branch_blob["sha"].as_str().unwrap();
    let (status, deleted) = app
        .delete(
            &format!("{contents}?message=Remove+guide&sha={sha}"),
            &token,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(app.get(&file, None).await.0, StatusCode::NOT_FOUND);
    let (status, tag_blob) = app
        .get(&format!("{file}?ref=refs%2Ftags%2Fmain"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{tag_blob}");
    let tag_blob: Value = serde_json::from_str(&tag_blob).unwrap();
    assert_eq!(tag_blob["commit_sha"], first["commit_sha"]);
}

async fn spawn() -> App {
    let (db, dir) = common::setup_test_db().await;
    let repo_root = dir.path().join("repos");
    std::fs::create_dir_all(&repo_root).unwrap();
    let state = common::build_test_app_state(db.clone(), repo_root.clone());
    let app = common::rg_http::create_router_for_test(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    App {
        base,
        repo_root,
        db,
        client: reqwest::Client::new(),
        _dir: dir,
    }
}

impl App {
    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{}", self.base, path)
    }

    async fn user(&self, name: &str) -> String {
        common::register_user(&self.base, name, &format!("{name}@example.com"), PW).await
    }

    /// Create an auto-initialised public repo (so `main` has a commit).
    async fn init_repo(&self, token: &str, name: &str) {
        let resp = self
            .client
            .post(self.url("/repos"))
            .bearer_auth(token)
            .json(&json!({"name": name, "auto_init": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 201);
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let mut req = self.client.request(method, self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status();
        (status, resp.text().await.unwrap())
    }

    async fn get(&self, path: &str, token: Option<&str>) -> (StatusCode, String) {
        self.send(reqwest::Method::GET, path, token, None).await
    }
    async fn post(&self, path: &str, token: &str, body: Value) -> (StatusCode, String) {
        self.send(reqwest::Method::POST, path, Some(token), Some(body))
            .await
    }
    async fn patch(&self, path: &str, token: &str, body: Value) -> (StatusCode, String) {
        self.send(reqwest::Method::PATCH, path, Some(token), Some(body))
            .await
    }
    async fn delete(&self, path: &str, token: &str) -> (StatusCode, String) {
        self.send(reqwest::Method::DELETE, path, Some(token), None)
            .await
    }
}

/// A 500 must carry only the generic message, never the cause.
fn assert_sanitised_500(app: &App, status: StatusCode, body: &str) {
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "body: {body}");
    let v: Value = serde_json::from_str(body).expect("error body is JSON");
    assert_eq!(v["error"]["code"], "INTERNAL_ERROR", "body: {body}");
    assert_eq!(
        v["error"]["message"], "Internal server error",
        "body: {body}"
    );
    assert_no_internals(app, body);
}

fn assert_no_internals(app: &App, body: &str) {
    let root = app.repo_root.to_string_lossy();
    for needle in [
        root.as_ref(),
        "no such table",
        "sqlite",
        "SQL",
        "gix",
        ".git",
        "/private/",
        "/tmp/",
    ] {
        assert!(
            !body.contains(needle),
            "response leaks internals ({needle:?}): {body}"
        );
    }
}

// ── Repository contents ──────────────────────────────────────────────────

#[tokio::test]
async fn contents_write_classifies_client_errors() {
    let app = spawn().await;
    let owner = app.user("cowner").await;
    let other = app.user("cother").await;
    app.init_repo(&owner, "proj").await;
    let p = "/repos/cowner/proj/contents";

    // Create a file.
    let (st, body) = app
        .post(
            &format!("{p}/docs/a.txt"),
            &owner,
            json!({"content": "hello", "message": "add"}),
        )
        .await;
    assert_eq!(st, 200, "{body}");
    let sha = {
        let (st, body) = app.get("/repos/cowner/proj/blob/docs/a.txt", None).await;
        assert_eq!(st, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["sha"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // Conflict: create over an existing file without sha.
    let (st, body) = app
        .post(
            &format!("{p}/docs/a.txt"),
            &owner,
            json!({"content": "again", "message": "dup"}),
        )
        .await;
    assert_eq!(st, 409, "{body}");

    // Conflict: update with a stale blob sha.
    let (st, body) = app
        .post(
            &format!("{p}/docs/a.txt"),
            &owner,
            json!({"content": "x", "message": "m", "sha": "0".repeat(40)}),
        )
        .await;
    assert_eq!(st, 409, "{body}");

    // Not found: update (sha given) / delete of a file that does not exist.
    let (st, body) = app
        .post(
            &format!("{p}/nope.txt"),
            &owner,
            json!({"content": "x", "message": "m", "sha": sha}),
        )
        .await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = app
        .send(
            reqwest::Method::DELETE,
            &format!("{p}/nope.txt?message=rm&sha={sha}"),
            Some(&owner),
            None,
        )
        .await;
    assert_eq!(st, 404, "{body}");

    // Not found: unknown repository.
    let (st, body) = app
        .post(
            "/repos/cowner/ghost/contents/a.txt",
            &owner,
            json!({"content": "x", "message": "m"}),
        )
        .await;
    assert_eq!(st, 404, "{body}");

    // Invalid input: malformed branch name and malformed file path.
    let (st, body) = app
        .post(
            &format!("{p}/b.txt"),
            &owner,
            json!({"content": "x", "message": "m", "branch": "bad..branch"}),
        )
        .await;
    assert_eq!(st, 400, "{body}");
    let (st, body) = app
        .post(
            &format!("{p}/a%2F%2Fb.txt"),
            &owner,
            json!({"content": "x", "message": "m"}),
        )
        .await;
    assert_eq!(st, 400, "{body}");

    // Forbidden / unauthenticated.
    let (st, _) = app
        .post(
            &format!("{p}/c.txt"),
            &other,
            json!({"content": "x", "message": "m"}),
        )
        .await;
    assert_eq!(st, 403);
    let (st, _) = app
        .send(
            reqwest::Method::POST,
            &format!("{p}/c.txt"),
            None,
            Some(json!({"content": "x", "message": "m"})),
        )
        .await;
    assert_eq!(st, 401);
}

#[tokio::test]
async fn contents_read_classifies_missing_ref_and_path() {
    let app = spawn().await;
    let owner = app.user("rowner").await;
    app.init_repo(&owner, "proj").await;
    let base = "/repos/rowner/proj";

    // Tree: unknown ref and unknown / non-directory sub-path are 404, not 500.
    let (st, body) = app.get(&format!("{base}/tree?ref=nope"), None).await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = app.get(&format!("{base}/tree?path=missing"), None).await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = app.get(&format!("{base}/tree?path=README.md"), None).await;
    assert_eq!(st, 404, "{body}");
    let (st, _) = app.get(&format!("{base}/tree"), None).await;
    assert_eq!(st, 200);

    // Blob: unknown path/ref are 404 without echoing the gix error.
    let (st, body) = app.get(&format!("{base}/blob/missing.txt"), None).await;
    assert_eq!(st, 404, "{body}");
    assert_no_internals(&app, &body);
    let (st, body) = app
        .get(&format!("{base}/blob/README.md?ref=nope"), None)
        .await;
    assert_eq!(st, 404, "{body}");
    assert_no_internals(&app, &body);

    // Signature: bad format 400, unknown commit 404 (short and full length).
    let (st, _) = app
        .get(&format!("{base}/commits/zzz/signature"), None)
        .await;
    assert_eq!(st, 400);
    let (st, body) = app
        .get(
            &format!("{base}/commits/{}/signature", "a".repeat(40)),
            None,
        )
        .await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = app
        .get(&format!("{base}/commits/abcdef1/signature"), None)
        .await;
    assert_eq!(st, 404, "{body}");

    // Unknown repository.
    let (st, _) = app.get("/repos/rowner/ghost/tree", None).await;
    assert_eq!(st, 404);
}

#[tokio::test]
async fn tree_of_repo_without_commits_is_empty_not_error() {
    let app = spawn().await;
    let owner = app.user("eowner").await;
    let (st, body) = app.post("/repos", &owner, json!({"name": "blank"})).await;
    assert_eq!(st, 201, "{body}");

    // An unborn HEAD cannot resolve to a tree; the UI expects an empty listing.
    let (st, body) = app.get("/repos/eowner/blank/tree", None).await;
    assert_eq!(st, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["entries"], json!([]));
}

#[tokio::test]
async fn contents_missing_storage_is_sanitised_500() {
    let app = spawn().await;
    let owner = app.user("sowner").await;
    app.init_repo(&owner, "proj").await;

    // The database still knows the repo but its bare repository vanished.
    let repo_dir = app.repo_root.join("sowner/proj.git");
    assert!(repo_dir.exists());
    std::fs::remove_dir_all(&repo_dir).unwrap();

    // Write path (service layer used to answer 404 and print the path).
    let (st, body) = app
        .post(
            "/repos/sowner/proj/contents/a.txt",
            &owner,
            json!({"content": "x", "message": "m"}),
        )
        .await;
    assert_sanitised_500(&app, st, &body);

    let (st, body) = app
        .send(
            reqwest::Method::DELETE,
            &format!(
                "/repos/sowner/proj/contents/a.txt?message=rm&sha={}",
                "a".repeat(40)
            ),
            Some(&owner),
            None,
        )
        .await;
    assert_sanitised_500(&app, st, &body);

    // Read paths.
    for path in [
        "/repos/sowner/proj/tree",
        "/repos/sowner/proj/blob/README.md",
        "/repos/sowner/proj/log",
        "/repos/sowner/proj/branches",
        "/repos/sowner/proj/tags",
    ] {
        let (st, body) = app.get(path, None).await;
        assert_sanitised_500(&app, st, &body);
    }
}

#[tokio::test]
async fn contents_corrupt_repository_is_sanitised_500() {
    let app = spawn().await;
    let owner = app.user("downer").await;
    app.init_repo(&owner, "proj").await;

    // Directory exists but is no longer a git repository.
    let repo_dir = app.repo_root.join("downer/proj.git");
    std::fs::remove_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();

    for path in [
        "/repos/downer/proj/tree",
        "/repos/downer/proj/blob/README.md",
        "/repos/downer/proj/branches",
        "/repos/downer/proj/commits/abcdef1/signature",
    ] {
        let (st, body) = app.get(path, None).await;
        assert_sanitised_500(&app, st, &body);
    }
    let (st, body) = app
        .post(
            "/repos/downer/proj/contents/a.txt",
            &owner,
            json!({"content": "x", "message": "m"}),
        )
        .await;
    assert_sanitised_500(&app, st, &body);
}

// ── Releases ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn releases_classify_errors() {
    let app = spawn().await;
    let owner = app.user("relowner").await;
    let other = app.user("relother").await;
    app.init_repo(&owner, "proj").await;
    let r = "/repos/relowner/proj/releases";

    let (st, body) = app
        .post(r, &owner, json!({"tag_name": "v1", "title": "One"}))
        .await;
    assert_eq!(st, 201, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();

    // Invalid input.
    let (st, _) = app
        .post(r, &owner, json!({"tag_name": "", "title": "Empty tag"}))
        .await;
    assert_eq!(st, 400);
    let (st, _) = app
        .post(r, &owner, json!({"tag_name": "v2", "title": ""}))
        .await;
    assert_eq!(st, 400);

    // Conflict: duplicate tag.
    let (st, body) = app
        .post(r, &owner, json!({"tag_name": "v1", "title": "Again"}))
        .await;
    assert_eq!(st, 409, "{body}");

    // Not found.
    let (st, _) = app.get(&format!("{r}/9999"), None).await;
    assert_eq!(st, 404);
    let (st, body) = app
        .patch(&format!("{r}/9999"), &owner, json!({"title": "x"}))
        .await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = app.delete(&format!("{r}/9999"), &owner).await;
    assert_eq!(st, 404, "{body}");
    let (st, _) = app.get(&format!("{r}/assets/9999"), None).await;
    assert_eq!(st, 404);
    let (st, _) = app.get(&format!("{r}/assets/9999/download"), None).await;
    assert_eq!(st, 404);
    let (st, body) = app.delete(&format!("{r}/assets/9999"), &owner).await;
    assert_eq!(st, 404, "{body}");
    // Unknown repository: a missing resource, not a server error.
    let (st, body) = app
        .patch(
            "/repos/relowner/ghost/releases/1",
            &owner,
            json!({"title": "x"}),
        )
        .await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = app
        .post(
            "/repos/relowner/ghost/releases",
            &owner,
            json!({"tag_name": "v1", "title": "x"}),
        )
        .await;
    assert_eq!(st, 404, "{body}");

    // Upload to a release that does not exist -> 404; no filename -> 400.
    let upload = |release: i64, name: Option<&str>, token: String| {
        let mut req = app
            .client
            .post(app.url(&format!("{r}/{release}/assets")))
            .bearer_auth(token)
            .body("data");
        if let Some(n) = name {
            req = req.header("content-disposition", format!("attachment; filename={n}"));
        }
        async move {
            let resp = req.send().await.unwrap();
            let st = resp.status();
            (st, resp.text().await.unwrap())
        }
    };
    let (st, body) = upload(9999, Some("a.txt"), owner.clone()).await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = upload(id, None, owner.clone()).await;
    assert_eq!(st, 400, "{body}");

    // Forbidden for a non-collaborator.
    let (st, _) = app
        .post(r, &other, json!({"tag_name": "v9", "title": "x"}))
        .await;
    assert_eq!(st, 403);
    let (st, _) = app
        .patch(&format!("{r}/{id}"), &other, json!({"title": "x"}))
        .await;
    assert_eq!(st, 403);
    let (st, _) = app.delete(&format!("{r}/{id}"), &other).await;
    assert_eq!(st, 403);
    let (st, _) = upload(id, Some("a.txt"), other.clone()).await;
    assert_eq!(st, 403);
}

#[tokio::test]
async fn release_asset_storage_failure_is_sanitised_500() {
    let app = spawn().await;
    let owner = app.user("relsowner").await;
    app.init_repo(&owner, "proj").await;
    let r = "/repos/relsowner/proj/releases";
    let (_, body) = app
        .post(r, &owner, json!({"tag_name": "v1", "title": "One"}))
        .await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();

    // Block the blob backend: `releases` is a file where a directory is needed.
    std::fs::write(app.repo_root.join("releases"), b"in the way").unwrap();

    let resp = app
        .client
        .post(app.url(&format!("{r}/{id}/assets")))
        .bearer_auth(&owner)
        .header("content-disposition", "attachment; filename=a.txt")
        .body("data")
        .send()
        .await
        .unwrap();
    let st = resp.status();
    let body = resp.text().await.unwrap();
    assert_sanitised_500(&app, st, &body);
}

#[tokio::test]
async fn release_asset_with_lost_content_is_not_found_without_path() {
    let app = spawn().await;
    let owner = app.user("rellost").await;
    app.init_repo(&owner, "proj").await;
    let r = "/repos/rellost/proj/releases";
    let (_, body) = app
        .post(r, &owner, json!({"tag_name": "v1", "title": "One"}))
        .await;
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();
    let resp = app
        .client
        .post(app.url(&format!("{r}/{id}/assets")))
        .bearer_auth(&owner)
        .header("content-disposition", "attachment; filename=a.txt")
        .body("data")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let asset_id = resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap();

    std::fs::remove_dir_all(app.repo_root.join("releases")).unwrap();

    let (st, body) = app
        .get(&format!("{r}/assets/{asset_id}/download"), Some(&owner))
        .await;
    assert_eq!(st, 404, "{body}");
    assert_no_internals(&app, &body);
}

// ── Wiki ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn wiki_classifies_errors() {
    let app = spawn().await;
    let owner = app.user("wowner").await;
    let other = app.user("wother").await;
    app.init_repo(&owner, "proj").await;
    let w = "/repos/wowner/proj/wiki";

    let (st, body) = app
        .post(w, &owner, json!({"title": "Home", "content": "hi"}))
        .await;
    assert_eq!(st, 201, "{body}");

    // Invalid input.
    let (st, _) = app
        .post(w, &owner, json!({"title": "", "content": "hi"}))
        .await;
    assert_eq!(st, 400);

    // Conflict.
    let (st, body) = app
        .post(w, &owner, json!({"title": "Home", "content": "dup"}))
        .await;
    assert_eq!(st, 409, "{body}");

    // Not found.
    let (st, body) = app
        .patch(
            &format!("{w}/Missing"),
            &owner,
            json!({"content": "x", "expected_version": "0:0"}),
        )
        .await;
    assert_eq!(st, 404, "{body}");
    let (st, body) = app.delete(&format!("{w}/Missing"), &owner).await;
    assert_eq!(st, 404, "{body}");
    let (st, _) = app.get(&format!("{w}/Missing"), None).await;
    assert_eq!(st, 404);
    let (st, _) = app.get(&format!("{w}/Missing/history"), None).await;
    assert_eq!(st, 404);
    let (st, _) = app.get(&format!("{w}/Home/revisions/9999"), None).await;
    assert_eq!(st, 404);

    // Forbidden / unauthenticated.
    let (st, _) = app
        .post(w, &other, json!({"title": "X", "content": "y"}))
        .await;
    assert_eq!(st, 403);
    let (st, _) = app
        .send(
            reqwest::Method::POST,
            w,
            None,
            Some(json!({"title": "X", "content": "y"})),
        )
        .await;
    assert_eq!(st, 401);
}

#[tokio::test]
async fn wiki_database_failure_is_sanitised_500() {
    let app = spawn().await;
    let owner = app.user("wdbowner").await;
    app.init_repo(&owner, "proj").await;
    let w = "/repos/wdbowner/proj/wiki";

    // Simulate a database fault in the wiki storage.
    app.db
        .execute_unprepared("DROP TABLE wiki_pages")
        .await
        .unwrap();

    // Writes used to come back as 400 carrying the raw SQL error text.
    let (st, body) = app
        .post(w, &owner, json!({"title": "Home", "content": "hi"}))
        .await;
    assert_sanitised_500(&app, st, &body);
    let (st, body) = app
        .patch(
            &format!("{w}/Home"),
            &owner,
            json!({"content": "x", "expected_version": "0:0"}),
        )
        .await;
    assert_sanitised_500(&app, st, &body);
    let (st, body) = app.delete(&format!("{w}/Home"), &owner).await;
    assert_sanitised_500(&app, st, &body);

    // Reads.
    let (st, body) = app.get(w, None).await;
    assert_sanitised_500(&app, st, &body);
    let (st, body) = app.get(&format!("{w}/Home"), None).await;
    assert_sanitised_500(&app, st, &body);
    let (st, body) = app.get(&format!("{w}/Home/history"), None).await;
    assert_sanitised_500(&app, st, &body);
}

#[tokio::test]
async fn failed_asset_replacement_keeps_original_and_remote_verify_detects_storage_loss() {
    let app = spawn().await;
    let token = app.user("assetrollback").await;
    app.init_repo(&token, "demo").await;
    let r = "/repos/assetrollback/demo/releases";
    let (_, body) = app
        .post(r, &token, json!({"tag_name":"v1","title":"one"}))
        .await;
    let release = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();
    let url = app.url(&format!("{r}/{release}/assets"));
    let asset = app
        .client
        .post(&url)
        .bearer_auth(&token)
        .header("x-asset-filename", "sample")
        .body("original")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = asset["id"].as_i64().unwrap();
    let storage = app.repo_root.join("releases");
    let saved = app.repo_root.join("preserved-objects");
    std::fs::rename(&storage, &saved).unwrap();
    let (status, body) = app
        .get(&format!("{r}/assets/{id}?verify=true"), Some(&token))
        .await;
    assert_eq!(status, 404);
    assert_no_internals(&app, &body);
    std::fs::write(&storage, "blocked").unwrap();
    let failed = app
        .client
        .put(&url)
        .bearer_auth(&token)
        .header("x-expected-asset-id", id.to_string())
        .header("x-asset-filename", "sample")
        .body("replacement")
        .send()
        .await
        .unwrap();
    assert_eq!(failed.status(), 500);
    std::fs::remove_file(&storage).unwrap();
    std::fs::rename(&saved, &storage).unwrap();
    let (status, data) = app
        .get(&format!("{r}/assets/{id}/download"), Some(&token))
        .await;
    assert_eq!(status, 200);
    assert_eq!(data, "original");
}
