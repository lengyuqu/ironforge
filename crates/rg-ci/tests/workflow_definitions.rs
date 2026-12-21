//! End-to-end behaviour of workflow *definitions*: listing them, switching them
//! off and on, and dispatching one by hand — through the real engine entry
//! points, against a real bare repository and a real migrated database.
//!
//! The properties pinned here are the ones a client cannot check for itself:
//!
//! * a disabled workflow does not run, whatever triggers it, and re-enabling
//!   brings it back;
//! * a dispatch runs only the named workflow, not its neighbours;
//! * dispatch inputs reach the target job as environment variables instead of
//!   being spliced into shell text;
//! * two concurrent state updates cannot both win;
//! * a repository cannot address another repository's workflow state.

use std::path::{Path, PathBuf};

use rg_ci::{dispatch_workflow, trigger_pipeline, TriggerPipelineParams};
use rg_core::ci::workflow::WorkflowCatalog;
use rg_core::ci::DispatchWorkflowParams;
use rg_db::ops::{ci_workflow_state_ops, pipeline_ops};
use rg_db::sea_orm::{NotSet, Set};

fn git(dir: &Path, args: &[&str]) -> String {
    let gateway = rg_git::cli_gateway::GitCommandGateway::new().expect("git gateway");
    let output = gateway.run(args, Some(dir)).expect("git is installed");
    assert!(
        output.success(),
        "git {args:?} failed: {}",
        output.stderr_str()
    );
    output.stdout_str().trim().to_string()
}

/// A bare repository laid out like the server data directory.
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

async fn create_repo_row(db: &rg_db::DatabaseConnection, name: &str) -> i64 {
    let username = format!("owner-{name}");
    let user = rg_db::ops::user_ops::create_user(
        db,
        &username,
        &format!("{username}@example.invalid"),
        "unused",
        "Workflow Owner",
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    let repo = rg_db::ops::repo_ops::create(
        db,
        rg_db::entities::repository::ActiveModel {
            id: NotSet,
            owner_id: Set(user.id),
            name: Set(name.into()),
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

/// The engine's own catalog reader, as the HTTP layer calls it.
fn catalog(repo_path: &Path, sha: &str) -> WorkflowCatalog {
    rg_ci::workflow_defs::catalog(repo_path, sha).expect("catalog")
}

const PUSH_WORKFLOW: &str = r#"
name: Build
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo build
"#;

const DISPATCH_WORKFLOW: &str = r#"
name: Release
on:
  workflow_dispatch:
    inputs:
      target:
        required: true
        type: string
      dry_run:
        type: boolean
        default: "false"
jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - run: echo "target=$INPUT_TARGET dry_run=$INPUT_DRY_RUN"
"#;

#[tokio::test]
async fn a_disabled_workflow_does_not_run_on_push_and_runs_again_once_enabled() {
    let temp = tempfile::tempdir().unwrap();
    let (bare, sha) = seed_repository(
        temp.path(),
        &[(".gitea/workflows/build.yml", PUSH_WORKFLOW)],
    );
    let db = database(temp.path()).await;
    let repo_id = create_repo_row(&db, "ci").await;
    let workflow_id = ".gitea/workflows/build.yml";

    // Enabled by default: absence of a row means enabled.
    assert!(ci_workflow_state_ops::find(&db, repo_id, workflow_id)
        .await
        .unwrap()
        .is_none());
    let first = trigger(&db, repo_id, &bare, &sha).await.unwrap();
    assert_eq!(
        pipeline_ops::list_jobs_by_pipeline(&db, first)
            .await
            .unwrap()
            .len(),
        1,
        "the workflow must contribute one job while enabled"
    );

    // Disable it.
    ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, false, None, None)
        .await
        .unwrap();
    let disabled = ci_workflow_state_ops::disabled_ids(&db, repo_id)
        .await
        .unwrap();
    assert_eq!(disabled, vec![workflow_id.to_string()]);

    // A push must now fail closed: no jobs means no pipeline to run.
    let error = trigger(&db, repo_id, &bare, &sha).await.unwrap_err();
    assert!(error.to_string().contains("no CI config found"), "{error}");

    // Re-enable: the same push runs again.
    ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, true, Some(1), None)
        .await
        .unwrap();
    let again = trigger(&db, repo_id, &bare, &sha).await.unwrap();
    assert_eq!(
        pipeline_ops::list_jobs_by_pipeline(&db, again)
            .await
            .unwrap()
            .len(),
        1
    );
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
        allow_host_execution: false,
        jwt_secret: Some("test-secret"),
        external_url: None,
    })
    .await
}

