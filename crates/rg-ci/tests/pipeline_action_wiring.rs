//! T34 acceptance through the real entry point: `trigger_pipeline` must expand
//! composite Actions before the job rows are written, and must surface the
//! `actions-v1` rejection instead of falling back to "no CI config found".
//!
//! No network: the remote Action is served from the cache directory the
//! production code uses (`<repo parent>/.ironforge/actions`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rg_ci::{trigger_pipeline, TriggerPipelineParams};
use rg_core::error::CoreError;
use rg_db::ops::pipeline_ops as pipelines;
use rg_db::sea_orm::{NotSet, Set};

fn git(dir: &Path, args: &[&str]) -> String {
    // Through the gateway: `test_no_raw_git_command_in_crates` guards the whole
    // workspace, tests included, so fixtures spawn git the same way production
    // does.
    let gateway = rg_git::cli_gateway::GitCommandGateway::new().expect("git gateway");
    let output = gateway.run(args, Some(dir)).expect("git is installed");
    assert!(
        output.success(),
        "git {args:?} failed: {}",
        output.stderr_str()
    );
    output.stdout_str().trim().to_string()
}

/// A bare repository with one commit, laid out like the server's data
/// directory (`<root>/owner/<name>.git`). Returns (bare path, sha).
fn seed_repository(root: &Path, files: &[(&str, &str)]) -> (PathBuf, String) {
    let worktree = root.join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "-q", "-b", "main"]);
    git(&worktree, &["config", "user.email", "ci@example.invalid"]);
    git(&worktree, &["config", "user.name", "IronForge CI"]);
    for (relative, contents) in files {
        let path = worktree.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    git(&worktree, &["add", "-A"]);
    git(&worktree, &["commit", "-qm", "ci"]);
    let sha = git(&worktree, &["rev-parse", "HEAD"]);

    let owner = root.join("owner");
    std::fs::create_dir_all(&owner).unwrap();
    let bare = owner.join("ci.git");
    let gateway = rg_git::cli_gateway::GitCommandGateway::new().expect("git gateway");
    let worktree_arg = worktree.to_string_lossy().to_string();
    let bare_arg = bare.to_string_lossy().to_string();
    let status = gateway
        .run(&["clone", "--bare", "-q", &worktree_arg, &bare_arg], None)
        .expect("git is installed");
    assert!(status.success(), "bare clone failed");
    (bare, sha)
}

/// Prime the cache entry for `owner/repo@ref` exactly where the production
/// reader looks for it: next to the bare repository directory.
fn prime_remote_action(bare: &Path, owner: &str, name: &str, git_ref: &str, manifest: &str) {
    let dir = bare
        .parent()
        .unwrap()
        .join(".ironforge/actions")
        .join(owner)
        .join(name)
        .join(git_ref);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("action.yml"), manifest).unwrap();
}

async fn database(root: &Path) -> rg_db::DatabaseConnection {
    let db = rg_db::connect(&format!(
        "sqlite://{}?mode=rwc",
        root.join("ci.db").display()
    ))
    .await
    .unwrap();
    rg_db::run_migrations(&db).await.unwrap();
    db
}

