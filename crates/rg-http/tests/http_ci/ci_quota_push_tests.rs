//! The push path must tell CI **who** pushed, so the agent quota (R10, #40) can
//! limit agents without touching people.
//!
//! `rg-http` cannot depend on `rg-ci` (and `Cargo.*` is frozen for T05), so this
//! test proves the wiring with a recording `CiTrigger`: a REST file commit — the
//! same post-push hook a git push uses — reaches the engine with
//! `trigger_type = "push"` and `triggered_by = <pusher>`. What the engine then
//! does with an over-quota agent (409 `CI_QUOTA_CONCURRENCY`) is covered in
//! `rg-ci`'s `quota::tests::push_triggered_pipelines_are_gated_for_agents_only`.

use crate::common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Client;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Notify;

const PASSWORD: &str = "Qz7$wRtm";

#[derive(Debug, Clone)]
struct Call {
    trigger_type: String,
    triggered_by: Option<i64>,
    repo_id: i64,
    commit_sha: String,
}

#[derive(Default)]
struct HookPause {
    entered: Notify,
    release: Notify,
}

/// Records what `trigger_pipeline` was called with — no pipeline is created.
#[derive(Clone, Default)]
struct RecordingCi {
    calls: Arc<Mutex<Vec<Call>>>,
    pause_first: Option<Arc<HookPause>>,
}

impl RecordingCi {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl rg_core::ci::CiTrigger for RecordingCi {
    fn has_ci_config(&self, _repo_path: &std::path::Path, _commit_sha: &str) -> bool {
        true
    }

    fn trigger_pipeline<'a>(
        &'a self,
        params: rg_core::ci::TriggerPipelineParams<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<i64>> + Send + 'a>> {
        let mut calls = self.calls.lock().unwrap();
        let pause = if calls.is_empty() {
            self.pause_first.clone()
        } else {
            None
        };
        calls.push(Call {
            trigger_type: params.trigger_type.to_string(),
            triggered_by: params.triggered_by,
            repo_id: params.repo_id,
            commit_sha: params.commit_sha.to_string(),
        });
        Box::pin(async move {
            if let Some(pause) = pause {
                pause.entered.notify_one();
                pause.release.notified().await;
            }
            Ok(1)
        })
    }

