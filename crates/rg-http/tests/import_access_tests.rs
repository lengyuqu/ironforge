//! Target authorization and visibility for background imports.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::{http::HeaderMap, routing::get, Json, Router};
use common::{register_full, spawn_test_app_with_db, spawn_test_app_with_root};
use rg_db::entities::import_task::Model as ImportTask;
use rg_db::ops::{import_task_ops, label_ops, org_ops, repo_ops};
use serde_json::{json, Value};
use tokio::sync::Notify;

fn request(owner: &str, name: &str, gitea_url: Option<&str>) -> Value {
    json!({
        "target_owner": owner,
        "target_name": name,
        "platform": if gitea_url.is_some() { "gitea" } else { "git" },
        "source_url": gitea_url.unwrap_or("https://example.invalid/upstream/project.git"),
        "import_repo": false,
        "import_issues": false,
        "import_pull_requests": false,
        "import_releases": false,
        "import_labels": gitea_url.is_some(),
        "import_milestones": false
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

async fn accepted(response: reqwest::Response) -> ImportTask {
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, 201, "{body}");
    serde_json::from_str(&body).unwrap()
}

async fn finished(db: &rg_db::DatabaseConnection, task_id: i64) -> ImportTask {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let task = import_task_ops::find_by_id(db, task_id)
                .await
                .unwrap()
                .unwrap();
            if matches!(task.status.as_str(), "completed" | "failed") {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("import did not finish")
}

#[derive(Default)]
struct PauseLabels {
    requested: Notify,
    resume: Notify,
}

async fn gitea_source(private: bool, pause: Option<Arc<PauseLabels>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source_url = format!("http://{}/upstream/project", listener.local_addr().unwrap());
    let metadata = json!({
        "id": 1,
        "name": "project",
        "full_name": "upstream/project",
        "private": private,
        "internal": false,
        "default_branch": "main",
        "html_url": source_url,
        "clone_url": format!("{source_url}.git"),
        "owner": { "id": 1, "login": "upstream" }
    });
    let app = Router::new()
        .route(
            "/api/v1/repos/upstream/project",
            get(move || async move { Json(metadata) }),
        )
        .route(
            "/api/v1/repos/upstream/project/labels",
            get(move |headers: HeaderMap| async move {
                if let Some(pause) = pause {
                    pause.requested.notify_one();
                    pause.resume.notified().await;
                }
                let name = if headers.contains_key("authorization") {
                    "authenticated-label"
                } else {
                    "public-label"
                };
                Json(json!([{ "id": 1, "name": name, "color": "aabbcc" }]))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    source_url
}

#[tokio::test]
async fn imports_require_namespace_or_repository_access_and_recheck_writes() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner, owner_id) = register_full(&base, "import-owner", "import-owner@example.com").await;
    let (member, member_id) =
        register_full(&base, "import-member", "import-member@example.com").await;

    let org = org_ops::create_org(&db, "import-org", None, None, owner_id, "public")
        .await
        .unwrap();
    for namespace in ["import-owner", "import-org"] {
        let response = post(&base, "imports", &member, request(namespace, "new", None)).await;
        assert_eq!(response.status(), 403);
    }
    assert!(import_task_ops::find_by_user(&db, member_id, 10)
        .await
        .unwrap()
        .is_empty());

    org_ops::add_org_member(&db, org.id, member_id, "member")
        .await
        .unwrap();
    let import = accepted(
        post(
            &base,
            "imports",
            &member,
            request("import-org", "new", None),
        )
        .await,
    )
    .await;
    let done = finished(&db, import.id).await;
    assert_eq!(done.status, "completed", "{:?}", done.error);
    let created = repo_ops::find_by_org_and_name(&db, org.id, "new")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.owner_id, member_id);
    assert!(
        created.is_private,
        "unverified source must default to private"
    );

    let response = post(
        &base,
        "repos",
        &owner,
        json!({"name": "shared", "is_private": true}),
    )
    .await;
    assert_eq!(response.status(), 201);
    let repo_id = response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let collaborators = "repos/import-owner/shared/collaborators";
    let response = post(
        &base,
        collaborators,
        &owner,
        json!({"user_id": member_id, "permission": "read"}),
    )
    .await;
    assert_eq!(response.status(), 201);
    let collaborator_id = response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let response = post(
        &base,
        "imports",
        &member,
        request("import-owner", "shared", None),
    )
    .await;
    assert_eq!(response.status(), 403);

    let collaborator_url = format!("{base}/api/v1/{collaborators}");
    let client = reqwest::Client::new();
    let response = client
        .patch(format!("{collaborator_url}/{collaborator_id}"))
        .bearer_auth(&owner)
        .json(&json!({"permission": "write"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let pause = Arc::new(PauseLabels::default());
    let source = gitea_source(true, Some(pause.clone())).await;
    let import = accepted(
        post(
            &base,
            "imports",
            &member,
            request("import-owner", "shared", Some(&source)),
        )
        .await,
    )
    .await;
    assert_eq!(import.repo_id, Some(repo_id));
    tokio::time::timeout(Duration::from_secs(10), pause.requested.notified())
        .await
        .expect("authorized import did not fetch labels");
    let response = client
        .delete(format!("{collaborator_url}/{member_id}"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    pause.resume.notify_one();

    let denied = finished(&db, import.id).await;
    assert_eq!(denied.status, "failed");
    assert!(denied.error.unwrap().contains("write access"));
    assert!(label_ops::list_by_repo(&db, repo_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn private_sources_stay_private_and_public_imports_read_public_data() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner, owner_id) =
        register_full(&base, "import-visibility", "import-visibility@example.com").await;
    let response = post(&base, "repos", &owner, json!({"name": "public"})).await;
    assert_eq!(response.status(), 201);
    let public_id = response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let private_source = gitea_source(true, None).await;

    let mut body = request("import-visibility", "private-new", Some(&private_source));
    body["auth_token"] = json!("fixture-token");
    let import = accepted(post(&base, "imports", &owner, body).await).await;
    let done = finished(&db, import.id).await;
    assert_eq!(done.status, "completed", "{:?}", done.error);
    let target = repo_ops::find_by_owner_and_name(&db, owner_id, "private-new")
        .await
        .unwrap()
        .unwrap();
    assert!(target.is_private);
    assert_eq!(
        label_ops::list_by_repo(&db, target.id).await.unwrap()[0].name,
        "authenticated-label"
    );

    let import = accepted(
        post(
            &base,
            "imports",
            &owner,
            request("import-visibility", "public", Some(&private_source)),
        )
        .await,
    )
    .await;
    let denied = finished(&db, import.id).await;
    assert_eq!(denied.status, "failed");
    assert!(denied
        .error
        .unwrap()
        .contains("requires a private import target"));
    assert!(label_ops::list_by_repo(&db, public_id)
        .await
        .unwrap()
        .is_empty());
    assert!(
        !repo_ops::find_by_id(&db, public_id)
            .await
            .unwrap()
            .unwrap()
            .is_private
    );

    let public_source = gitea_source(false, None).await;
    let mut body = request("import-visibility", "public", Some(&public_source));
    body["auth_token"] = json!("fixture-token");
    let import = accepted(post(&base, "imports", &owner, body).await).await;
    let done = finished(&db, import.id).await;
    assert_eq!(done.status, "completed", "{:?}", done.error);
    assert_eq!(
        label_ops::list_by_repo(&db, public_id).await.unwrap()[0].name,
        "public-label"
    );
}

#[tokio::test]
async fn import_promotes_the_staged_clone_and_reuses_it_on_retry() {
    let (base, db, root) = spawn_test_app_with_root().await;
    let (owner, owner_id) = register_full(&base, "import-clone", "import-clone@example.com").await;
    let source = root.join("import-clone/source.git");
    let response = post(
        &base,
        "repos",
        &owner,
        json!({"name": "source", "is_private": true, "auto_init": true}),
    )
    .await;
    assert_eq!(response.status(), 201);
    let source_head = gix::open(&source).unwrap().head_id().unwrap().detach();

    let mut body = request("import-clone", "copied", None);
    body["import_repo"] = json!(true);
    body["source_url"] = json!(source);
    let import = accepted(post(&base, "imports", &owner, body.clone()).await).await;
    let first = finished(&db, import.id).await;
    assert_eq!(first.status, "completed", "{:?}", first.error);
    let copied = repo_ops::find_by_owner_and_name(&db, owner_id, "copied")
        .await
        .unwrap()
        .unwrap();
    let destination = root.join("import-clone/copied.git");
    assert!(copied.is_private);
    assert_eq!(
        gix::open(&destination).unwrap().head_id().unwrap().detach(),
        source_head
    );
    let config = std::fs::read_to_string(destination.join("config")).unwrap();
    assert!(!config.contains(&*source.to_string_lossy()));

    let retry = accepted(post(&base, "imports", &owner, body).await).await;
    assert_eq!(retry.repo_id, Some(copied.id));
    let second = finished(&db, retry.id).await;
    assert_eq!(second.status, "completed", "{:?}", second.error);
    assert_eq!(
        gix::open(&destination).unwrap().head_id().unwrap().detach(),
        source_head
    );
}
