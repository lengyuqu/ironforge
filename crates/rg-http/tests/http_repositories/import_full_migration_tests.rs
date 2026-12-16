//! Full-migration import coverage: repository metadata, release assets and
//! webhooks, plus retry of a partial GitHub-compatible import.

use crate::common;
use common::{register_full, spawn_test_app_with_root};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use rg_db::entities::import_task::Model as ImportTask;
use rg_db::ops::{import_task_ops, release_ops, repo_ops, webhook_ops};
use serde_json::{json, Value};

fn request(owner: &str, name: &str, source_url: &str) -> Value {
    json!({
        "target_owner": owner,
        "target_name": name,
        "platform": "gitea",
        "source_url": source_url,
        "import_repo": false,
        "import_issues": false,
        "import_pull_requests": false,
        "import_wiki": false,
        "import_releases": true,
        "import_labels": false,
        "import_milestones": false,
        "import_webhooks": true,
        "import_release_assets": true
    })
}

async fn post(base: &str, path: &str, token: &str, body: Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{base}/api/v1/{path}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn finished(db: &rg_db::DatabaseConnection, task_id: i64) -> ImportTask {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let task = import_task_ops::find_by_id(db, task_id)
                .await
                .unwrap()
                .unwrap();
            if matches!(task.status.as_str(), "completed" | "partial" | "failed") {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("import did not finish")
}

/// Gitea-compatible source exposing full repository metadata, one release with
/// two assets, and one active webhook. `fail_second` makes the second asset
/// download fail so a partial import and its retry can be exercised.
async fn gitea_full_source(fail_second: Arc<AtomicBool>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let source_url = format!("http://{addr}/upstream/project");
    let metadata = json!({
        "id": 9,
        "name": "project",
        "full_name": "upstream/project",
        "description": "Upstream project description",
        "private": true,
        "internal": false,
        "default_branch": "trunk",
        "html_url": source_url,
        "clone_url": format!("{source_url}.git"),
        "topics": ["rust", "ssh", "rust"],
        "website": "https://project.example.test",
        "license": { "key": "mit", "spdx_id": "MIT", "name": "MIT License" },
        "owner": { "id": 1, "login": "upstream" }
    });
    let releases = json!([{
        "id": 900,
        "tag_name": "v1.0.0",
        "name": "First release",
        "body": "Release body",
        "prerelease": false,
        "draft": false,
        "created_at": "2026-01-02T03:04:05Z",
        "published_at": "2026-01-02T03:04:05Z",
        "assets": [
            {
                "id": 501,
                "name": "app.tar.gz",
                "content_type": "application/gzip",
                "size": 12,
                "download_count": 0,
                "browser_download_url": format!("http://{addr}/assets/app.tar.gz"),
                "created_at": "2026-01-02T03:04:05Z"
            },
            {
                "id": 502,
                "name": "fail.bin",
                "content_type": "application/octet-stream",
                "size": 9,
                "download_count": 0,
                "browser_download_url": format!("http://{addr}/assets/fail.bin"),
                "created_at": "2026-01-02T03:04:05Z"
            }
        ]
    }]);
    let hooks = json!([{
        "id": 77,
        "active": true,
        "events": ["push", "pull_request"],
        "config": {
            "url": format!("http://{addr}/hook-target"),
            "content_type": "json"
        }
    }]);

    let app = Router::new()
        .route(
            "/api/v1/repos/upstream/project",
            get(move || {
                let metadata = metadata.clone();
                async move { Json(metadata) }
            }),
        )
        .route(
            "/api/v1/repos/upstream/project/releases",
            get(move || {
                let releases = releases.clone();
                async move { Json(releases) }
            }),
        )
        .route(
            "/api/v1/repos/upstream/project/hooks",
            get(move || {
                let hooks = hooks.clone();
                async move { Json(hooks) }
            }),
        )
        .route("/assets/app.tar.gz", get(|| async { "hello-asset!" }))
        .route(
            "/assets/fail.bin",
            get(move || {
                let fail_second = fail_second.clone();
                async move {
                    if fail_second.load(Ordering::SeqCst) {
                        (StatusCode::INTERNAL_SERVER_ERROR, "upstream unavailable")
                    } else {
                        (StatusCode::OK, "recovered")
                    }
                }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    source_url
}

#[tokio::test]
async fn create_repo_response_carries_settings_version() {
    let (base, _db, _root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "settings-owner", "settings-owner@example.com").await;
    let response = post(
        &base,
        "repos",
        &owner,
        json!({"name": "fresh", "is_private": true}),
    )
    .await;
    assert_eq!(response.status(), 201);
    let body: Value = response.json().await.unwrap();
    let version = body["settings_version"]
        .as_str()
        .expect("POST /repos must return settings_version");
    assert!(!version.is_empty());
}

#[tokio::test]
async fn full_import_applies_repo_metadata_release_assets_and_webhooks() {
    let (base, db) = common::spawn_test_app_with_db().await;
    let (owner, _) = register_full(&base, "full-owner", "full-owner@example.com").await;
    let source = gitea_full_source(Arc::new(AtomicBool::new(false))).await;

    let response = post(
        &base,
        "imports",
        &owner,
        request("full-owner", "imported", &source),
    )
    .await;
    assert_eq!(response.status(), 201);
    let task: ImportTask = response.json().await.unwrap();
    let completed = finished(&db, task.id).await;
    assert_eq!(completed.status, "completed", "{:?}", completed.error);
    let stats: Value = serde_json::from_str(completed.stats.as_deref().unwrap()).unwrap();
    assert_eq!(stats["repo_metadata_fields_applied"], 5);
    assert_eq!(stats["releases_imported"], 1);
    assert_eq!(stats["release_assets_imported"], 2);
    assert_eq!(stats["webhooks_imported"], 1);
    assert_eq!(stats["webhooks_secret_reentry_required"], 1);
    assert!(stats.get("failures").is_none());
    assert!(completed.import_webhooks);
    assert!(completed.import_release_assets);

    let repo = repo_ops::find_by_owner_and_name(&db, task.user_id, "imported")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        repo.description.as_deref(),
        Some("Upstream project description")
    );
    assert_eq!(repo.site.as_deref(), Some("https://project.example.test"));
    assert_eq!(repo.license.as_deref(), Some("MIT"));
    assert_eq!(repo.default_branch, "trunk");
    assert_eq!(
        rg_db::entities::repository::topic_list(repo.topics.as_deref().unwrap()),
        vec!["rust".to_string(), "ssh".to_string()]
    );

    // The public API exposes topics as an array alongside the other fields.
    let fetched: Value = reqwest::Client::new()
        .get(format!("{base}/api/v1/repos/full-owner/imported"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched["topics"], json!(["rust", "ssh"]));
    assert_eq!(fetched["site"], "https://project.example.test");
    assert_eq!(fetched["license"], "MIT");
    assert!(fetched["settings_version"].as_str().is_some());

    let release = release_ops::find_by_repo_and_tag(&db, repo.id, "v1.0.0")
        .await
        .unwrap()
        .unwrap();
    let assets = release_ops::list_assets(&db, release.id).await.unwrap();
    let mut names = assets
        .into_iter()
        .map(|asset| asset.filename)
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, vec!["app.tar.gz", "fail.bin"]);

    let hooks = webhook_ops::list_by_repo(&db, repo.id).await.unwrap();
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].events, "push,pull_request");
    assert!(hooks[0].active);
    assert_eq!(hooks[0].secret, None, "secrets must never be copied");
}

#[tokio::test]
async fn partial_asset_failure_is_recorded_and_retry_imports_the_rest() {
    let (base, db, _root) = common::spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "retry-full-owner", "retry-full-owner@example.com").await;
    let fail_second = Arc::new(AtomicBool::new(true));
    let source = gitea_full_source(fail_second.clone()).await;

    let response = post(
        &base,
        "imports",
        &owner,
        request("retry-full-owner", "imported", &source),
    )
    .await;
    assert_eq!(response.status(), 201);
    let task: ImportTask = response.json().await.unwrap();
    let first = finished(&db, task.id).await;
    assert_eq!(first.status, "partial");
    let stats: Value = serde_json::from_str(first.stats.as_deref().unwrap()).unwrap();
    assert_eq!(stats["releases_imported"], 1);
    assert_eq!(stats["release_assets_imported"], 1);
    let failures = stats["failures"].as_array().unwrap();
    assert!(failures.iter().any(|failure| {
        failure["object"] == "release_asset"
            && failure["source_number"] == 502
            && failure["reason"] == "download"
    }));

    fail_second.store(false, Ordering::SeqCst);
    let retried = post(
        &base,
        &format!("imports/{}/retry", task.id),
        &owner,
        json!({}),
    )
    .await;
    assert_eq!(retried.status(), 202);
    let second = finished(&db, task.id).await;
    assert_eq!(second.status, "completed", "{:?}", second.error);
    let stats: Value = serde_json::from_str(second.stats.as_deref().unwrap()).unwrap();
    assert_eq!(stats["releases_imported"], 1, "existing release is reused");
    assert_eq!(
        stats["release_assets_imported"], 2,
        "only the missing asset is added"
    );
    assert_eq!(
        stats["webhooks_imported"], 1,
        "existing webhook is not duplicated"
    );
    assert!(stats.get("failures").is_none());

    let repo = repo_ops::find_by_owner_and_name(&db, task.user_id, "imported")
        .await
        .unwrap()
        .unwrap();
    let release = release_ops::find_by_repo_and_tag(&db, repo.id, "v1.0.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        release_ops::list_assets(&db, release.id)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        webhook_ops::list_by_repo(&db, repo.id).await.unwrap().len(),
        1
    );
}