    fn resume_pipeline<'a>(
        &'a self,
        _params: rg_core::ci::ResumePipelineParams<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn dispatch_workflow<'a>(
        &'a self,
        _params: rg_core::ci::DispatchWorkflowParams<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<i64>> + Send + 'a>> {
        Box::pin(async { Ok(0) })
    }

    fn workflow_catalog(
        &self,
        _repo_path: &std::path::Path,
        commit_sha: &str,
    ) -> anyhow::Result<rg_core::ci::workflow::WorkflowCatalog> {
        Ok(rg_core::ci::workflow::WorkflowCatalog {
            commit_sha: commit_sha.to_string(),
            workflows: Vec::new(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_and_rest_hooks_follow_ref_update_order() {
    let pause = Arc::new(HookPause::default());
    let app = spawn_app_with(RecordingCi {
        pause_first: Some(pause.clone()),
        ..Default::default()
    })
    .await;
    let owner = common::register_user(
        &app.base,
        "ordered_owner",
        "ordered_owner@example.com",
        PASSWORD,
    )
    .await;
    app.send(
        reqwest::Method::POST,
        "/repos",
        &owner,
        json!({"name": "ordered", "auto_init": true, "is_private": true}),
    )
    .await;

    let bare = app.dir.path().join("repos/ordered_owner/ordered.git");
    let checkout = app.dir.path().join("checkout");
    let gateway = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    gateway
        .run(
            &["clone", bare.to_str().unwrap(), checkout.to_str().unwrap()],
            None,
        )
        .unwrap()
        .ensure_success()
        .unwrap();
    let git = |args: &[&str]| {
        let output = gateway.run(args, Some(&checkout)).unwrap();
        output.ensure_success().unwrap();
        output.stdout_str().trim().to_string()
    };
    let commit = |message: &str| {
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            message,
        ]);
    };
    git(&["checkout", "-qb", "review"]);
    std::fs::write(checkout.join("review.md"), "initial change\n").unwrap();
    commit("start the review");
    // Seed the branch before opening the PR, without scheduling a hook.
    git(&["push", "origin", "review"]);
    let pr = app
        .send(
            reqwest::Method::POST,
            "/repos/ordered_owner/ordered/pulls",
            &owner,
            json!({"title":"Review changes", "base":"main", "head":"review"}),
        )
        .await;
    let number = pr["number"].as_i64().unwrap();

    std::fs::write(checkout.join("review.md"), "first push\n").unwrap();
    commit("advance the review");
    let first = git(&["rev-parse", "HEAD"]);
    let url = format!("{}/git/ordered_owner/ordered", app.base);
    let header = format!("Authorization: Bearer {owner}");
    tokio::task::spawn_blocking(move || {
        rg_git::cli_gateway::global_gateway()
            .as_ref()
            .unwrap()
            .run_with_env(
                &["push", &url, "review"],
                Some(&checkout),
                &[
                    ("GIT_CONFIG_COUNT", "1"),
                    ("GIT_CONFIG_KEY_0", "http.extraHeader"),
                    ("GIT_CONFIG_VALUE_0", &header),
                ],
            )
            .unwrap()
            .ensure_success()
            .unwrap();
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), pause.entered.notified())
        .await
        .expect("CI did not receive the first push");

    // The write itself should complete while the older hook is inside CI.
    let second = tokio::time::timeout(
        Duration::from_secs(3),
        app.send(
            reqwest::Method::POST,
            "/repos/ordered_owner/ordered/contents/second.md",
            &owner,
            json!({"branch":"review", "message":"later REST write", "content":"second\n"}),
        ),
    )
    .await
    .expect("the hook blocked a ref write");
    let second = second["commit_sha"].as_str().unwrap();
    assert_ne!(first, second);
    assert_eq!(
        rg_git::ops::try_rev_parse(&bare, "refs/heads/review")
            .unwrap()
            .as_deref(),
        Some(second),
    );

    assert!(
        tokio::time::timeout(Duration::from_millis(250), app.next_call_after(1))
            .await
            .is_err(),
        "the newer hook passed the one already running"
    );
    let pull_head = format!("refs/pull/{number}/head");
    assert_eq!(
        rg_git::ops::try_rev_parse(&bare, &pull_head)
            .unwrap()
            .as_deref(),
        Some(first.as_str())
    );

    pause.release.notify_one();
    assert_eq!(app.next_call_after(1).await.commit_sha, second);
    assert_eq!(
        rg_git::ops::try_rev_parse(&bare, &pull_head)
            .unwrap()
            .as_deref(),
        Some(second)
    );
    let pr: Value = app
        .client
        .get(app.url(&format!("/repos/ordered_owner/ordered/pulls/{number}")))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pr["head_sha"], second);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_mirror_and_smtp_do_not_block_ci_or_ordered_push_events() {
    // Leave both local endpoints unresponsive until the later push reaches CI.
    let smtp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mirror = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app = spawn_app_with_smtp(
        RecordingCi::default(),
        Some(rg_core::email::SmtpConfig::new(
            "127.0.0.1",
            smtp.local_addr().unwrap().port(),
            "test",
            "",
            "ci@example.test",
        )),
    )
    .await;
    let owner = common::register_user(
        &app.base,
        "mirror_owner",
        "mirror_owner@example.com",
        PASSWORD,
    )
    .await;
    let repo = app
        .send(
            reqwest::Method::POST,
            "/repos",
            &owner,
            json!({"name": "wired", "auto_init": true, "is_private": true}),
        )
        .await;
    let repo_id = repo["id"].as_i64().unwrap();
    app.send(
        reqwest::Method::POST,
        "/repos/mirror_owner/wired/push-mirror",
        &owner,
        json!({"url": format!("http://{}/target.git", mirror.local_addr().unwrap())}),
    )
    .await;

    let commit = |file: &'static str| {
        let app = &app;
        let owner = &owner;
        async move {
            let response = app
                .send(
                    reqwest::Method::POST,
                    &format!("/repos/mirror_owner/wired/contents/{file}"),
                    owner,
                    json!({"branch":"main", "message":file, "content":"content\n"}),
                )
                .await;
            response["commit_sha"].as_str().unwrap().to_string()
        }
    };

    let first = commit("first.md").await;
    let deadline = Duration::from_secs(5);
    let (mut upstream, _) = tokio::time::timeout(deadline, mirror.accept())
        .await
        .expect("SMTP blocked the first push hook")
        .unwrap();
    assert_eq!(app.next_call_after(0).await.commit_sha, first);

    let second = commit("second.md").await;
    assert_eq!(app.next_call_after(1).await.commit_sha, second);
    let events = tokio::time::timeout(deadline, async {
        loop {
            let events = rg_db::ops::repo_event_ops::list_after(
                &app.db,
                repo_id,
                0,
                &["push".to_string()],
                10,
            )
            .await
            .unwrap();
            if events.len() >= 2 {
                break events;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the remote mirror blocked the next push event");
    assert_eq!(events.len(), 2);
    for (event, sha) in events.iter().zip([&first, &second]) {
        let payload: Value = serde_json::from_str(event.payload.as_deref().unwrap()).unwrap();
        assert_eq!(payload["data"]["after"].as_str(), Some(sha.as_str()));
    }

    // The test router has no worker, so we can inspect the durable email jobs
    // while the remote mirror is still waiting.
    let queued = rg_db::ops::background_job_ops::list_pending_due(&app.db, 10)
        .await
        .unwrap();
    assert_eq!(queued.len(), 2);
    for (job, sha) in queued.iter().zip([&first, &second]) {
        assert_eq!(job.task_type, "ci.triggered_email");
        let payload: Value = serde_json::from_str(&job.payload).unwrap();
        assert_eq!(payload["repo_id"].as_i64(), Some(repo_id));
        assert!(payload["body"].as_str().unwrap().contains(sha));
    }

    upstream
        .write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    drop(upstream);
    let failed = tokio::time::timeout(deadline, async {
        loop {
            let mirror = rg_core::mirror::push_service::get_push_mirror(&app.db, repo_id)
                .await
                .unwrap()
                .unwrap();
            if mirror.status == "error" {
                break mirror;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the mirror failure was not recorded");

    let paused = rg_core::mirror::push_service::set_status(&app.db, repo_id, "paused")
        .await
        .unwrap();
    rg_db::ops::push_mirror_ops::record_result(&app.db, &failed, None)
        .await
        .unwrap();
    assert_eq!(
        rg_core::mirror::push_service::get_push_mirror(&app.db, repo_id)
            .await
            .unwrap()
            .unwrap(),
        paused,
        "a completion based on the previous configuration must preserve the pause"
    );
}

struct App {
    base: String,
    client: Client,
    engine: RecordingCi,
    db: rg_db::DatabaseConnection,
    dir: tempfile::TempDir,
}

async fn spawn_app_with(engine: RecordingCi) -> App {
    spawn_app_with_smtp(engine, None).await
}

async fn spawn_app_with_smtp(
    engine: RecordingCi,
    smtp_config: Option<rg_core::email::SmtpConfig>,
) -> App {
    let (db, dir) = common::setup_test_db().await;
    let repo_root = dir.path().join("repos");
    std::fs::create_dir_all(&repo_root).ok();
    let mut state = common::build_test_app_state(db.clone(), repo_root);
    state.ci_engine = Arc::new(engine.clone());
    state.smtp_config = smtp_config;
    let app = rg_http::create_router_for_test(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    App {
        base,
        client: Client::new(),
        engine,
        db,
        dir,
    }
}

impl App {
    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base)
    }

    async fn send(&self, method: reqwest::Method, path: &str, auth: &str, body: Value) -> Value {
        let response = self
            .client
            .request(method, self.url(path))
            .bearer_auth(auth)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        assert!(status.is_success(), "{path}: {status} {body}");
        body
    }

    /// Wait for the background post-push hook to reach the engine.
    async fn next_call_after(&self, already: usize) -> Call {
        for _ in 0..100 {
            let calls = self.engine.calls();
            if calls.len() > already {
                return calls[already].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!(
            "post-push hook never reached the CI engine (calls: {:?})",
            self.engine.calls()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_commit_reaches_ci_with_the_pusher_as_the_subject() {
    let app = spawn_app_with(RecordingCi::default()).await;
    let _keep = &app.dir; // keep the bare repositories alive for the whole test

    // The first account is the administrator; it owns the repository.
    let owner =
        common::register_user(&app.base, "push_owner", "push_owner@example.com", PASSWORD).await;
    let me: Value = app
        .client
        .get(app.url("/users/me"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let owner_id = me["id"].as_i64().expect("owner id");

    app.send(
        reqwest::Method::POST,
        "/repos",
        &owner,
        json!({ "name": "wired", "auto_init": true, "is_private": true }),
    )
    .await;
    let repo_id = rg_db::ops::repo_ops::find_by_owner_and_name(&app.db, owner_id, "wired")
        .await
        .unwrap()
        .expect("repository row")
        .id;

    // An agent of that owner, with a repo-scoped token and write access.
    let agent: Value = app
        .send(
            reqwest::Method::POST,
            "/agents",
            &owner,
            json!({ "name": "pusher" }),
        )
        .await;
    let agent_name = agent["username"].as_str().unwrap().to_string();
    let agent_id = agent["id"].as_i64().unwrap();
    let token: Value = app
        .send(
            reqwest::Method::POST,
            &format!("/agents/{agent_name}/tokens"),
            &owner,
            json!({ "name": "push" }),
        )
        .await;
    let agent_token = token["token"].as_str().unwrap().to_string();
    app.send(
        reqwest::Method::POST,
        "/repos/push_owner/wired/collaborators",
        &owner,
        json!({ "username": agent_name, "permission": "write" }),
    )
    .await;

    // The agent commits a file: the identical post-push hook a git push runs.
    let before = app.engine.calls().len();
    app.send(
        reqwest::Method::POST,
        "/repos/push_owner/wired/contents/.ironforge-ci.yml",
        &agent_token,
        json!({
            "branch": "main",
            "message": "ci",
            "content": "stages: [build]\nbuild:\n  stage: build\n  script: [echo ok]\n",
        }),
    )
    .await;
    let agent_call = app.next_call_after(before).await;
    assert_eq!(agent_call.trigger_type, "push");
    assert_eq!(
        agent_call.triggered_by,
        Some(agent_id),
        "the agent's push must reach CI with the agent as the subject"
    );
    assert_eq!(agent_call.repo_id, repo_id);

    // The owner committing in the same way reaches CI as the person.
    let before = app.engine.calls().len();
    app.send(
        reqwest::Method::POST,
        "/repos/push_owner/wired/contents/owner-note.md",
        &owner,
        json!({ "branch": "main", "message": "note", "content": "hi\n" }),
    )
    .await;
    let owner_call = app.next_call_after(before).await;
    assert_eq!(owner_call.trigger_type, "push");
    assert_eq!(owner_call.triggered_by, Some(owner_id));
    assert_eq!(owner_call.repo_id, repo_id);
}