async fn create_repo_row(db: &rg_db::DatabaseConnection, _root: &Path) -> i64 {
    let user = rg_db::ops::user_ops::create_user(
        db,
        "owner",
        "t34@example.invalid",
        "unused",
        "T34 Owner",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = rg_db::ops::repo_ops::create(
        db,
        rg_db::entities::repository::ActiveModel {
            id: NotSet,
            owner_id: Set(user.id),
            name: Set("ci".into()),
            description: Set(None),
            is_private: Set(true),
            default_branch: Set("main".into()),
            fork_id: Set(None),
            stars_count: Set(0),
            forks_count: Set(0),
            org_id: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            deleted_at: Set(None),
            origin_repo_id: Set(None),
            is_template: Set(false),

            ..Default::default()
        },
    )
    .await
    .unwrap();
    repo.id
}

async fn trigger(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    repo_path: &Path,
    sha: &str,
) -> anyhow::Result<i64> {
    trigger_pipeline(TriggerPipelineParams {
        db,
        repo_path,
        repo_id,
        commit_sha: sha,
        ref_name: "refs/heads/main",
        trigger_type: "push",
        triggered_by: None,
        docker_enabled: false,
        external_runners: true,
        allow_host_execution: true,
        jwt_secret: Some("secret"),
        external_url: None,
    })
    .await
}

#[tokio::test]
async fn native_pipeline_without_stages_runs_the_default_job() {
    let root = tempfile::tempdir().unwrap();
    let (repo, sha) = seed_repository(
        root.path(),
        &[(
            ".ironforge-ci.yml",
            "build:\n  script: [echo default-stage-ran]\n",
        )],
    );
    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;
    let id = trigger_pipeline(TriggerPipelineParams {
        db: &db,
        repo_path: &repo,
        repo_id,
        commit_sha: &sha,
        ref_name: "refs/heads/main",
        trigger_type: "push",
        triggered_by: None,
        docker_enabled: false,
        external_runners: false,
        allow_host_execution: true,
        jwt_secret: None,
        external_url: None,
    })
    .await
    .unwrap();
    let stages = pipelines::list_stages_by_pipeline(&db, id).await.unwrap();
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0].name, "default");

    let job = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let pipeline = pipelines::get_pipeline(&db, id).await.unwrap().unwrap();
            if pipeline.finished_at.is_some() {
                assert_eq!(pipeline.status, "success");
                break pipelines::list_jobs_by_pipeline(&db, id)
                    .await
                    .unwrap()
                    .remove(0);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("embedded runner never finished");
    assert_eq!(job.status, "success");
    assert!(job.log.unwrap().contains("default-stage-ran"));
}

