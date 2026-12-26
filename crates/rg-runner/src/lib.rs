//! Shared runner protocol, workspace and step-output handling.

use anyhow::{Context, Result};

/// Poll for a pending job (long-polling with 30s timeout).
pub async fn poll_job(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    token: &str,
) -> Result<Option<PollJobResponse>> {
    let resp = client
        .get(format!(
            "{}/api/v1/runners/{}/jobs/poll?timeout=30&debug_v1=true",
            server, runner_id
        ))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await?;

    match resp.status() {
        s if s == reqwest::StatusCode::NO_CONTENT => Ok(None),
        s if s.is_success() => {
            let job: PollJobResponse = resp.json().await?;
            Ok(Some(job))
        }
        s => {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Poll failed ({}): {}", s, body);
        }
    }
}

/// One declared step, as the server sends it. The runner only needs to know
/// which steps exist so it can read back the output files it told each one to
/// write; it does not re-derive the commands (`script` already has them).
#[derive(serde::Deserialize)]
pub struct StepPayload {
    pub id: Option<String>,
    pub run: Option<String>,
}

#[derive(serde::Deserialize)]
pub struct PollJobResponse {
    pub job_id: i64,
    pub name: String,
    pub script: Vec<String>,
    /// Present when the job came from a workflow with declared steps.
    #[serde(default)]
    pub steps: Option<Vec<StepPayload>>,
    pub image: Option<String>,
    pub variables: Option<serde_json::Value>,
    /// Set only on a debug attempt assigned to a capable runner.
    #[serde(default)]
    pub debug: bool,
    pub cache_key: Option<String>,
    pub cache_paths: Option<Vec<String>>,
    #[serde(default = "default_job_timeout")]
    pub timeout: i64,
}

fn default_job_timeout() -> i64 {
    3600
}

