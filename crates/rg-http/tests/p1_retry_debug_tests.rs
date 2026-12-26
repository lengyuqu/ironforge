//! Runner negotiation happens for each poll so neither an old binary nor
//! an operator-supplied label can consume a diagnostic attempt.

mod common;

use reqwest::StatusCode;
use rg_db::ops::{pipeline_ops, runner_ops};
use rg_db::DatabaseConnection;
use serde_json::{json, Value};

async fn pending_job(db: &DatabaseConnection, repo_id: i64) -> (i64, i64) {
    let run = pipeline_ops::create_pipeline(
        db,
        repo_id,
        &"a".repeat(40),
        "refs/heads/main",
        "manual",
        None,
    )
    .await
    .unwrap();
    let stage = pipeline_ops::create_stage(db, run.id, "test", 0)
        .await
        .unwrap();
    let job = pipeline_ops::create_job(
        db, stage.id, "verify", "exit 7", None, None, None, None, None, false, None, None, None,
        None,
    )
    .await
    .unwrap();
    (run.id, job.id)
}

async fn record_debug(db: &DatabaseConnection, run: i64) {
    pipeline_ops::set_pipeline_attempt_metadata(
        db,
        run,
        "[]",
        r#"{"kind":"pipeline_retry","debug":true}"#,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn old_runner_skips_debug_and_modern_runner_claims_the_same_job() {
    let (base, db) = common::spawn_test_app_with_db().await;
    let (owner, _) = common::register_full(&base, "debug-owner", "debug-owner@example.test").await;
    let client = reqwest::Client::new();
    let repo = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(owner)
        .json(&json!({"name": "debug-runs"}))
        .send()
        .await
        .unwrap();
    assert_eq!(repo.status(), StatusCode::CREATED);
    let repo_id = repo.json::<Value>().await.unwrap()["id"].as_i64().unwrap();
    let legacy = runner_ops::register_runner(
        &db,
        "legacy-runner",
        r#"["linux","debug_v1"]"#,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let modern =
        runner_ops::register_runner(&db, "modern-runner", r#"["linux"]"#, None, None, None)
            .await
            .unwrap();
    let (debug_run, debug_job) = pending_job(&db, repo_id).await;
    let (_, ordinary_job) = pending_job(&db, repo_id).await;

    // Simulate a legacy poll paused between candidate selection and assignment.
    let (_, stale) = pipeline_ops::find_pending_runner_job(&db, &[], false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stale.id, debug_run);
    record_debug(&db, debug_run).await;
    assert!(
        !pipeline_ops::assign_runner_job(&db, debug_job, legacy.runner.id, &stale)
            .await
            .unwrap()
    );

    let legacy_poll = format!(
        "{base}/api/v1/runners/{}/jobs/poll?timeout=1",
        legacy.runner.id
    );
    let ordinary = client
        .get(&legacy_poll)
        .bearer_auth(&legacy.token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(ordinary["job_id"], ordinary_job);
    assert_eq!(ordinary["debug"], false);
    assert_eq!(
        client
            .get(&legacy_poll)
            .bearer_auth(legacy.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        pipeline_ops::get_job(&db, debug_job)
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending",
    );
    let assigned = client
        .get(format!(
            "{base}/api/v1/runners/{}/jobs/poll?timeout=1&debug_v1=true",
            modern.runner.id
        ))
        .bearer_auth(modern.token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(assigned["job_id"], debug_job);
    assert_eq!(assigned["debug"], true);
}
