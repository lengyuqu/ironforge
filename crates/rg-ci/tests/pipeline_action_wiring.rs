//! T34 acceptance through the real entry point: `trigger_pipeline` must expand
//! composite Actions before the job rows are written, and must surface the
//! `actions-v1` rejection instead of falling back to "no CI config found".
//!
//! No network: the remote Action is served from the cache directory the
//! production code uses (`<repo parent>/.ironforge/actions`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use rg_ci::{trigger_pipeline, TriggerPipelineParams};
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

async fn create_repo_row(db: &rg_db::DatabaseConnection, root: &Path) -> i64 {
    let user = rg_db::ops::user_ops::create_user(
        db,
        "t34-owner",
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
            name: Set(format!(
                "t34-{}",
                root.file_name().unwrap().to_string_lossy()
            )),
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
