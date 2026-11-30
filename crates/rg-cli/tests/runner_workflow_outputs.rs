#![cfg(unix)]

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};

#[derive(Default)]
struct Fixture {
    jobs: Mutex<JobState>,
    finished: Notify,
}

#[derive(Default)]
struct JobState {
    assigned: u8,
    workspaces: Vec<u8>,
    results: HashMap<u8, Value>,
    logs: HashMap<u8, String>,
}

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|header| header.to_str().ok())
        == Some("Bearer test-runner")
}

async fn poll_job(State(fixture): State<Arc<Fixture>>, headers: HeaderMap) -> impl IntoResponse {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut jobs = fixture.jobs.lock().await;
    let payload = match jobs.assigned {
        0 => json!({
            "job_id": 1,
            "name": "produce output in the commit workspace",
            "script": [
                "set -e",
                "test \"$(cat committed.txt)\" = committed",
                "mkdir -p .ironforge-outputs",
                "export GITHUB_OUTPUT=.ironforge-outputs/step-0.outputs",
                "printf 'digest=%s-%s\\n' \"$RESULT_VALUE\" \"$BUILD_NUMBER\" >> \"$GITHUB_OUTPUT\"",
            ],
            "steps": [{"id": "pack"}],
            "variables": {"RESULT_VALUE": "ready", "BUILD_NUMBER": 42}
        }),
        1 => {
            let value = jobs
                .results
                .get(&1)
                .and_then(|result| result["outputs"]["pack.digest"].as_str());
            if value != Some("ready-42") {
                return StatusCode::NO_CONTENT.into_response();
            }
            let variable = rg_ci::condition::output_env("needs.build.outputs.digest");
            let script = format!("printf '%s\\n' \"consumed ${{{variable}}}\"");
            json!({
                "job_id": 2,
                "name": "consume the published needs output",
                "script": [script],
                "steps": [{"id": null}],
                "variables": {variable: value}
            })
        }
        2 => json!({
            "job_id": 3,
            "name": "native job sent by the older API",
            "script": ["test -f caller-only.txt && echo legacy-directory"]
        }),
        _ => {
            drop(jobs);
            tokio::time::sleep(Duration::from_millis(50)).await;
            return StatusCode::NO_CONTENT.into_response();
        }
    };
    jobs.assigned += 1;
    Json(payload).into_response()
}

async fn workspace(
    State(fixture): State<Arc<Fixture>>,
    Path(job): Path<u8>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    fixture.jobs.lock().await.workspaces.push(job);
    let mut archive = tar::Builder::new(Vec::new());
    let content = b"committed\n";
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(content.len() as u64);
    header.set_cksum();
    archive
        .append_data(&mut header, "committed.txt", &content[..])
        .unwrap();
    archive.into_inner().unwrap().into_response()
}

async fn start_job(headers: HeaderMap) -> StatusCode {
    if authorized(&headers) {
        StatusCode::OK
    } else {
        StatusCode::UNAUTHORIZED
    }
}

async fn log(State(fixture): State<Arc<Fixture>>, Path(job): Path<u8>, body: Bytes) -> StatusCode {
    let log = String::from_utf8(body.to_vec()).unwrap();
    fixture.jobs.lock().await.logs.insert(job, log);
    StatusCode::OK
}

async fn finish_job(
    State(fixture): State<Arc<Fixture>>,
    Path(job): Path<u8>,
    Json(result): Json<Value>,
) -> StatusCode {
    fixture.jobs.lock().await.results.insert(job, result);
    if job == 3 {
        fixture.finished.notify_one();
    }
    StatusCode::OK
}

#[tokio::test]
async fn legacy_runner_delivers_workflow_outputs_and_accepts_old_native_payloads() {
    let fixture = Arc::new(Fixture::default());
    let app = Router::new()
        .route("/api/v1/runners/7/jobs/poll", get(poll_job))
        // The original API only exposed POST on this path.
        .route("/api/v1/runners/7/jobs/{job}/start", post(start_job))
        .route("/api/v1/runners/7/jobs/{job}/workspace", get(workspace))
        .route("/api/v1/runners/7/jobs/{job}/log", post(log))
        .route("/api/v1/runners/7/jobs/{job}/finish", post(finish_job))
        .with_state(fixture.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let caller = tempfile::tempdir().unwrap();
    std::fs::write(caller.path().join("caller-only.txt"), "local").unwrap();
    let mut runner = tokio::process::Command::new(env!("CARGO_BIN_EXE_ironforge"))
        .args([
            "runner",
            "--server",
            &server,
            "--runner-id",
            "7",
            "--token",
            "test-runner",
        ])
        .env("IRONFORGE_ALLOW_HOST_RUNNER", "1")
        .current_dir(caller.path())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(10), fixture.finished.notified()).await;
    runner.kill().await.unwrap();
    task.abort();

    let jobs = fixture.jobs.lock().await;
    assert!(
        result.is_ok(),
        "runner did not finish jobs: {:?}",
        jobs.results
    );
    assert_eq!(jobs.workspaces, [1, 2]);
    assert_eq!(jobs.results[&1]["status"], "success");
    assert_eq!(jobs.results[&1]["outputs"]["pack.digest"], "ready-42");
    assert_eq!(jobs.results[&2]["status"], "success");
    assert_eq!(jobs.logs[&2].trim(), "consumed ready-42");
    assert_eq!(jobs.results[&3]["status"], "success");
    assert_eq!(jobs.logs[&3].trim(), "legacy-directory");
    assert!(jobs.results[&3].get("outputs").is_none());
    assert!(!caller.path().join(".ironforge-outputs").exists());
}
