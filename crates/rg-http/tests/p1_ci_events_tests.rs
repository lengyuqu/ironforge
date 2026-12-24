//! P1 C-group server semantics: pipeline user/created filters, attempt
//! snapshots and artifact attribution, pipeline deletion (artifacts + audit +
//! guards), retention expiry preview and terminal pipeline events.

mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::StatusCode;
use rg_db::entities::{artifact, audit_log, ci_cache_entry, pipeline, pipeline_job};
use rg_db::ops::{artifact_ops, pipeline_ops, repo_event_ops};
use sea_orm::{sea_query::Expr, ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{json, Value};

async fn create_repo(base: &str, token: &str, name: &str, private: bool) -> i64 {
    let response = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "is_private": private}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED, "{name}");
    response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn pipeline_user_and_created_filters_apply_before_pagination_and_report_metadata() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner_token, owner_id) =
        register_full(&base, "filter-owner", "filter-owner@example.test").await;
    let (peer_token, peer_id) =
        register_full(&base, "filter-peer", "filter-peer@example.test").await;
    let repo_id = create_repo(&base, &owner_token, "runs", true).await;
    let sha = "a".repeat(40);
    let mk = |triggered_by: Option<i64>, created: &str, status: &str| {
        let db = db.clone();
        let sha = sha.clone();
        let created = created.to_string();
        let status = status.to_string();
        async move {
            let run = pipeline_ops::create_pipeline(
                &db,
                repo_id,
                &sha,
                "refs/heads/main",
                "push",
                triggered_by,
            )
            .await
            .unwrap();
            pipeline::Entity::update_many()
                .filter(pipeline::Column::Id.eq(run.id))
                .col_expr(pipeline::Column::Status, Expr::value(status))
                .col_expr(
                    pipeline::Column::CreatedAt,
                    Expr::value(
                        created
                            .parse::<chrono::DateTime<chrono::Utc>>()
                            .unwrap()
                            .naive_utc(),
                    ),
                )
                .exec(&db)
                .await
                .unwrap();
            run.id
        }
    };
    let p_old = mk(Some(owner_id), "2026-01-01T10:00:00Z", "success").await;
    let p_target = mk(Some(owner_id), "2026-01-02T10:00:00Z", "success").await;
    let p_peer = mk(Some(peer_id), "2026-01-02T11:00:00Z", "failed").await;
    pipeline_ops::set_pipeline_workflow_id(&db, p_target, ".ironforge-ci.yml")
        .await
        .unwrap();

    let url = format!("{base}/api/v1/repos/filter-owner/runs/pipelines");
    let client = reqwest::Client::new();
    let filtered: Value = client
        .get(&url)
        .bearer_auth(&owner_token)
        .query(&[
            ("user", "filter-owner"),
            ("created_after", "2026-01-02T00:00:00Z"),
            ("created_before", "2026-01-03T00:00:00Z"),
            ("status", "success"),
            ("ref", "main"),
            ("commit", sha.as_str()),
            ("workflow", ".ironforge-ci.yml"),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered["pagination"]["total"], 1);
    assert_eq!(filtered["data"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["data"][0]["id"], p_target);
    assert_eq!(filtered["data"][0]["triggered_by_username"], "filter-owner");
    assert_eq!(filtered["data"][0]["attempt"], 1);
    assert_eq!(
        filtered["data"][0]["attempt_source"],
        json!({"kind": "initial"})
    );
    let applied = filtered["applied_filters"].as_array().unwrap();
    for key in [
        "user",
        "created_after",
        "created_before",
        "status",
        "ref",
        "commit",
        "workflow",
    ] {
        assert!(
            applied.iter().any(|item| item == key),
            "missing {key}: {applied:?}"
        );
    }

    // Pagination counts after filters; same user's older run stays on page 2.
    let page1: Value = client
        .get(&url)
        .bearer_auth(&owner_token)
        .query(&[("user", "filter-owner"), ("page", "1"), ("per_page", "1")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page1["pagination"]["total"], 2);
    assert_eq!(page1["data"][0]["id"], p_target);
    let page2: Value = client
        .get(&url)
        .bearer_auth(&owner_token)
        .query(&[("user", "filter-owner"), ("page", "2"), ("per_page", "1")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page2["data"][0]["id"], p_old);

    // Unknown username is an applied filter with an empty result, not a
    // silent unfiltered list.
    let unknown: Value = client
        .get(&url)
        .bearer_auth(&owner_token)
        .query(&[("user", "does-not-exist")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unknown["pagination"]["total"], 0);
    assert_eq!(unknown["data"].as_array().unwrap().len(), 0);
    assert_eq!(unknown["applied_filters"], json!(["user"]));

    let _ = p_peer;
    let _ = peer_token;
    let invalid = client
        .get(&url)
        .bearer_auth(&owner_token)
        .query(&[("created_after", "not-a-date")])
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn attempt_snapshots_are_immutable_and_artifact_attribution_stays_per_attempt() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (token, _) = register_full(&base, "attempt-owner", "attempt-owner@example.test").await;
    let repo_id = create_repo(&base, &token, "attempts", true).await;
    let run = pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &"b".repeat(40),
        "refs/heads/main",
        "push",
        Some(1),
    )
    .await
    .unwrap();
    let stage = pipeline_ops::create_stage(&db, run.id, "test", 0)
        .await
        .unwrap();
    let job = pipeline_ops::create_job(
        &db, stage.id, "build", "exit 1", None, None, None, None, None, false, None, None, None,
        None,
    )
    .await
    .unwrap();
    pipeline_job::Entity::update_many()
        .filter(pipeline_job::Column::Id.eq(job.id))
        .col_expr(pipeline_job::Column::Status, Expr::value("failed"))
        .col_expr(pipeline_job::Column::ExitCode, Expr::value(1))
        .col_expr(pipeline_job::Column::Log, Expr::value(Some("old log\n")))
        .exec(&db)
        .await
        .unwrap();
    pipeline::Entity::update_many()
        .filter(pipeline::Column::Id.eq(run.id))
        .col_expr(pipeline::Column::Status, Expr::value("failed"))
        .exec(&db)
        .await
        .unwrap();
    let _artifact = artifact_ops::create_artifact(
        &db,
        job.id,
        "old.txt",
        "artifacts/jobs/1/missing-old.txt",
        12,
        None,
    )
    .await
    .unwrap();

    let client = reqwest::Client::new();
    let url = format!(
        "{base}/api/v1/repos/attempt-owner/attempts/pipelines/{}",
        run.id
    );
    let current: Value = client
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["pipeline"]["attempt"], 1);
    assert_eq!(current["pipeline"]["attempt_count"], 1);
    assert_eq!(
        current["pipeline"]["attempt_source"],
        json!({"kind": "initial"})
    );

    // Old pipelines without history report attempt 1 as current and refuse
    // attempt 2 as unknown rather than guessing another run.
    let missing: Value = client
        .get(&url)
        .bearer_auth(&token)
        .query(&[("attempt", "2")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        missing["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("unknown"),
        "{missing}"
    );

    // Simulate a recorded single-job rerun snapshot: attempt 1 is frozen with
    // its old log/artifact, attempt 2 is the live row.
    let snapshot = json!([{
        "attempt": 1,
        "source": {"kind": "initial"},
        "detail": {
            "pipeline": {
                "id": run.id, "repo_id": repo_id, "commit_sha": "b".repeat(40),
                "ref_name": "refs/heads/main", "status": "failed", "trigger_type": "push",
                "workflow_id": null, "triggered_by": 1, "triggered_by_username": "attempt-owner",
                "started_at": null, "finished_at": null,
                "created_at": run.created_at.to_string()
            },
            "stages": [{
                "stage": {
                    "id": stage.id, "pipeline_id": run.id, "name": "test",
                    "stage_order": 0, "status": "failed",
                    "started_at": null, "finished_at": null
                },
                "jobs": [{
                    "id": job.id, "stage_id": stage.id, "name": "build",
                    "image": null, "script": "exit 1", "when_condition": "on_success",
                    "if_condition": null, "allow_failure": false, "timeout_seconds": null,
                    "environment_id": null, "environment_name": null,
                    "status": "failed", "exit_code": 1, "log": "old log\n",
                    "started_at": null, "finished_at": null
                }]
            }]
        },
        "artifacts": [{
            "id": _artifact.id, "job_id": job.id, "name": "old.txt",
            "file_path": "artifacts/jobs/1/missing-old.txt", "size": 12,
            "created_at": _artifact.created_at.to_string(), "expires_at": null
        }]
    }]);
    pipeline_ops::set_pipeline_attempt_metadata(
        &db,
        run.id,
        &snapshot.to_string(),
        r#"{"kind":"job_rerun","job_id":10,"job_name":"build","pipeline_id":7}"#,
    )
    .await
    .unwrap();
    // Current job now has a new log, so seeing the old one proves the attempt
    // snapshot is returned instead of the live row.
    pipeline_job::Entity::update_many()
        .filter(pipeline_job::Column::Id.eq(job.id))
        .col_expr(pipeline_job::Column::Status, Expr::value("success"))
        .col_expr(pipeline_job::Column::Log, Expr::value(Some("new log\n")))
        .exec(&db)
        .await
        .unwrap();
    pipeline::Entity::update_many()
        .filter(pipeline::Column::Id.eq(run.id))
        .col_expr(pipeline::Column::Status, Expr::value("success"))
        .exec(&db)
        .await
        .unwrap();

    let historical: Value = client
        .get(&url)
        .bearer_auth(&token)
        .query(&[("attempt", "1")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(historical["pipeline"]["attempt"], 1);
    assert_eq!(historical["pipeline"]["attempt_count"], 2);
    assert_eq!(historical["historical"], true);
    assert_eq!(historical["stages"][0]["jobs"][0]["log"], "old log\n");
    assert_eq!(historical["artifacts"][0]["id"], _artifact.id);
    assert!(!historical.to_string().contains("new log"));

    let latest: Value = client
        .get(&url)
        .bearer_auth(&token)
        .query(&[("attempt", "2")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest["pipeline"]["attempt"], 2);
    assert_eq!(latest["stages"][0]["jobs"][0]["log"], "new log\n");
    assert_eq!(latest["pipeline"]["attempt_source"]["kind"], "job_rerun");

    // Artifact listing labels each artifact with the attempt that produced it.
    let artifacts: Value = client
        .get(format!(
            "{base}/api/v1/repos/attempt-owner/attempts/pipelines/{}/artifacts",
            run.id
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(artifacts[0]["attempt"], 1);

    // Freeze attempt 2 through the actual rerun endpoint. A pipeline retains
    // artifacts from earlier attempts, but must never attribute them twice.
    let second = artifact_ops::create_artifact(
        &db,
        job.id,
        "second.txt",
        "artifacts/jobs/1/second.txt",
        8,
        None,
    )
    .await
    .unwrap();
    pipeline_job::Entity::update_many()
        .filter(pipeline_job::Column::Id.eq(job.id))
        .col_expr(pipeline_job::Column::Status, Expr::value("failed"))
        .exec(&db)
        .await
        .unwrap();
    pipeline::Entity::update_many()
        .filter(pipeline::Column::Id.eq(run.id))
        .col_expr(pipeline::Column::Status, Expr::value("failed"))
        .exec(&db)
        .await
        .unwrap();
    let rerun = client
        .post(format!("{url}/jobs/{}/rerun", job.id))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(
        rerun.status().is_success(),
        "{}",
        rerun.text().await.unwrap()
    );
    let frozen: Value = client
        .get(&url)
        .bearer_auth(&token)
        .query(&[("attempt", "2")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        frozen["artifacts"].as_array().unwrap().len(),
        1,
        "{}",
        frozen["artifacts"]
    );
    assert_eq!(frozen["artifacts"][0]["id"], second.id);
    assert_eq!(frozen["stages"][0]["jobs"][0]["log"], "new log\n");
    let listed: Vec<Value> = client
        .get(format!("{url}/artifacts"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    for (id, attempt) in [(_artifact.id, 1), (second.id, 2)] {
        assert_eq!(
            listed.iter().find(|a| a["id"] == id).unwrap()["attempt"],
            attempt
        );
    }
    let live = pipeline_ops::get_job(&db, job.id).await.unwrap().unwrap();
    assert!(
        live.log.is_none(),
        "new attempt still carries the previous log"
    );
}

#[tokio::test]
async fn rerun_records_attempt_atomically_and_refusal_keeps_history() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (token, owner_id) = register_full(&base, "rerun-owner", "rerun-owner@example.test").await;
    let repo_id = create_repo(&base, &token, "rerun", true).await;
    let run = pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &"c".repeat(40),
        "refs/heads/main",
        "push",
        Some(owner_id),
    )
    .await
    .unwrap();
    let stage = pipeline_ops::create_stage(&db, run.id, "test", 0)
        .await
        .unwrap();
    let job = pipeline_ops::create_job(
        &db, stage.id, "build", "echo hi", None, None, None, None, None, false, None, None, None,
        None,
    )
    .await
    .unwrap();
    pipeline_job::Entity::update_many()
        .filter(pipeline_job::Column::Id.eq(job.id))
        .col_expr(pipeline_job::Column::Status, Expr::value("failed"))
        .exec(&db)
        .await
        .unwrap();
    pipeline::Entity::update_many()
        .filter(pipeline::Column::Id.eq(run.id))
        .col_expr(pipeline::Column::Status, Expr::value("failed"))
        .exec(&db)
        .await
        .unwrap();
    pipeline_ops::rerun_failed_job_recorded(
        &db,
        job.id,
        None,
        Some("[]"),
        Some(r#"{"kind":"job_rerun"}"#),
    )
    .await
    .unwrap();
    let stored = pipeline_ops::get_pipeline(&db, run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.attempt_history_json.as_deref(), Some("[]"));
    assert_eq!(
        stored.attempt_source_json.as_deref(),
        Some(r#"{"kind":"job_rerun"}"#)
    );
    let reset = pipeline_ops::get_job(&db, job.id).await.unwrap().unwrap();
    assert_eq!(reset.status, "pending");
    // A different failed job with a stale snapshot must not overwrite attempt 1.
    let other = pipeline_ops::create_job(
        &db, stage.id, "other", "exit 1", None, None, None, None, None, false, None, None, None,
        None,
    )
    .await
    .unwrap();
    pipeline_job::Entity::update_many()
        .filter(pipeline_job::Column::Id.eq(other.id))
        .col_expr(pipeline_job::Column::Status, Expr::value("failed"))
        .exec(&db)
        .await
        .unwrap();
    let stale =
        pipeline_ops::rerun_failed_job_recorded(&db, other.id, None, Some("[{}]"), Some("{}"))
            .await
            .unwrap_err();
    assert!(stale.to_string().contains("attempt changed"), "{stale}");
    assert_eq!(
        pipeline_ops::get_job(&db, other.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "failed"
    );

    // A refused rerun (job is no longer failed) leaves metadata untouched.
    let refused = pipeline_ops::rerun_failed_job_recorded(
        &db,
        job.id,
        Some("[]"),
        Some("[{\"attempt\":1}]"),
        Some(r#"{"kind":"other"}"#),
    )
    .await;
    assert!(refused.is_err());
    let after = pipeline_ops::get_pipeline(&db, run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.attempt_source_json.as_deref(),
        Some(r#"{"kind":"job_rerun"}"#)
    );
}

#[tokio::test]
async fn pipeline_delete_guards_active_removes_artifacts_writes_audit_and_scopes_repo() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner_token, owner_id) =
        register_full(&base, "delete-owner", "delete-owner@example.test").await;
    let (other_token, _) = register_full(&base, "delete-other", "delete-other@example.test").await;
    let repo_id = create_repo(&base, &owner_token, "deletable", true).await;
    let other_repo_id = create_repo(&base, &owner_token, "other-delete", true).await;
    let client = reqwest::Client::new();
    let url = format!("{base}/api/v1/repos/delete-owner/deletable/pipelines/{{id}}");

    let active = pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &"d".repeat(40),
        "refs/heads/main",
        "manual",
        Some(owner_id),
    )
    .await
    .unwrap();
    let active_url = url.replace("{id}", &active.id.to_string());
    let refused = client
        .delete(&active_url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let body: Value = refused.json().await.unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("active"));

    // Finished pipeline with a stage/job/artifact/approval.
    let finished = pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &"e".repeat(40),
        "refs/heads/main",
        "push",
        Some(owner_id),
    )
    .await
    .unwrap();
    pipeline::Entity::update_many()
        .filter(pipeline::Column::Id.eq(finished.id))
        .col_expr(pipeline::Column::Status, Expr::value("success"))
        .exec(&db)
        .await
        .unwrap();
    let stage = pipeline_ops::create_stage(&db, finished.id, "test", 0)
        .await
        .unwrap();
    let job = pipeline_ops::create_job(
        &db, stage.id, "build", "true", None, None, None, None, None, false, None, None, None, None,
    )
    .await
    .unwrap();
    let artifact = artifact_ops::create_artifact(
        &db,
        job.id,
        "out.txt",
        "artifacts/jobs/999/missing.txt",
        5,
        None,
    )
    .await
    .unwrap();
    let target_url = url.replace("{id}", &finished.id.to_string());

    // Cross-repo id is hidden; a stranger without write access is refused.
    let wrong_repo = format!(
        "{base}/api/v1/repos/delete-owner/other-delete/pipelines/{}",
        finished.id
    );
    let hidden = client
        .delete(&wrong_repo)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    let denied = client
        .delete(&target_url)
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let deleted = client
        .delete(&target_url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::OK);
    let report: Value = deleted.json().await.unwrap();
    assert_eq!(report["deleted"], true);
    assert_eq!(report["id"], finished.id);
    assert_eq!(report["artifacts_deleted"], 1);

    assert!(pipeline_ops::get_pipeline(&db, finished.id)
        .await
        .unwrap()
        .is_none());
    assert!(pipeline_ops::get_stage_by_id(&db, stage.id)
        .await
        .unwrap()
        .is_none());
    assert!(pipeline_ops::get_job(&db, job.id).await.unwrap().is_none());
    assert!(artifact::Entity::find_by_id(artifact.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());

    // Audit row records the delete with artifact count.
    let audit = audit_log::Entity::find()
        .filter(audit_log::Column::Action.eq("ci.pipeline.delete"))
        .filter(audit_log::Column::ResourceId.eq(finished.id))
        .one(&db)
        .await
        .unwrap()
        .expect("audit row");
    assert!(audit
        .details
        .unwrap_or_default()
        .contains("artifacts_deleted"));
    let _ = other_repo_id;
}

#[tokio::test]
async fn retention_preview_lists_expired_only_without_deleting_and_requires_admin() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner_token, owner_id) = register_full(&base, "ret-owner", "ret-owner@example.test").await;
    let (peer_token, _) = register_full(&base, "ret-peer", "ret-peer@example.test").await;
    let repo_id = create_repo(&base, &owner_token, "retention", true).await;
    let other_repo_id = create_repo(&base, &owner_token, "retention-other", false).await;
    let run = pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &"f".repeat(40),
        "refs/heads/main",
        "push",
        Some(owner_id),
    )
    .await
    .unwrap();
    let stage = pipeline_ops::create_stage(&db, run.id, "test", 0)
        .await
        .unwrap();
    let job = pipeline_ops::create_job(
        &db, stage.id, "build", "true", None, None, None, None, None, false, None, None, None, None,
    )
    .await
    .unwrap();
    let expired_artifact = artifact_ops::create_artifact(
        &db,
        job.id,
        "expired.bin",
        "artifacts/jobs/1/expired.bin",
        7,
        Some(chrono::Utc::now() - chrono::Duration::days(1)),
    )
    .await
    .unwrap();
    let _live_artifact = artifact_ops::create_artifact(
        &db,
        job.id,
        "live.bin",
        "artifacts/jobs/1/live.bin",
        3,
        Some(chrono::Utc::now() + chrono::Duration::days(1)),
    )
    .await
    .unwrap();
    let cache_path = format!(
        "{}",
        std::env::temp_dir()
            .join("ifg-retention-preview.tar")
            .display()
    );
    let hash = "a".repeat(64);
    let _cache = ci_cache_entry::ActiveModel {
        id: Default::default(),
        repo_id: Set(repo_id),
        key_hash: Set(hash.clone()),
        file_path: Set(cache_path.clone()),
        size: Set(9),
        created_at: Set(chrono::Utc::now() - chrono::Duration::days(10)),
        last_accessed_at: Set(chrono::Utc::now() - chrono::Duration::days(10)),
        expires_at: Set(chrono::Utc::now() - chrono::Duration::days(1)),
    }
    .insert(&db)
    .await
    .unwrap();
    // An expired row belonging to another repo must not leak into the preview.
    let _other = ci_cache_entry::ActiveModel {
        id: Default::default(),
        repo_id: Set(other_repo_id),
        key_hash: Set("b".repeat(64)),
        file_path: Set(cache_path.clone()),
        size: Set(11),
        created_at: Set(chrono::Utc::now() - chrono::Duration::days(10)),
        last_accessed_at: Set(chrono::Utc::now() - chrono::Duration::days(10)),
        expires_at: Set(chrono::Utc::now() - chrono::Duration::days(1)),
    }
    .insert(&db)
    .await
    .unwrap();

    let url = format!("{base}/api/v1/repos/ret-owner/retention/actions/retention/expired");
    let denied = reqwest::Client::new()
        .get(&url)
        .bearer_auth(&peer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let preview: Value = reqwest::Client::new()
        .get(&url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preview["artifact_count"], 1);
    assert_eq!(preview["artifacts"][0]["id"], expired_artifact.id);
    assert_eq!(preview["cache_count"], 1);
    assert_eq!(preview["caches"][0]["key_hash"], hash);
    assert_eq!(preview["artifact_bytes"], 7);
    assert_eq!(preview["cache_bytes"], 9);
    // Preview never deletes anything.
    assert!(artifact::Entity::find_by_id(expired_artifact.id)
        .one(&db)
        .await
        .unwrap()
        .is_some());
    assert!(ci_cache_entry::Entity::find_by_id(_cache.id)
        .one(&db)
        .await
        .unwrap()
        .is_some());
}

#[test]
fn openapi_documents_new_ci_routes_and_query_parameters() {
    let spec: Value = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    for (method, path) in [
        ("get", "/repos/{owner}/{name}/pipelines"),
        ("delete", "/repos/{owner}/{name}/pipelines/{id}"),
        ("get", "/repos/{owner}/{name}/pipelines/{id}"),
        ("get", "/repos/{owner}/{name}/actions/retention/expired"),
        ("delete", "/repos/{owner}/{name}/actions/retention/expired"),
    ] {
        assert!(
            spec["paths"][path][method].is_object(),
            "missing {method} {path}"
        );
    }
    let list_params: Vec<&str> = spec["paths"]["/repos/{owner}/{name}/pipelines"]["get"]
        ["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|param| param["name"].as_str())
        .collect();
    for name in ["user", "created_after", "created_before"] {
        assert!(
            list_params.contains(&name),
            "missing {name}: {list_params:?}"
        );
    }
    let detail_params: Vec<&str> = spec["paths"]["/repos/{owner}/{name}/pipelines/{id}"]["get"]
        ["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|param| param["name"].as_str())
        .collect();
    assert!(detail_params.contains(&"attempt"), "{detail_params:?}");
}

#[tokio::test]
async fn events_report_cursor_expiry_and_cancel_records_pipeline_completed() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (token, owner_id) = register_full(&base, "event-owner", "event-owner@example.test").await;
    let repo_id = create_repo(&base, &token, "events", true).await;
    let events_url = format!("{base}/api/v1/repos/event-owner/events/events");
    let client = reqwest::Client::new();

    let empty: Value = client
        .get(&events_url)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty["cursor_expired"], false);
    assert_eq!(empty["oldest_retained_id"], Value::Null);

    let first = repo_event_ops::append(&db, repo_id, "pull_request.merged", Some("{}"))
        .await
        .unwrap();
    let stale: Value = client
        .get(&events_url)
        .bearer_auth(&token)
        .query(&[("since", "0")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stale["oldest_retained_id"], first);
    assert_eq!(stale["cursor_expired"], true);
    let fresh: Value = client
        .get(&events_url)
        .bearer_auth(&token)
        .query(&[("since", first.to_string())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fresh["cursor_expired"], false);

    // Canceling a pipeline records a terminal pipeline.completed event.
    let run = pipeline_ops::create_pipeline(
        &db,
        repo_id,
        &"9".repeat(40),
        "refs/heads/main",
        "manual",
        Some(owner_id),
    )
    .await
    .unwrap();
    let canceled = client
        .post(format!(
            "{base}/api/v1/repos/event-owner/events/pipelines/{}/cancel",
            run.id
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(canceled.status(), StatusCode::OK);
    let rows = repo_event_ops::list_after(&db, repo_id, first, &["pipeline.completed".into()], 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let payload: Value = serde_json::from_str(rows[0].payload.as_deref().unwrap()).unwrap();
    assert_eq!(payload["data"]["pipeline"]["id"], run.id);
    assert_eq!(payload["data"]["pipeline"]["status"], "canceled");
}

#[tokio::test]
async fn attempt_history_round_trips_more_than_64_kib() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (token, owner_id) = register_full(&base, "longhistory", "longhistory@example.test").await;
    let repo = create_repo(&base, &token, "history", true).await;
    let pipeline = pipeline_ops::create_pipeline(
        &db,
        repo,
        &"f".repeat(40),
        "refs/heads/main",
        "manual",
        Some(owner_id),
    )
    .await
    .unwrap();
    let history = json!([{
        "attempt": 1,
        "source": {"kind":"initial"},
        "detail": {"pipeline":{"id":pipeline.id},"stages":[{"jobs":[{"log":"a".repeat(70_000)}]}]},
        "artifacts": []
    }])
    .to_string();
    pipeline_ops::set_pipeline_attempt_metadata(
        &db,
        pipeline.id,
        &history,
        r#"{"kind":"job_rerun"}"#,
    )
    .await
    .unwrap();
    let saved = pipeline_ops::get_pipeline(&db, pipeline.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.attempt_history_json.as_deref().map(str::len),
        Some(history.len())
    );
    assert!(saved.attempt_history_json.as_deref() == Some(history.as_str()));
}