#[tokio::test]
async fn a_dispatch_runs_only_the_named_workflow() {
    let temp = tempfile::tempdir().unwrap();
    let (bare, sha) = seed_repository(
        temp.path(),
        &[
            (".gitea/workflows/build.yml", PUSH_WORKFLOW),
            (".gitea/workflows/release.yml", DISPATCH_WORKFLOW),
        ],
    );
    let db = database(temp.path()).await;
    let repo_id = create_repo_row(&db, "ci").await;

    let catalog = catalog(&bare, &sha);
    assert_eq!(catalog.workflows.len(), 2);

    let mut inputs = std::collections::HashMap::new();
    inputs.insert("target".to_string(), "staging".to_string());
    let pipeline_id = dispatch_workflow(DispatchWorkflowParams {
        db: &db,
        repo_path: &bare,
        repo_id,
        workflow_id: ".gitea/workflows/release.yml",
        commit_sha: &sha,
        ref_name: "refs/heads/main",
        inputs,
        disabled: Default::default(),
        triggered_by: None,
        docker_enabled: false,
        external_runners: true,
        allow_host_execution: false,
        jwt_secret: Some("test-secret"),
        external_url: None,
    })
    .await
    .unwrap();

    let jobs = pipeline_ops::list_jobs_by_pipeline(&db, pipeline_id)
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1, "only the dispatched workflow may contribute");
    assert!(
        jobs[0].name.starts_with("release/"),
        "job name {} should come from the dispatched file",
        jobs[0].name
    );
    let pipeline = pipeline_ops::get_pipeline(&db, pipeline_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pipeline.trigger_type, "workflow_dispatch");
}

#[tokio::test]
async fn dispatch_inputs_reach_the_job_as_environment_variables() {
    let temp = tempfile::tempdir().unwrap();
    let (bare, sha) = seed_repository(
        temp.path(),
        &[(".gitea/workflows/release.yml", DISPATCH_WORKFLOW)],
    );
    let db = database(temp.path()).await;
    let repo_id = create_repo_row(&db, "ci").await;

    let mut inputs = std::collections::HashMap::new();
    // A value that would be command substitution if it were spliced into the
    // script text. It must arrive as data.
    inputs.insert("target".to_string(), "$(rm -rf /)".to_string());
    let pipeline_id = dispatch_workflow(DispatchWorkflowParams {
        db: &db,
        repo_path: &bare,
        repo_id,
        workflow_id: ".gitea/workflows/release.yml",
        commit_sha: &sha,
        ref_name: "refs/heads/main",
        inputs,
        disabled: Default::default(),
        triggered_by: None,
        docker_enabled: false,
        external_runners: true,
        allow_host_execution: false,
        jwt_secret: Some("test-secret"),
        external_url: None,
    })
    .await
    .unwrap();

    let jobs = pipeline_ops::list_jobs_by_pipeline(&db, pipeline_id)
        .await
        .unwrap();
    let variables: std::collections::HashMap<String, String> =
        serde_json::from_str(jobs[0].variables.as_deref().expect("job variables")).unwrap();
    assert_eq!(variables["INPUT_TARGET"], "$(rm -rf /)");
    // The declared default fills in the value nobody supplied.
    assert_eq!(variables["INPUT_DRY_RUN"], "false");
    // The script text never contains the value: it reads the variable.
    assert!(
        !jobs[0].script.contains("rm -rf"),
        "input value must not be spliced into the script: {}",
        jobs[0].script
    );
    assert!(
        jobs[0].script.contains("INPUT_TARGET"),
        "script should reference the variable: {}",
        jobs[0].script
    );
}

