//! P1 A-group server coverage: suggestion preview validates like apply,
//! writes no commit/state, enforces write permission, and refuses outdated
//! head state.

use crate::common::{build_test_app_state, register_full, setup_test_db};
use serde_json::{json, Value};

struct TestApp {
    base: String,
    db: rg_db::DatabaseConnection,
    _dir: tempfile::TempDir,
}

async fn start_app() -> (TestApp, std::path::PathBuf, std::path::PathBuf) {
    let (db, app_dir) = setup_test_db().await;
    let repo_root = app_dir.path().join("repos");
    std::fs::create_dir_all(&repo_root).unwrap();
    let app = rg_http::create_router_for_test(build_test_app_state(db.clone(), repo_root.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_db = db.clone();
    let server_root = repo_root.clone();
    let keep = app_dir.path().to_path_buf();
    tokio::spawn(async move {
        let _ = (&server_db, &server_root);
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    (
        TestApp {
            base,
            db,
            _dir: app_dir,
        },
        repo_root,
        keep,
    )
}

fn git(path: &std::path::Path, args: &[&str]) -> String {
    let out = rg_git::cli_gateway::global_gateway()
        .as_ref()
        .unwrap()
        .run(args, Some(path))
        .unwrap();
    out.ensure_success().unwrap();
    out.stdout_str().trim().to_string()
}

#[tokio::test]
async fn suggestion_preview_is_read_only_and_matches_apply() {
    let (app, repo_root, _keep) = start_app().await;
    let base = &app.base;
    let (owner_token, _owner_id) =
        register_full(base, "prev-owner", "prev-owner@example.com").await;
    let (outsider_token, _) =
        register_full(base, "prev-outsider", "prev-outsider@example.com").await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_token)
        .json(&json!({"name": "preview-code", "is_private": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let bare = repo_root.join("prev-owner/preview-code.git");
    let work = tempfile::tempdir().unwrap();
    git(work.path(), &["init", "--initial-branch=main"]);
    git(work.path(), &["config", "user.name", "Test"]);
    git(work.path(), &["config", "user.email", "t@example.invalid"]);
    std::fs::create_dir_all(work.path().join("src")).unwrap();
    std::fs::write(
        work.path().join("src/lib.rs"),
        "pub fn value() -> i32 {\n    let enabled = true;\n    // redundant\n    enabled\n}\n",
    )
    .unwrap();
    git(work.path(), &["add", "."]);
    git(work.path(), &["commit", "-m", "base"]);
    git(
        work.path(),
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git(work.path(), &["push", "origin", "main"]);
    git(work.path(), &["checkout", "-b", "feature"]);
    std::fs::write(
        work.path().join("src/lib.rs"),
        "pub fn value() -> i32 {\n    let enabled = true;\n    // redundant\n    enabled\n}\n",
    )
    .unwrap();
    git(work.path(), &["commit", "--allow-empty", "-m", "feature"]);
    git(work.path(), &["push", "origin", "feature"]);
    let head_sha = git(work.path(), &["rev-parse", "HEAD"]);

    let pr = client
        .post(format!("{base}/api/v1/repos/prev-owner/preview-code/pulls"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "Tune", "head": "feature", "base": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(pr.status(), 201, "{}", pr.text().await.unwrap());
    let pr_number = pr.json::<Value>().await.unwrap()["number"]
        .as_i64()
        .unwrap();
    let pulls = format!("{base}/api/v1/repos/prev-owner/preview-code/pulls/{pr_number}");

    let comment = client
        .post(format!("{pulls}/comments"))
        .bearer_auth(&owner_token)
        .json(&json!({
            "path": "src/lib.rs",
            "start_line": 2,
            "start_side": "RIGHT",
            "line": 2,
            "side": "RIGHT",
            "body": "Turn it off",
            "suggestion": "    let enabled = false;"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(comment.status(), 201, "{}", comment.text().await.unwrap());
    let suggestion_id = comment.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let before_branch = git(&bare, &["rev-parse", "refs/heads/feature"]);

    // Preview succeeds and writes nothing.
    let preview = client
        .post(format!("{pulls}/suggestions/preview"))
        .bearer_auth(&owner_token)
        .json(&json!({"comment_ids": [suggestion_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(preview.status(), 200, "{}", preview.text().await.unwrap());
    let preview_body: Value = preview.json().await.unwrap();
    assert_eq!(preview_body["dry_run"], true);
    assert_eq!(preview_body["head_sha"], head_sha);
    assert_eq!(preview_body["files"][0]["path"], "src/lib.rs");
    assert_eq!(
        preview_body["files"][0]["comment_ids"],
        json!([suggestion_id])
    );
    assert!(preview_body["files"][0]["after"]
        .as_str()
        .unwrap()
        .contains("let enabled = false;"));
    assert_eq!(preview_body["would"][0]["effect"], "apply_suggestions");
    assert_eq!(
        preview_body["not_evaluated"],
        json!(["webhook", "ci_trigger", "notification", "merge_queue"])
    );
    assert_eq!(
        git(&bare, &["rev-parse", "refs/heads/feature"]),
        before_branch
    );
    let comments_after_preview: Vec<Value> = client
        .get(format!("{pulls}/comments"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(comments_after_preview[0]["suggestion_applied_at"].is_null());
    assert!(comments_after_preview[0]["suggestion_commit_sha"].is_null());

    // Read-only users cannot preview (same permission as apply).
    let denied = client
        .post(format!("{pulls}/suggestions/preview"))
        .bearer_auth(&outsider_token)
        .json(&json!({"comment_ids": [suggestion_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let anonymous = client
        .post(format!("{pulls}/suggestions/preview"))
        .json(&json!({"comment_ids": [suggestion_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);

    // Invalid input is rejected the same way as apply.
    let empty = client
        .post(format!("{pulls}/suggestions/preview"))
        .bearer_auth(&owner_token)
        .json(&json!({"comment_ids": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), 400);

    // Applying commits exactly the previewed content.
    let applied = client
        .post(format!("{pulls}/comments/{suggestion_id}/suggestion/apply"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(applied.status(), 200, "{}", applied.text().await.unwrap());
    let applied_sha = applied.json::<Value>().await.unwrap()["commit_sha"]
        .as_str()
        .unwrap()
        .to_string();
    let content = git(&bare, &["show", "refs/heads/feature:src/lib.rs"]);
    assert_eq!(
        format!("{content}\n"),
        preview_body["files"][0]["after"].as_str().unwrap()
    );
    assert_ne!(applied_sha, before_branch);

    // Re-previewing an already-applied suggestion is a conflict, not a plan.
    let again = client
        .post(format!("{pulls}/suggestions/preview"))
        .bearer_auth(&owner_token)
        .json(&json!({"comment_ids": [suggestion_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 409);
}

#[tokio::test]
async fn suggestion_preview_refuses_outdated_head() {
    let (app, repo_root, _keep) = start_app().await;
    let base = &app.base;
    let (owner_token, _) = register_full(base, "prev2-owner", "prev2-owner@example.com").await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_token)
        .json(&json!({"name": "outdated-code", "is_private": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let repo_id = created.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let bare = repo_root.join("prev2-owner/outdated-code.git");
    let work = tempfile::tempdir().unwrap();
    git(work.path(), &["init", "--initial-branch=main"]);
    git(work.path(), &["config", "user.name", "Test"]);
    git(work.path(), &["config", "user.email", "t@example.invalid"]);
    std::fs::write(work.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
    git(work.path(), &["add", "."]);
    git(work.path(), &["commit", "-m", "base"]);
    git(
        work.path(),
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git(work.path(), &["push", "origin", "main"]);
    git(work.path(), &["checkout", "-b", "feature"]);
    std::fs::write(work.path().join("a.txt"), "one\nTWO\nthree\n").unwrap();
    git(work.path(), &["commit", "-am", "feature"]);
    git(work.path(), &["push", "origin", "feature"]);

    let pr = client
        .post(format!(
            "{base}/api/v1/repos/prev2-owner/outdated-code/pulls"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "Change", "head": "feature", "base": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(pr.status(), 201);
    let pulls = format!("{base}/api/v1/repos/prev2-owner/outdated-code/pulls/1");
    let comment = client
        .post(format!("{pulls}/comments"))
        .bearer_auth(&owner_token)
        .json(&json!({
            "path": "a.txt", "line": 2, "side": "RIGHT",
            "body": "change", "suggestion": "better"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(comment.status(), 201);
    let suggestion_id = comment.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    let ok = client
        .post(format!("{pulls}/suggestions/preview"))
        .bearer_auth(&owner_token)
        .json(&json!({"comment_ids": [suggestion_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);

    // Advance the branch and PR head outside the suggestion flow.
    std::fs::write(work.path().join("a.txt"), "one\nnewer\nthree\n").unwrap();
    git(work.path(), &["commit", "-am", "new head"]);
    git(work.path(), &["push", "origin", "feature"]);
    let new_head = git(work.path(), &["rev-parse", "HEAD"]);
    let updated =
        rg_db::ops::pull_request_ops::update_open_head_sha(&app.db, repo_id, "feature", &new_head)
            .await
            .unwrap();
    assert_eq!(updated.len(), 1);

    let branch_before = git(&bare, &["rev-parse", "refs/heads/feature"]);
    let stale = client
        .post(format!("{pulls}/suggestions/preview"))
        .bearer_auth(&owner_token)
        .json(&json!({"comment_ids": [suggestion_id]}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 409, "{}", stale.text().await.unwrap());
    assert_eq!(
        git(&bare, &["rev-parse", "refs/heads/feature"]),
        branch_before
    );
    let apply_stale = client
        .post(format!("{pulls}/comments/{suggestion_id}/suggestion/apply"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(apply_stale.status(), 409);
}
