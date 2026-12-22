//! A dispatched workflow records its stable id on the pipeline row, and a
//! workflow-preserving retry carries that id to the new run.

use std::path::{Path, PathBuf};

use rg_ci::{dispatch_workflow, trigger_pipeline_with_workflow, TriggerPipelineParams};
use rg_core::ci::DispatchWorkflowParams;
use rg_db::ops::pipeline_ops;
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

fn seed_repository(root: &Path) -> (PathBuf, String) {
    let worktree = root.join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "-q", "-b", "main"]);
    git(&worktree, &["config", "user.email", "ci@example.invalid"]);
    git(&worktree, &["config", "user.name", "IronForge CI"]);
    let workflows = worktree.join(".gitea/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(
        workflows.join("release.yml"),
        "name: Release\non:\n  workflow_dispatch:\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo deploy\n",
    )
    .unwrap();
    std::fs::write(
        workflows.join("build.yml"),
        "name: Build\non: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo build\n",
    )
    .unwrap();
    git(&worktree, &["add", "-A"]);
    git(&worktree, &["commit", "-qm", "ci"]);
    let sha = git(&worktree, &["rev-parse", "HEAD"]);
    let owner = root.join("owner");
    std::fs::create_dir_all(&owner).unwrap();
    let bare = owner.join("ci.git");
    let gateway = rg_git::cli_gateway::GitCommandGateway::new().expect("git gateway");
    let status = gateway
        .run(
            &[
                "clone",
                "--bare",
                "-q",
                &worktree.to_string_lossy(),
                &bare.to_string_lossy(),
            ],
            None,
        )
        .expect("git is installed");
    assert!(status.success());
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
    let user = rg_db::ops::user_ops::create_user(
        db,
        &format!("owner-{name}"),
        &format!("owner-{name}@example.invalid"),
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

#[tokio::test]
async fn dispatch_records_stable_workflow_id_and_retry_preserves_it() {
    let temp = tempfile::tempdir().unwrap();
    let (bare, sha) = seed_repository(temp.path());
    let db = database(temp.path()).await;
    let repo_id = create_repo_row(&db, "ci").await;

    let pipeline_id = dispatch_workflow(DispatchWorkflowParams {
        db: &db,
        repo_path: &bare,
        repo_id,
        workflow_id: ".gitea/workflows/release.yml",
        commit_sha: &sha,
        ref_name: "refs/heads/main",
        inputs: Default::default(),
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
    let pipeline = pipeline_ops::get_pipeline(&db, pipeline_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pipeline.workflow_id.as_deref(),
        Some(".gitea/workflows/release.yml")
    );

    // Whole-pipeline retry uses the workflow-preserving trigger.
    let retried_id = trigger_pipeline_with_workflow(
        TriggerPipelineParams {
            db: &db,
            repo_path: &bare,
            repo_id,
            commit_sha: &pipeline.commit_sha,
            ref_name: &pipeline.ref_name,
            trigger_type: &pipeline.trigger_type,
            triggered_by: None,
            docker_enabled: false,
            external_runners: true,
            allow_host_execution: false,
            jwt_secret: Some("test-secret"),
            external_url: None,
        },
        pipeline.workflow_id.as_deref(),
    )
    .await
    .unwrap();
    let retried = pipeline_ops::get_pipeline(&db, retried_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retried.workflow_id.as_deref(),
        Some(".gitea/workflows/release.yml")
    );

    // A push matching exactly one workflow file records that stable id.
    let pushed_id = trigger_pipeline_with_workflow(
        TriggerPipelineParams {
            db: &db,
            repo_path: &bare,
            repo_id,
            commit_sha: &sha,
            ref_name: "refs/heads/main",
            trigger_type: "push",
            triggered_by: None,
            docker_enabled: false,
            external_runners: true,
            allow_host_execution: false,
            jwt_secret: Some("test-secret"),
            external_url: None,
        },
        None,
    )
    .await
    .unwrap();
    let pushed = pipeline_ops::get_pipeline(&db, pushed_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pushed.workflow_id.as_deref(),
        Some(".gitea/workflows/build.yml")
    );
}