#[tokio::test]
async fn invalid_stage_layout_cannot_create_a_green_empty_pipeline() {
    let db_root = tempfile::tempdir().unwrap();
    let db = database(db_root.path()).await;
    let repo_id = create_repo_row(&db, db_root.path()).await;
    for (config, message) in [
        ("stages: [test]\n", "declares no jobs"),
        (
            "stages: [test]\nbuild:\n  stage: missing\n  script: [echo build]\n",
            "references undeclared stage",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (repo, sha) = seed_repository(root.path(), &[(".ironforge-ci.yml", config)]);
        let error = trigger(&db, repo_id, &repo, &sha).await.unwrap_err();
        assert!(error.to_string().contains(message), "{error:#}");
        assert!(pipelines::list_by_repo_and_commit(&db, repo_id, &sha, 10)
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn gitea_push_with_a_null_filter_creates_a_pipeline_in_dependency_order() {
    let root = tempfile::tempdir().unwrap();
    let (repo, sha) = seed_repository(
        root.path(),
        &[
            (
                ".gitea/workflows/ci.yml",
                r#"on:
  push:
  pull_request:
jobs:
  build:
    steps: [{run: echo build}]
  inspect:
    needs: build
    steps: [{run: echo inspect}]
  verify:
    needs: [build, inspect]
    steps: [{run: echo verify}]
"#,
            ),
            (
                ".gitea/workflows/only-pr.yml",
                "on:\n  pull_request:\njobs:\n  inspect:\n    needs: missing\n",
            ),
        ],
    );
    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;
    let id = trigger(&db, repo_id, &repo, &sha).await.unwrap();
    let stages = pipelines::list_stages_by_pipeline(&db, id).await.unwrap();
    assert_eq!(stages.len(), 3);

    let jobs = pipelines::list_jobs_by_pipeline(&db, id).await.unwrap();
    assert_eq!(jobs.len(), 3);
    for (stage, name) in stages.iter().zip(["ci/build", "ci/inspect", "ci/verify"]) {
        let job = jobs.iter().find(|job| job.name == name).unwrap();
        assert_eq!(job.stage_id, stage.id, "job {name}");
    }
    let next = pipelines::find_pending_job(&db).await.unwrap().unwrap();
    assert_eq!(next.name, "ci/build");
}

#[tokio::test]
async fn invalid_gitea_needs_cannot_create_a_pipeline_or_queue_jobs() {
    let valid_shared_job = "  build:\n    steps: [{run: echo build}]\n";
    let db_root = tempfile::tempdir().unwrap();
    let db = database(db_root.path()).await;
    let repo_id = create_repo_row(&db, db_root.path()).await;
    for (jobs, shared, expected) in [
        (
            "  verify:\n    needs: missing\n    steps: [{run: echo verify}]\n",
            valid_shared_job,
            "job 'verify' has unknown needs dependency 'missing'",
        ),
        (
            "  verify:\n    needs: [verify]\n    steps: [{run: echo verify}]\n",
            valid_shared_job,
            "job 'verify' cannot depend on itself",
        ),
        (
            r#"  build:
    needs: verify
    steps: [{run: echo build}]
  verify:
    needs: build
    steps: [{run: echo verify}]
"#,
            valid_shared_job,
            "cyclic needs dependencies block jobs: build, verify",
        ),
        (
            "  shared:\n    uses: ./.gitea/workflows/shared.yml\n",
            "  child:\n    needs: missing\n    steps: [{run: echo child}]\n",
            "reusable workflow 'shared.yml' called by job 'shared': job 'child' has unknown needs dependency 'missing'",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (repo, sha) = seed_repository(
            root.path(),
            &[
                (".gitea/workflows/ci.yml", &format!("on: push\njobs:\n{jobs}")),
                (
                    ".gitea/workflows/shared.yml",
                    &format!("on: workflow_call\njobs:\n{shared}"),
                ),
                (".ironforge-ci.yml", "native:\n  script: [echo native]\n"),
            ],
        );
        let error = trigger(&db, repo_id, &repo, &sha).await.unwrap_err();
        let Some(CoreError::InvalidInput(message)) = error.downcast_ref::<CoreError>() else {
            panic!("expected a CI configuration error, got {error:#}");
        };
        assert!(message.contains(".gitea/workflows/ci.yml"), "{message}");
        assert!(message.contains(expected), "{message}");
        assert!(pipelines::list_by_repo_and_commit(&db, repo_id, &sha, 10)
            .await
            .unwrap()
            .is_empty());
        assert!(pipelines::find_pending_job(&db).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn http_pipeline_trigger_reports_invalid_gitea_needs_as_a_bad_request() {
    let root = tempfile::tempdir().unwrap();
    let (_, sha) = seed_repository(
        root.path(),
        &[(
            ".gitea/workflows/ci.yml",
            "on: [push, manual]\njobs:\n  verify:\n    needs: missing\n    steps: [{run: echo verify}]\n",
        )],
    );
    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;
    let (base, token) = api(&db, root.path(), true).await;
    let response = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos/owner/ci/pipelines"))
        .bearer_auth(token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "BAD_REQUEST");
    assert_eq!(
        body["error"]["message"],
        "invalid workflow .gitea/workflows/ci.yml: job 'verify' has unknown needs dependency 'missing'"
    );
    assert!(pipelines::list_by_repo_and_commit(&db, repo_id, &sha, 10)
        .await
        .unwrap()
        .is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn embedded_cancel_stops_the_running_process_tree_and_preserves_a_reopened_pipeline() {
    let root = tempfile::tempdir().unwrap();
    let marker_dir = serde_json::to_string(&root.path().to_str().unwrap()).unwrap();
    let config = format!(
        r#"stages: [build, later]
build:
  stage: build
  script:
    - sh -c 'touch "$MARKER_DIR/started"; sleep 3; touch "$MARKER_DIR/late"'
    - touch "$MARKER_DIR/continued"
  variables:
    MARKER_DIR: {marker_dir}
later:
  stage: later
  script:
    - echo later
"#
    );
    let (repo, sha) = seed_repository(root.path(), &[(".ironforge-ci.yml", &config)]);
    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;
    let id = trigger_pipeline(TriggerPipelineParams {
        db: &db,
        repo_path: &repo,
        repo_id,
        commit_sha: &sha,
        ref_name: "refs/heads/main",
        trigger_type: "push",
        triggered_by: None,
        docker_enabled: false,
        external_runners: false,
        allow_host_execution: true,
        jwt_secret: None,
        external_url: None,
    })
    .await
    .unwrap();

    let started = root.path().join("started");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("real job script never started");
    assert!(pipelines::cancel_pipeline_chain(&db, id).await.unwrap());
    let jobs = pipelines::list_jobs_by_pipeline(&db, id).await.unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|job| job.status == "canceled"));

    // Reopen while the worker can still be waiting for its process. The
    // worker from the canceled run must neither finish nor claim these jobs.
    let job = jobs.iter().find(|job| job.name == "build").unwrap();
    pipelines::rerun_failed_job(&db, job.id).await.unwrap();
    let workspace = root
        .path()
        .join("_ci_workspaces")
        .join(repo_id.to_string())
        .join(id.to_string());
    tokio::time::timeout(Duration::from_secs(2), async {
        while workspace.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("canceled runner did not exit and release its workspace");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!root.path().join("late").exists(), "child command survived");
    assert!(!root.path().join("continued").exists(), "script continued");
    let pipeline = pipelines::get_pipeline(&db, id).await.unwrap().unwrap();
    assert_eq!(pipeline.status, "pending");
    assert!(pipelines::list_stages_by_pipeline(&db, id)
        .await
        .unwrap()
        .into_iter()
        .all(|stage| stage.status == "pending"));
    assert!(pipelines::list_jobs_by_pipeline(&db, id)
        .await
        .unwrap()
        .into_iter()
        .all(|job| job.status == "pending"));
}

async fn api(
    db: &rg_db::DatabaseConnection,
    root: &Path,
    external_runners: bool,
) -> (String, String) {
    use rg_core::blob_storage::LocalBlobStorage;
    use rg_core::package_registry::oci::OciStorage;
    let jwt_secret = Arc::new("ci-http-integration-fixture-secret".to_owned());
    let rate_limiter = rg_http::rate_limit::RateLimiter::new(10000, 60);
    let blob_storage = Arc::new(LocalBlobStorage::new(root));
    let app = rg_http::create_router_for_test(rg_http::AppState {
        db: db.clone(),
        repo_root: Arc::new(root.to_path_buf()),
        jwt_secret: jwt_secret.clone(),
        docker_enabled: false,
        external_runners,
        allow_host_execution: true,
        rate_limiter,
        notification_hub: rg_http::ws::NotificationHub::new(),
        smtp_config: None,
        blob_storage: blob_storage.clone(),
        oci_storage: Arc::new(OciStorage::from_backend(blob_storage, root.join("oci"))),
        log_write_queue: rg_core::ci::log_write_queue::LogWriteQueue::spawn(db.clone()),
        external_url: None,
        job_timeout_secs: 30,
        ci_engine: Arc::new(rg_ci::CiEngine),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let owner = rg_db::ops::user_ops::find_by_username(db, "owner")
        .await
        .unwrap()
        .unwrap();
    let token = rg_core::auth::jwt::generate_token(
        owner.id,
        &owner.username,
        &jwt_secret,
        1,
        owner.token_version,
    )
    .unwrap();
    (base, token)
}

async fn wait_for_pipeline(db: &rg_db::DatabaseConnection, id: i64, expected: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let pipeline = pipelines::get_pipeline(db, id).await.unwrap().unwrap();
            if pipeline.finished_at.is_some() {
                assert_eq!(pipeline.status, expected);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("pipeline {id} did not settle as {expected}"));
}

#[cfg(unix)]
async fn run_external_jobs(base: &str, db: &rg_db::DatabaseConnection, expected: &[&str]) {
    let runner =
        rg_db::ops::runner_ops::register_runner(db, "workflow-test", "[]", None, None, None)
            .await
            .unwrap();
    let url = format!("{base}/api/v1/runners/{}/jobs", runner.runner.id);
    let client = reqwest::Client::new();
    for name in expected {
        let job: serde_json::Value = client
            .get(format!("{url}/poll?timeout=1"))
            .bearer_auth(&runner.token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(job["name"].as_str(), Some(*name));
        let job_url = format!("{url}/{}", job["job_id"].as_i64().unwrap());
        assert_eq!(
            client
                .post(format!("{job_url}/start"))
                .bearer_auth(&runner.token)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let workspace = tempfile::tempdir().unwrap();
        let script = job["script"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let vars = job["variables"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| {
                (
                    key,
                    value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string()),
                )
            });
        let output = tokio::process::Command::new("sh")
            .args(["-c", &script])
            .current_dir(workspace.path())
            .envs(vars)
            .output()
            .await
            .unwrap();
        let mut step_outputs = std::collections::HashMap::new();
        if let Some(steps) = job["steps"].as_array() {
            for (index, step) in steps.iter().enumerate() {
                let Some(id) = step["id"].as_str() else {
                    continue;
                };
                let path = workspace
                    .path()
                    .join(format!(".ironforge-outputs/step-{index}.outputs"));
                let Ok(content) = std::fs::read_to_string(path) else {
                    continue;
                };
                for (key, value) in rg_ci::step_output::parse_github_output(&content).unwrap() {
                    step_outputs.insert(format!("{id}.{key}"), value);
                }
            }
        }
        assert_eq!(
            client
                .post(format!("{job_url}/log"))
                .bearer_auth(&runner.token)
                .body(String::from_utf8(output.stdout).unwrap())
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            client
                .post(format!("{job_url}/finish"))
                .bearer_auth(&runner.token)
                .json(&serde_json::json!({
                    "status": if output.status.success() { "success" } else { "failure" },
                    "exit_code": output.status.code().unwrap(),
                    "outputs": step_outputs,
                }))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn gitea_outputs_are_available_to_step_and_job_conditions_in_both_modes() {
    let workflow = r#"
on: push
jobs:
  measure:
    outputs:
      digest: ${{ steps.read.outputs.digest }}
    steps:
      - id: read
        run: |
          printf '%s\n' 'digest<<END' 'ready = yes' 'second line' END >> "$GITHUB_OUTPUT"
      - if: startsWith(steps.read.outputs.digest, 'ready')
        run: echo step-selected
      - if: steps.read.outputs.digest == 'different'
        run: exit 12
  verify:
    needs: measure
    if: startsWith(needs.measure.outputs.digest, 'ready')
    steps:
      - if: endsWith(needs.measure.outputs.digest, 'second line')
        run: printf 'job-selected %s\n' "${{ needs.measure.outputs.digest }}"
  excluded:
    needs: [verify]
    if: needs.verify.outputs.missing != ''
    steps:
      - run: exit 13
"#;
    for external_runners in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (repo, sha) = seed_repository(root.path(), &[(".gitea/workflows/ci.yml", workflow)]);
        let db = database(root.path()).await;
        let repo_id = create_repo_row(&db, root.path()).await;
        let id = trigger_pipeline(TriggerPipelineParams {
            db: &db,
            repo_path: &repo,
            repo_id,
            commit_sha: &sha,
            ref_name: "refs/heads/main",
            trigger_type: "push",
            triggered_by: None,
            docker_enabled: false,
            external_runners,
            allow_host_execution: true,
            jwt_secret: None,
            external_url: None,
        })
        .await
        .unwrap();
        if external_runners {
            let (base, _) = api(&db, root.path(), true).await;
            run_external_jobs(&base, &db, &["ci/measure", "ci/verify"]).await;
        }
        wait_for_pipeline(&db, id, "success").await;
        let jobs = pipelines::list_jobs_by_pipeline(&db, id).await.unwrap();
        assert_eq!(jobs.len(), 3);
        let measure = jobs.iter().find(|job| job.name == "ci/measure").unwrap();
        assert!(measure
            .log
            .as_deref()
            .unwrap_or_default()
            .contains("step-selected"));
        let verify = jobs.iter().find(|job| job.name == "ci/verify").unwrap();
        assert!(verify
            .log
            .as_deref()
            .unwrap_or_default()
            .contains("job-selected ready = yes\nsecond line"));
        assert_eq!(
            jobs.iter()
                .find(|job| job.name == "ci/excluded")
                .unwrap()
                .status,
            "skipped"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn status_conditions_run_and_settle_in_both_modes() {
    for (external_runners, exit_code) in [(false, 0), (false, 1), (true, 0), (true, 1)] {
        let config = format!(
            r#"stages: [build, cleanup, final]
build:
  stage: build
  script: [exit {exit_code}]
always:
  stage: cleanup
  if: always() && github.ref_name == 'main'
  script: [echo cleanup]
failure:
  stage: cleanup
  if: failure() && !success()
  script: [echo failure]
never:
  stage: final
  if: failure() && github.ref_name == 'somewhere_else'
  script: [exit 13]
"#
        );
        let root = tempfile::tempdir().unwrap();
        let (repo, sha) = seed_repository(root.path(), &[(".ironforge-ci.yml", &config)]);
        let db = database(root.path()).await;
        let repo_id = create_repo_row(&db, root.path()).await;
        let id = trigger_pipeline(TriggerPipelineParams {
            db: &db,
            repo_path: &repo,
            repo_id,
            commit_sha: &sha,
            ref_name: "refs/heads/main",
            trigger_type: "push",
            triggered_by: None,
            docker_enabled: false,
            external_runners,
            allow_host_execution: true,
            jwt_secret: None,
            external_url: None,
        })
        .await
        .unwrap();
        if external_runners {
            let (base, _) = api(&db, root.path(), true).await;
            let mut expected = vec!["build", "always"];
            if exit_code != 0 {
                expected.push("failure");
                // The order of sibling jobs is immaterial.
                let jobs = pipelines::list_jobs_by_pipeline(&db, id).await.unwrap();
                let first_cleanup = jobs
                    .iter()
                    .filter(|job| job.name != "build" && job.name != "never")
                    .min_by_key(|job| job.id)
                    .unwrap();
                if first_cleanup.name == "failure" {
                    expected.swap(1, 2);
                }
            }
            run_external_jobs(&base, &db, &expected).await;
        }
        wait_for_pipeline(&db, id, if exit_code == 0 { "success" } else { "failed" }).await;
        let jobs = pipelines::list_jobs_by_pipeline(&db, id).await.unwrap();
        let status = |name: &str| -> &str {
            jobs.iter()
                .find(|job| job.name == name)
                .unwrap()
                .status
                .as_str()
        };
        assert_eq!(status("always"), "success");
        assert_eq!(
            status("failure"),
            if exit_code == 0 { "skipped" } else { "success" }
        );
        assert_eq!(status("never"), "skipped");
        assert!(pipelines::check_pipeline_stages(&db, id).await.unwrap().0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn failure_condition_sees_a_failed_ancestor_through_a_skipped_dependency() {
    let workflow = r#"
on: push
jobs:
  build:
    steps:
      - run: exit 1
  publish:
    needs: build
    steps:
      - run: echo publishing
  cleanup:
    needs: publish
    if: failure()
    steps:
      - run: echo cleaning
"#;
    let root = tempfile::tempdir().unwrap();
    let (repo, sha) = seed_repository(root.path(), &[(".gitea/workflows/ci.yml", workflow)]);
    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;
    let id = trigger(&db, repo_id, &repo, &sha).await.unwrap();
    let (base, _) = api(&db, root.path(), true).await;
    run_external_jobs(&base, &db, &["ci/build", "ci/cleanup"]).await;
    wait_for_pipeline(&db, id, "failed").await;
    assert!(pipelines::list_jobs_by_pipeline(&db, id)
        .await
        .unwrap()
        .iter()
        .any(|job| job.name == "ci/publish" && job.status == "skipped"));
}

#[cfg(unix)]
#[tokio::test]
async fn retry_uses_the_original_gitea_event_and_single_rerun_resumes_once() {
    let root = tempfile::tempdir().unwrap();
    let marker_dir = serde_json::to_string(root.path().to_str().unwrap()).unwrap();
    let workflow = format!(
        r#"
on: push
jobs:
  test:
    if: github.event_name == 'push'
    env:
      MARKER_DIR: {marker_dir}
    steps:
      - run: |
          printf 'attempt\n' >> "$MARKER_DIR/runs"
          test -f "$MARKER_DIR/ready"
          echo "event=$CI_EVENT"
"#
    );
    let (repo, sha) = seed_repository(root.path(), &[(".gitea/workflows/retry.yml", &workflow)]);
    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;
    let original = trigger_pipeline(TriggerPipelineParams {
        db: &db,
        repo_path: &repo,
        repo_id,
        commit_sha: &sha,
        ref_name: "refs/heads/main",
        trigger_type: "push",
        triggered_by: None,
        docker_enabled: false,
        external_runners: false,
        allow_host_execution: true,
        jwt_secret: None,
        external_url: None,
    })
    .await
    .unwrap();
    wait_for_pipeline(&db, original, "failed").await;
    let old_job = pipelines::list_jobs_by_pipeline(&db, original)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(old_job.status, "failed");
    std::fs::write(root.path().join("ready"), "").unwrap();

    let (base, token) = api(&db, root.path(), false).await;
    let client = reqwest::Client::new();
    let pipeline = format!("{base}/api/v1/repos/owner/ci/pipelines/{original}");
    let rerun = format!("{pipeline}/jobs/{}/rerun", old_job.id);
    let (first, second) = tokio::join!(
        client.post(&rerun).bearer_auth(&token).send(),
        client.post(&rerun).bearer_auth(&token).send(),
    );
    let mut status = [
        first.unwrap().status().as_u16(),
        second.unwrap().status().as_u16(),
    ];
    status.sort_unstable();
    assert_eq!(status, [200, 400]);
    wait_for_pipeline(&db, original, "success").await;
    let repaired = pipelines::get_job(&db, old_job.id).await.unwrap().unwrap();
    assert!(repaired.log.unwrap().contains("event=push"));
    let runs = root.path().join("runs");
    assert_eq!(std::fs::read_to_string(&runs).unwrap().lines().count(), 2);

    let response = client
        .post(format!("{pipeline}/retry"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    let retry = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(retry["original_pipeline_id"].as_i64(), Some(original));
    let new = retry["id"].as_i64().unwrap();
    wait_for_pipeline(&db, new, "success").await;
    let new_run = pipelines::get_pipeline(&db, new).await.unwrap().unwrap();
    assert_eq!(new_run.trigger_type, "push");
    assert_eq!(new_run.commit_sha, sha);
    assert_eq!(std::fs::read_to_string(&runs).unwrap().lines().count(), 3);
}

/// A workflow with a repository-local composite Action and a cached remote
/// composite Action creates a Pipeline whose job script contains both Actions'
/// commands and no `uses:`.
#[tokio::test]
async fn creating_a_pipeline_expands_local_and_cached_remote_composites() {
    let root = tempfile::tempdir().unwrap();
    let (repo, sha) = seed_repository(
        root.path(),
        &[
            (
                ".gitea/actions/greet/action.yml",
                "name: greet\ninputs:\n  who:\n    default: world\nruns:\n  using: composite\n  steps:\n    - run: echo \"hi ${{ inputs.who }}\"\n      shell: bash\n",
            ),
            (
                ".gitea/workflows/ci.yml",
                "on: push\njobs:\n  build:\n    steps:\n      - uses: ./.gitea/actions/greet\n        with:\n          who: pipeline\n      - uses: some-owner/some-composite@v1\n",
            ),
        ],
    );
    prime_remote_action(
        &repo,
        "some-owner",
        "some-composite",
        "v1",
        "name: remote\nruns:\n  using: composite\n  steps:\n    - run: echo remote-composite\n      shell: bash\n",
    );

    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;

    let pipeline_id = trigger(&db, repo_id, &repo, &sha)
        .await
        .expect("pipeline is created");
    let jobs = rg_db::ops::pipeline_ops::list_jobs_by_pipeline(&db, pipeline_id)
        .await
        .unwrap();
    let job = jobs
        .iter()
        .find(|job| job.name == "ci/build")
        .expect("converted job");
    println!("pipeline job script:\n{}", job.script);
    assert!(
        job.script.contains("echo \"hi pipeline\""),
        "{}",
        job.script
    );
    assert!(
        job.script.contains("echo remote-composite"),
        "{}",
        job.script
    );
    assert!(
        !job.script.contains("uses:"),
        "no action step may survive conversion: {}",
        job.script
    );
}

/// A workflow with a Node Action is refused while the Pipeline is created, and
/// the message names the missing capability rather than leaking a server path.
#[tokio::test]
async fn creating_a_pipeline_refuses_a_node_action_with_actions_v1() {
    let root = tempfile::tempdir().unwrap();
    let (repo, sha) = seed_repository(
        root.path(),
        &[(
            ".gitea/workflows/ci.yml",
            "on: push\njobs:\n  build:\n    steps:\n      - uses: actions/setup-node@v4\n",
        )],
    );
    let db = database(root.path()).await;
    let repo_id = create_repo_row(&db, root.path()).await;

    let error = trigger(&db, repo_id, &repo, &sha)
        .await
        .expect_err("a node action must be refused");
    let message = format!("{error:#}");
    println!("node rejection: {message}");
    assert!(message.contains("actions-v1"), "{message}");
    assert!(message.contains("actions/setup-node@v4"), "{message}");
    assert_no_internal_paths(&message);
    assert!(
        !message.contains(&*root.path().display().to_string()),
        "the message must not leak the repository path: {message}"
    );
}

/// Error text is user-facing: no absolute path from the server or the test
/// harness may appear in it.
fn assert_no_internal_paths(message: &str) {
    for marker in [
        "/Users/",
        "/private/",
        "/var/folders/",
        "ironforge-t34",
        ".ironforge/actions",
    ] {
        assert!(
            !message.contains(marker),
            "internal path `{marker}` leaked into a user-facing error: {message}"
        );
    }
}