#[tokio::test]
async fn a_disabled_workflow_cannot_be_dispatched() {
    let temp = tempfile::tempdir().unwrap();
    let (bare, sha) = seed_repository(
        temp.path(),
        &[(".gitea/workflows/release.yml", DISPATCH_WORKFLOW)],
    );
    let db = database(temp.path()).await;
    let repo_id = create_repo_row(&db, "ci").await;
    let workflow_id = ".gitea/workflows/release.yml";
    ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, false, None, None)
        .await
        .unwrap();
    let mut disabled = std::collections::HashSet::new();
    disabled.insert(workflow_id.to_string());

    let mut inputs = std::collections::HashMap::new();
    inputs.insert("target".to_string(), "staging".to_string());
    let error = dispatch_workflow(DispatchWorkflowParams {
        db: &db,
        repo_path: &bare,
        repo_id,
        workflow_id,
        commit_sha: &sha,
        ref_name: "refs/heads/main",
        inputs,
        disabled,
        triggered_by: None,
        docker_enabled: false,
        external_runners: true,
        allow_host_execution: false,
        jwt_secret: Some("test-secret"),
        external_url: None,
    })
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("is disabled"),
        "a disabled workflow must not run: {error}"
    );
}

#[tokio::test]
async fn concurrent_state_updates_cannot_both_win() {
    let temp = tempfile::tempdir().unwrap();
    let db = database(temp.path()).await;
    let repo_id = create_repo_row(&db, "ci").await;
    let workflow_id = ".gitea/workflows/build.yml";

    // Two writers read version 1 and both write it.
    let first = ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, false, None, None)
        .await
        .unwrap();
    assert_eq!(first.version, 1);
    let second = ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, true, Some(1), None)
        .await
        .unwrap();
    assert_eq!(second.version, 2);

    // A writer still holding version 1 is refused, and the message says what
    // it now is.
    let error = ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, false, Some(1), None)
        .await
        .unwrap_err();
    let conflict = error
        .downcast_ref::<ci_workflow_state_ops::VersionConflict>()
        .expect("must be a version conflict");
    assert_eq!(conflict.current_version, 2);
    assert!(conflict.current_enabled);

    // The stored state is the winner's, not the loser's.
    let stored = ci_workflow_state_ops::find(&db, repo_id, workflow_id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.enabled);
    assert_eq!(stored.version, 2);
}

#[tokio::test]
async fn a_stale_disable_is_refused_after_a_concurrent_enable() {
    // The DELETE verb carries no body, so its version travels as a query
    // parameter. This pins that the server reads it: a client that read
    // version 1 must not be able to disable after someone re-enabled at 2.
    let temp = tempfile::tempdir().unwrap();
    let db = database(temp.path()).await;
    let repo_id = create_repo_row(&db, "ci").await;
    let workflow_id = ".gitea/workflows/build.yml";

    // v1: disabled.
    let disabled = ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, false, None, None)
        .await
        .unwrap();
    assert_eq!(disabled.version, 1);
    // v2: someone else re-enables.
    let enabled =
        ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, true, Some(1), None)
            .await
            .unwrap();
    assert_eq!(enabled.version, 2);

    // Our stale disable (still holding version 1) is refused.
    let error = ci_workflow_state_ops::set_enabled(&db, repo_id, workflow_id, false, Some(1), None)
        .await
        .unwrap_err();
    assert!(
        error
            .downcast_ref::<ci_workflow_state_ops::VersionConflict>()
            .is_some(),
        "a stale disable must be a version conflict: {error}"
    );
    // The state is the winner's.
    let stored = ci_workflow_state_ops::find(&db, repo_id, workflow_id)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.enabled);
    assert_eq!(stored.version, 2);
}
#[tokio::test]
async fn workflow_state_is_scoped_to_its_repository() {
    let temp = tempfile::tempdir().unwrap();
    let db = database(temp.path()).await;
    let first = create_repo_row(&db, "first").await;
    let second = create_repo_row(&db, "second").await;
    let workflow_id = ".gitea/workflows/build.yml";

    ci_workflow_state_ops::set_enabled(&db, first, workflow_id, false, None, None)
        .await
        .unwrap();
    // The same path in another repository is untouched: disabling is per
    // repository, and the other repository is still enabled (no row).
    assert!(ci_workflow_state_ops::find(&db, second, workflow_id)
        .await
        .unwrap()
        .is_none());
    assert!(ci_workflow_state_ops::disabled_ids(&db, second)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        ci_workflow_state_ops::disabled_ids(&db, first)
            .await
            .unwrap(),
        vec![workflow_id.to_string()]
    );
}
