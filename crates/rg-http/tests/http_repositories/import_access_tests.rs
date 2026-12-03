//! Authorization, visibility and repository content for background imports.

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use axum::{http::HeaderMap, routing::get, Json, Router};
use common::{register_full, spawn_test_app_with_db, spawn_test_app_with_root};
use rg_db::entities::import_task::Model as ImportTask;
use rg_db::ops::{
    import_task_ops, issue_comment_ops, label_ops, org_ops, pull_request_ops, repo_ops,
};
use sea_orm::{ActiveValue::Set, ConnectionTrait};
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
    let value: Value = serde_json::from_str(&body).unwrap();
    assert!(value.get("auth_token_encrypted").is_none());
    serde_json::from_value(value).unwrap()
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

#[tokio::test]
async fn partial_import_retry_is_scoped_to_the_requester_and_hides_stored_credentials() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner, _) = register_full(&base, "retry-owner", "retry-owner@example.test").await;
    let (other, _) = register_full(&base, "retry-other", "retry-other@example.test").await;
    let mut input = request("retry-owner", "target", None);
    input["auth_token"] = json!("fixture-initial");
    let task = accepted(post(&base, "imports", &owner, input).await).await;
    let first = finished(&db, task.id).await;
    assert_eq!(first.status, "completed");

    // Match a pre-encryption row and use an invalid source URL to exercise a
    // failed retry without contacting any external service.
    let mut legacy: rg_db::entities::import_task::ActiveModel = first.into();
    legacy.platform = Set("cnb".into());
    legacy.source_url = Set("invalid-source".into());
    legacy.auth_token_encrypted = Set(Some("fixture-legacy".into()));
    import_task_ops::update(&db, legacy).await.unwrap();
    let stats = json!({
        "issues_imported": 1,
        "failures": [{"object":"issue","source_number":8,"reason":"fetch_comments"}],
    })
    .to_string();
    import_task_ops::finish(&db, task.id, &stats, true, None)
        .await
        .unwrap();

    let details = format!("imports/{}", task.id);
    let retry = format!("{details}/retry");
    let response = post(&base, &retry, &other, json!({})).await;
    assert_eq!(response.status(), 404);
    let http = reqwest::Client::new();
    let response = http
        .get(format!("{base}/api/v1/{details}"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert!(body.get("auth_token_encrypted").is_none());
    assert_eq!(body["status"], "partial");
    assert_eq!(body["stats"], stats);

    for _ in 0..2 {
        let response = post(&base, &retry, &owner, json!({})).await;
        assert_eq!(response.status(), 202);
        let body: Value = response.json().await.unwrap();
        assert!(body.get("auth_token_encrypted").is_none());
        assert_eq!(body["status"], "pending");
        let result = finished(&db, task.id).await;
        assert_eq!(result.status, "partial");
        assert_eq!(result.stats.as_deref(), Some(stats.as_str()));
    }
}

async fn pr_reviews(base: &str, token: &str, repo_path: &str, number: i64) -> Value {
    let response = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/repos/{repo_path}/pulls/{number}/reviews"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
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
            "/api/v1/repos/upstream/project/pulls",
            get(|| async {
                Json(json!([{
                    "number": 12,
                    "title": "Imported pull request",
                    "state": "open",
                    "head": { "ref": "topic", "sha": "b".repeat(40) },
                    "base": { "ref": "main", "sha": "a".repeat(40) },
                    "labels": [],
                    "created_at": "2026-01-02T03:04:05Z",
                    "updated_at": "2026-01-02T03:04:05Z"
                }]))
            }),
        )
        .route(
            "/api/v1/repos/upstream/project/issues/12/comments",
            get(|| async {
                Json(json!([{
                    "id": 141,
                    "body": "General pull request discussion",
                    "created_at": "2026-01-02T04:04:05Z",
                    "updated_at": "2026-01-02T04:04:05Z"
                }]))
            }),
        )
        .route(
            "/api/v1/repos/upstream/project/pulls/12/reviews",
            get(|| async {
                Json(json!([{
                    "id": 142,
                    "body": "Formal review",
                    "state": "APPROVED",
                    "submitted_at": "2026-01-02T05:04:05Z"
                }]))
            }),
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

async fn gitlab_source(project_id: i64, fork_id: i64, head_sha: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source_url = format!("http://{}/upstream/project", listener.local_addr().unwrap());
    let project = json!({
        "id": project_id,
        "name": "project",
        "path_with_namespace": "upstream/project",
        "visibility": "private",
        "default_branch": "develop",
        "web_url": source_url,
        "http_url_to_repo": format!("{source_url}.git"),
        "namespace": { "id": 1, "name": "upstream", "path": "upstream", "kind": "group" }
    });
    let same_project = json!({
        "id": 100,
        "iid": 7,
        "title": "Same project",
        "state": "opened",
        "source_branch": "topic",
        "target_branch": "develop",
        "source_project_id": project_id,
        "target_project_id": project_id,
        "diff_refs": { "head_sha": head_sha },
        "labels": [],
        "created_at": "2026-01-02T03:04:05Z",
        "updated_at": "2026-01-02T03:04:05Z"
    });
    let mut fork = same_project.clone();
    fork["id"] = json!(101);
    fork["iid"] = json!(8);
    fork["source_project_id"] = json!(fork_id);
    let mut deleted_source = same_project.clone();
    deleted_source["id"] = json!(102);
    deleted_source["iid"] = json!(9);
    deleted_source["source_project_id"] = Value::Null;
    let mut other_target = same_project.clone();
    other_target["id"] = json!(103);
    other_target["iid"] = json!(10);
    other_target["source_project_id"] = json!(fork_id);
    other_target["target_project_id"] = json!(fork_id);
    let requests = vec![same_project, fork, deleted_source, other_target];

    let app = Router::new()
        .route(
            "/api/v4/projects/{project}",
            get(move || async move { Json(project) }),
        )
        .route(
            "/api/v4/projects/{project}/merge_requests",
            get(move || async move { Json(requests) }),
        )
        .route(
            "/api/v4/projects/{project}/merge_requests/7/notes",
            get(|| async {
                Json(json!([{
                    "id": 99,
                    "body": "Imported GitLab discussion",
                    "system": false,
                    "created_at": "2026-01-02T03:04:05Z",
                    "updated_at": "2026-01-02T03:04:05Z"
                }]))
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
        json!({"name": "source", "is_private": true, "auto_init": true, "default_branch": "develop"}),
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
    assert_eq!(copied.default_branch, "develop");
    assert_eq!(
        gix::open(&destination)
            .unwrap()
            .head_name()
            .unwrap()
            .unwrap()
            .shorten()
            .to_string(),
        "develop"
    );
    assert_eq!(
        gix::open(&destination).unwrap().head_id().unwrap().detach(),
        source_head
    );
    let config = std::fs::read_to_string(destination.join("config")).unwrap();
    assert!(!config.contains(&*source.to_string_lossy()));

    let retry = accepted(post(&base, "imports", &owner, body.clone()).await).await;
    assert_eq!(retry.repo_id, Some(copied.id));
    let second = finished(&db, retry.id).await;
    assert_eq!(second.status, "completed", "{:?}", second.error);
    assert_eq!(
        gix::open(&destination).unwrap().head_id().unwrap().detach(),
        source_head
    );

    let response = post(
        &base,
        "repos",
        &owner,
        json!({"name": "existing", "is_private": true, "auto_init": true, "default_branch": "release"}),
    )
    .await;
    assert_eq!(response.status(), 201);
    let existing = root.join("import-clone/existing.git");
    let old_head = gix::open(&existing).unwrap().head_id().unwrap().detach();
    body["target_name"] = json!("existing");
    let import = accepted(post(&base, "imports", &owner, body).await).await;
    let result = finished(&db, import.id).await;
    assert_eq!(result.status, "completed", "{:?}", result.error);
    let existing_repo = repo_ops::find_by_id(&db, result.repo_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(existing_repo.default_branch, "release");
    let git = gix::open(&existing).unwrap();
    assert_eq!(
        git.head_name().unwrap().unwrap().shorten().to_string(),
        "release"
    );
    assert_eq!(git.head_id().unwrap().detach(), old_head);
}

#[tokio::test]
async fn a_failed_default_branch_write_keeps_the_original_bare_repository() {
    let (base, db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "import-rollback", "import-rollback@example.com").await;
    let source = root.join("import-rollback/source.git");
    let response = post(
        &base, "repos", &owner,
        json!({"name": "source", "is_private": true, "auto_init": true, "default_branch": "develop"}),
    ).await;
    assert_eq!(response.status(), 201);
    let response = post(
        &base,
        "repos",
        &owner,
        json!({"name": "empty", "is_private": true}),
    )
    .await;
    assert_eq!(response.status(), 201);
    let destination = root.join("import-rollback/empty.git");
    let old_head = std::fs::read_to_string(destination.join("HEAD")).unwrap();
    db.execute_unprepared(
        "CREATE TRIGGER refuse_fixture_default_branch_update
         BEFORE UPDATE OF default_branch ON repositories WHEN OLD.name = 'empty'
         BEGIN SELECT RAISE(ABORT, 'fixture rejected branch update'); END",
    )
    .await
    .unwrap();

    let mut body = request("import-rollback", "empty", None);
    body["import_repo"] = json!(true);
    body["source_url"] = json!(source);
    let import = accepted(post(&base, "imports", &owner, body).await).await;
    let failed = finished(&db, import.id).await;
    assert_eq!(failed.status, "failed");
    assert_eq!(
        std::fs::read_to_string(destination.join("HEAD")).unwrap(),
        old_head
    );
    assert!(gix::open(&destination).unwrap().head_id().is_err());
    let unchanged = repo_ops::find_by_id(&db, failed.repo_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.default_branch, "main");
}

#[tokio::test]
async fn github_compatible_pr_discussion_is_readable_on_the_pull_request() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner, _) =
        register_full(&base, "import-discussion", "import-discussion@example.com").await;
    let response = post(
        &base,
        "repos",
        &owner,
        json!({"name": "imported", "is_private": true}),
    )
    .await;
    assert_eq!(response.status(), 201);
    let repo_id = response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let repo_path = "import-discussion/imported";
    let issue = post(
        &base,
        &format!("repos/{repo_path}/issues"),
        &owner,
        json!({"title": "Local issue"}),
    )
    .await;
    assert_eq!(issue.status(), 201);
    let issue_id = issue.json::<Value>().await.unwrap()["id"].as_i64().unwrap();

    let upstream = gitea_source(true, None).await;
    let mut body = request("import-discussion", "imported", Some(&upstream));
    body["import_pull_requests"] = json!(true);
    body["import_labels"] = json!(false);
    let import = accepted(post(&base, "imports", &owner, body).await).await;
    let completed = finished(&db, import.id).await;
    assert_eq!(completed.status, "completed", "{:?}", completed.error);
    let pr = pull_request_ops::find_by_repo_and_number(&db, repo_id, 12)
        .await
        .unwrap()
        .unwrap();
    // Separate tables can assign the same ID to an unrelated issue.
    assert_eq!(pr.id, issue_id);
    assert!(issue_comment_ops::list_by_issue(&db, issue_id)
        .await
        .unwrap()
        .is_empty());
    let reviews = pr_reviews(&base, &owner, repo_path, 12).await;
    let reviews = reviews.as_array().unwrap();
    assert_eq!(reviews.len(), 2);
    assert!(reviews
        .iter()
        .any(|row| row["body"] == "General pull request discussion" && row["action"] == "comment"));
    assert!(reviews
        .iter()
        .any(|row| row["body"] == "Formal review" && row["action"] == "approve"));
}

#[tokio::test]
async fn gitlab_merge_requests_use_only_verified_local_project_identity() {
    let (base, db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "import-gitlab", "import-gitlab@example.com").await;
    let unrelated = post(
        &base, "repos", &owner,
        json!({"name": "unrelated", "is_private": true, "auto_init": true, "default_branch": "topic"}),
    ).await;
    assert_eq!(unrelated.status(), 201);
    let unrelated_id = unrelated.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let target = post(
        &base, "repos", &owner,
        json!({"name": "imported", "is_private": true, "auto_init": true, "default_branch": "develop"}),
    ).await;
    assert_eq!(target.status(), 201);
    let target_id = target.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let target_path = root.join("import-gitlab/imported.git");
    let sha = gix::open(&target_path)
        .unwrap()
        .head_id()
        .unwrap()
        .detach()
        .to_string();
    rg_git::ops::update_ref(&target_path, "refs/heads/topic", &sha, "fixture branch").unwrap();

    // Both external project IDs also exist locally, but designate different
    // repositories there. A matching number does not establish provenance.
    let upstream = gitlab_source(unrelated_id, target_id, &sha).await;
    let mut body = request("import-gitlab", "imported", Some(&upstream));
    body["platform"] = json!("gitlab");
    body["import_pull_requests"] = json!(true);
    body["import_labels"] = json!(false);
    let import = accepted(post(&base, "imports", &owner, body).await).await;
    let completed = finished(&db, import.id).await;
    assert_eq!(completed.status, "completed", "{:?}", completed.error);
    let stats: Value = serde_json::from_str(completed.stats.as_deref().unwrap()).unwrap();
    assert_eq!(stats["prs_imported"], 1);
    assert_eq!(stats["prs_skipped_unmapped_source"], 3);

    let mr = pull_request_ops::find_by_repo_and_number(&db, target_id, 7)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mr.head_repo_id, None);
    assert_eq!(mr.head_branch, "topic");
    assert_eq!(mr.head_sha.as_deref(), Some(sha.as_str()));
    let repo_path = "import-gitlab/imported";
    let reviews = pr_reviews(&base, &owner, repo_path, 7).await;
    assert_eq!(reviews[0]["action"], "comment");
    assert_eq!(reviews[0]["body"], "Imported GitLab discussion");
    let diff = reqwest::Client::new()
        .get(format!("{base}/api/v1/repos/{repo_path}/pulls/7/diff"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(diff.status(), 200);
    for skipped in [8, 9, 10] {
        assert!(
            pull_request_ops::find_by_repo_and_number(&db, target_id, skipped)
                .await
                .unwrap()
                .is_none()
        );
    }
}