/// Notify the server that job execution has started.
pub async fn start_job(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
) -> bool {
    client
        .post(format!(
            "{}/api/v1/runners/{}/jobs/{}/start",
            server, runner_id, job_id
        ))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

pub async fn wait_for_job_stop(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
) {
    let url = format!("{server}/api/v1/runners/{runner_id}/jobs/{job_id}/start");
    loop {
        if let Ok(response) = client
            .get(&url)
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
        {
            match response.status() {
                reqwest::StatusCode::CONFLICT
                | reqwest::StatusCode::FORBIDDEN
                | reqwest::StatusCode::UNAUTHORIZED => return,
                reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED => {
                    // A runner and its server can be upgraded independently.
                    std::future::pending::<()>().await;
                }
                _ => {}
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// Upload job log output.
pub async fn upload_log(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
    log: &str,
) {
    let _ = client
        .post(format!(
            "{}/api/v1/runners/{}/jobs/{}/log",
            server, runner_id, job_id
        ))
        .header("Authorization", format!("Bearer {}", token))
        .body(log.to_string())
        .send()
        .await;
}

pub async fn download_workspace(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
) -> Result<tempfile::TempDir> {
    let response = client
        .get(format!(
            "{server}/api/v1/runners/{runner_id}/jobs/{job_id}/workspace"
        ))
        .bearer_auth(token)
        .send()
        .await?;
    if !response.status().is_success() {
        let status = response.status();
        anyhow::bail!(
            "workspace download failed ({status}): {}",
            response.text().await.unwrap_or_default()
        );
    }
    let archive = response.bytes().await?;
    tokio::task::spawn_blocking(move || -> Result<tempfile::TempDir> {
        let workspace = tempfile::Builder::new()
            .prefix("ironforge-job-")
            .tempdir()
            .context("create runner workspace")?;
        tar::Archive::new(std::io::Cursor::new(archive))
            .unpack(workspace.path())
            .context("unpack runner workspace")?;
        Ok(workspace)
    })
    .await?
}

/// Read back the output files the steps wrote.
///
/// The server told each `id`-bearing step to write into
/// `.ironforge-outputs/step-<index>.outputs` (workspace-relative, so it lands
/// on the host whether the job ran in a container or directly). The index is
/// the step's position in the workflow: a step skipped by its `if` has no file,
/// which is why a missing file is not an error.
///
/// Parsing uses the same rules the server expects — `name=value` and
/// `name<<DELIM` — but this binary cannot depend on the CI engine, so the rules
/// live here too. A malformed file contributes nothing rather than failing the
/// job: the job already succeeded or failed on its own merits, and turning a
/// typo in an output file into a failed build would be a worse surprise.
pub async fn collect_step_outputs(
    workspace: &std::path::Path,
    steps: Option<&[StepPayload]>,
    job_id: i64,
) -> std::collections::HashMap<String, String> {
    let mut merged = std::collections::HashMap::new();
    let Some(steps) = steps else {
        return merged;
    };
    for (index, step) in steps.iter().enumerate() {
        let Some(id) = step.id.as_deref() else {
            continue;
        };
        let path = workspace
            .join(".ironforge-outputs")
            .join(format!("step-{index}.outputs"));
        let Ok(content) = tokio::fs::read_to_string(&path).await else {
            // No file: the step was skipped, or wrote nothing.
            continue;
        };
        match parse_step_outputs(&content) {
            Ok(values) => {
                // Names are scoped by step id, which is exactly how a later
                // step or job refers to them.
                for (name, value) in values {
                    merged.insert(format!("{id}.{name}"), value);
                }
            }
            Err(error) => {
                tracing::warn!(
                    job_id,
                    step_id = id,
                    %error,
                    "ignoring malformed step output file"
                );
            }
        }
    }
    merged
}

/// Parse a `$GITHUB_OUTPUT` file: `name=value` lines and `name<<DELIM` blocks.
///
/// Kept deliberately small. Anything malformed is an error, so the caller can
/// log once and move on instead of silently keeping half a value.
fn parse_step_outputs(content: &str) -> Result<std::collections::HashMap<String, String>, String> {
    let mut values = std::collections::HashMap::new();
    let mut lines = content.split('\n').enumerate();
    while let Some((index, raw)) = lines.next() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() {
            continue;
        }
        if let Some((name, delimiter)) = line.split_once("<<") {
            let name = name.trim();
            if name.is_empty() || delimiter.is_empty() {
                return Err(format!("line {}: malformed heredoc header", index + 1));
            }
            let mut body = String::new();
            let mut closed = false;
            for (_, next_raw) in lines.by_ref() {
                let next = next_raw.strip_suffix('\r').unwrap_or(next_raw);
                if next == delimiter {
                    closed = true;
                    break;
                }
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(next);
            }
            if !closed {
                return Err(format!("line {}: heredoc not closed", index + 1));
            }
            values.insert(name.to_string(), body);
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            return Err(format!("line {}: expected name=value", index + 1));
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(format!("line {}: empty name", index + 1));
        }
        values.insert(name.to_string(), value.to_string());
    }
    Ok(values)
}

/// Report job completion with any values the steps wrote.
#[allow(clippy::too_many_arguments)]
pub async fn finish_job(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
    status: &str,
    exit_code: i32,
    outputs: Option<&std::collections::HashMap<String, String>>,
) {
    let mut body = serde_json::json!({"status": status, "exit_code": exit_code});
    if let Some(outputs) = outputs {
        // Sent with the finish call rather than in a second request so that a
        // failure still delivers whatever the steps managed to produce — the
        // case an `always()` cleanup job depends on.
        body["outputs"] = serde_json::json!(outputs);
    }
    let _ = client
        .post(format!(
            "{}/api/v1/runners/{}/jobs/{}/finish",
            server, runner_id, job_id
        ))
        .header("Authorization", format!("Bearer {}", token))
        .json(&body)
        .send()
        .await;
}

pub fn job_variables(value: Option<&serde_json::Value>) -> Vec<(String, String)> {
    value
        .and_then(serde_json::Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| {
                    let value = match value {
                        serde_json::Value::String(value) => value.clone(),
                        serde_json::Value::Number(value) => value.to_string(),
                        serde_json::Value::Bool(value) => value.to_string(),
                        _ => return None,
                    };
                    Some((key.clone(), value))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}
