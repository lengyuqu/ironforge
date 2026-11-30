//! IronForge Runner Agent — polls jobs from the server and executes them.
//!
//! ## Usage
//!
//! ```bash
//! # Register and start running
//! ironforge-runner run --server http://127.0.0.1:8080 --name my-runner
//!
//! # Using a config file
//! ironforge-runner run --config ~/.ironforge/runner.toml
//!
//! # Register only (get token for later use)
//! ironforge-runner register --server http://127.0.0.1:8080 --name my-runner
//! ```
//!
//! Jobs that specify a container image fail closed when Docker is unavailable.
//! They are never silently re-run as local shell jobs.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use rg_ci_isolation::process;

#[derive(Parser)]
#[command(name = "ironforge-runner", about = "IronForge CI Runner Agent")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Register a new runner and get a token
    Register {
        /// IronForge server URL
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        server: String,

        /// Runner name
        #[arg(long)]
        name: String,

        /// Runner labels (comma-separated, e.g. "docker,linux,amd64")
        #[arg(long)]
        labels: Option<String>,

        /// Save token to config file
        #[arg(long)]
        save: bool,

        /// Admin user JWT used only for runner registration
        #[arg(long)]
        auth_token: Option<String>,
    },

    /// Start the runner (register if needed, then poll and execute jobs)
    Run {
        /// IronForge server URL
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        server: String,

        /// Runner name
        #[arg(long)]
        name: Option<String>,

        /// Runner labels (comma-separated)
        #[arg(long)]
        labels: Option<String>,

        /// Existing runner token (skip registration)
        #[arg(long)]
        token: Option<String>,

        /// Existing runner ID (used with --token)
        #[arg(long)]
        runner_id: Option<i64>,

        /// Admin user JWT used only when this command needs to register a runner
        #[arg(long)]
        auth_token: Option<String>,

        /// Path to config file
        #[arg(long, default_value = "~/.ironforge/runner.toml")]
        config: String,

        /// Allow CI jobs without an `image` to run directly on this host via
        /// `sh -c`. The job script is repository content, so this is remote
        /// code execution as the runner user. Off by default; prefer giving
        /// jobs an `image` so they run in a container.
        #[arg(long, default_value_t = false)]
        allow_host_execution: bool,
    },
}

/// Runner configuration file.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, Default)]
struct RunnerConfig {
    server: Option<String>,
    token: Option<String>,
    runner_id: Option<i64>,
    name: Option<String>,
    labels: Option<Vec<String>>,
    /// Opt in to running jobs without an `image` directly on the host.
    /// See the `--allow-host-execution` flag. Defaults to `false`.
    #[serde(default)]
    allow_host_execution: Option<bool>,
}

fn config_path(path: &str) -> PathBuf {
    let expanded = if let Some(remain) = path.strip_prefix('~') {
        match home::home_dir() {
            Some(home) => {
                let trimmed = remain.trim_start_matches('/');
                let mut result = home;
                if !trimmed.is_empty() {
                    result.push(trimmed);
                }
                result.to_string_lossy().to_string()
            }
            None => path.to_string(),
        }
    } else {
        path.to_string()
    };

    PathBuf::from(expanded)
}

fn load_config(path: &str) -> Option<RunnerConfig> {
    let p = config_path(path);
    if p.exists() {
        let content = std::fs::read_to_string(&p).ok()?;
        toml::from_str(&content).ok()
    } else {
        None
    }
}

fn save_config(path: &str, config: &RunnerConfig) -> Result<()> {
    let p = config_path(path);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = toml::to_string_pretty(config)?;
    std::fs::write(&p, content)?;
    Ok(())
}

fn resolve_auth_token(auth_token: Option<String>) -> Option<String> {
    auth_token.or_else(|| std::env::var("IRONFORGE_AUTH_TOKEN").ok())
}

/// Register a runner with the server.
async fn register_runner(
    client: &reqwest::Client,
    server: &str,
    name: &str,
    labels: &[String],
    auth_token: &str,
) -> Result<(i64, String)> {
    let resp = client
        .post(format!("{}/api/v1/runners/register", server))
        .bearer_auth(auth_token)
        .json(&serde_json::json!({
            "name": name,
            "labels": labels,
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        }))
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("Registration failed ({}): {}", status, body);
    }

    let data: serde_json::Value = resp.json().await?;
    let runner_id = data["id"].as_i64().context("missing id in response")?;
    let token = data["token"]
        .as_str()
        .context("missing token in response")?
        .to_string();

    Ok((runner_id, token))
}

/// Poll for a pending job (long-polling with 30s timeout).
async fn poll_job(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    token: &str,
) -> Result<Option<PollJobResponse>> {
    let resp = client
        .get(format!(
            "{}/api/v1/runners/{}/jobs/poll?timeout=30",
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
struct StepPayload {
    #[allow(dead_code)]
    id: Option<String>,
    #[allow(dead_code)]
    run: Option<String>,
}

#[derive(serde::Deserialize)]
struct PollJobResponse {
    job_id: i64,
    name: String,
    script: Vec<String>,
    /// Present when the job came from a workflow with declared steps.
    #[serde(default)]
    steps: Option<Vec<StepPayload>>,
    image: Option<String>,
    variables: Option<serde_json::Value>,
    cache_key: Option<String>,
    cache_paths: Option<Vec<String>>,
    timeout: i64,
}

/// Send a heartbeat to keep the runner marked as online.
async fn send_heartbeat(client: &reqwest::Client, server: &str, runner_id: i64, token: &str) {
    let _ = client
        .post(format!("{}/api/v1/runners/{}/heartbeat", server, runner_id))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await;
}

/// Notify the server that job execution has started.
async fn start_job(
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

async fn wait_for_job_stop(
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
async fn upload_log(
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

async fn download_workspace(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
) -> Result<PathBuf> {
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
    let workspace = std::env::temp_dir()
        .join("ironforge-runner")
        .join("jobs")
        .join(job_id.to_string());
    let unpack_path = workspace.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        if unpack_path.exists() {
            std::fs::remove_dir_all(&unpack_path).context("remove stale runner workspace")?;
        }
        std::fs::create_dir_all(&unpack_path).context("create runner workspace")?;
        tar::Archive::new(std::io::Cursor::new(archive))
            .unpack(&unpack_path)
            .context("unpack runner workspace")?;
        Ok(())
    })
    .await??;
    Ok(workspace)
}

fn resolved_cache(
    job: &PollJobResponse,
    variables: &[(String, String)],
) -> Result<Option<(String, Vec<String>)>> {
    let (Some(template), Some(paths)) = (&job.cache_key, &job.cache_paths) else {
        return Ok(None);
    };
    let mut key = template.clone();
    for (name, value) in variables {
        key = key
            .replace(&format!("${{{name}}}"), value)
            .replace(&format!("${name}"), value);
    }
    if key.is_empty() || key.len() > 512 {
        anyhow::bail!("cache key must contain 1-512 bytes");
    }
    if paths.is_empty() || paths.len() > 64 {
        anyhow::bail!("cache requires 1-64 paths");
    }
    for path in paths {
        let candidate = std::path::Path::new(path);
        if candidate.is_absolute()
            || candidate.components().any(|component| {
                matches!(
                    component,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            anyhow::bail!("cache path must stay within workspace: {path}");
        }
    }
    Ok(Some((key, paths.clone())))
}

async fn restore_cache(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
    key: &str,
    workspace: &std::path::Path,
) -> Result<bool> {
    let response = client
        .get(format!(
            "{server}/api/v1/runners/{runner_id}/jobs/{job_id}/cache"
        ))
        .bearer_auth(token)
        .header("x-cache-key", key)
        .send()
        .await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    if !response.status().is_success() {
        anyhow::bail!(
            "cache restore failed: {}",
            response.text().await.unwrap_or_default()
        );
    }
    let archive = response.bytes().await?;
    let workspace = workspace.to_path_buf();
    tokio::task::spawn_blocking(move || {
        tar::Archive::new(std::io::Cursor::new(archive))
            .unpack(workspace)
            .context("unpack job cache")
    })
    .await??;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn save_cache(
    client: &reqwest::Client,
    server: &str,
    runner_id: i64,
    job_id: i64,
    token: &str,
    key: &str,
    paths: &[String],
    workspace: &std::path::Path,
) -> Result<()> {
    let paths = paths.to_vec();
    let workspace = workspace.to_path_buf();
    let archive = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut bytes);
            for path in paths {
                let source = workspace.join(&path);
                if source.is_dir() {
                    builder.append_dir_all(&path, source)?;
                } else if source.is_file() {
                    builder.append_path_with_name(source, &path)?;
                }
            }
            builder.finish()?;
        }
        Ok(bytes)
    })
    .await??;
    if archive.is_empty() {
        return Ok(());
    }
    let response = client
        .put(format!(
            "{server}/api/v1/runners/{runner_id}/jobs/{job_id}/cache"
        ))
        .bearer_auth(token)
        .header("x-cache-key", key)
        .body(archive)
        .send()
        .await?;
    if !response.status().is_success() {
        anyhow::bail!(
            "cache upload failed: {}",
            response.text().await.unwrap_or_default()
        );
    }
    Ok(())
}

/// Report job completion.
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
async fn collect_step_outputs(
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

#[allow(clippy::too_many_arguments)]
async fn finish_job(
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

/// Variables Windows PowerShell needs in order to boot at all.
///
/// Job scripts run with a cleared environment, but PowerShell fails to
/// initialise without them (crypto/NTE error `0x8009001d`, printing its banner
/// instead of running the script). Only a fixed whitelist is forwarded, so the
/// "clean environment" guarantee still holds for everything else.
///
/// Mirrors `rg_core::platform::process::POWERSHELL_ENV_KEYS`; rg-runner is a
/// standalone binary and does not link rg-core.
#[cfg(windows)]
const POWERSHELL_ENV_KEYS: &[&str] = &[
    "SystemRoot",
    "windir",
    "ComSpec",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "COMPUTERNAME",
    "USERNAME",
    "USERDOMAIN",
    "HOMEDRIVE",
    "HOMEPATH",
    "PROGRAMDATA",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
];

/// Execute a job script locally via platform-appropriate shell.
async fn run_job_local(
    script: &str,
    variables: &[(String, String)],
    workspace: &std::path::Path,
) -> (i32, String) {
    #[cfg(unix)]
    let output = {
        let mut command = tokio::process::Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .current_dir(workspace)
            .env_clear()
            .kill_on_drop(true);
        for (key, value) in variables {
            command.env(key, value);
        }
        process::job_output(&mut command).await
    };

    #[cfg(windows)]
    let output = {
        let mut command = tokio::process::Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .current_dir(workspace)
            .env_clear()
            .kill_on_drop(true);
        for key in POWERSHELL_ENV_KEYS {
            if let Ok(value) = std::env::var(key) {
                command.env(*key, value);
            }
        }
        for (key, value) in variables {
            command.env(key, value);
        }
        process::job_output(&mut command).await
    };

    match output {
        Ok(o) => {
            let code = o.status.code().unwrap_or(-1);
            let mut log = String::from_utf8_lossy(&o.stdout).to_string();
            let stderr = String::from_utf8_lossy(&o.stderr).to_string();
            if !stderr.is_empty() {
                if !log.is_empty() {
                    log.push('\n');
                }
                log.push_str(&stderr);
            }
            (code, log)
        }
        Err(e) => (-1, format!("Failed to spawn job: {}", e)),
    }
}

/// Execute a job script inside a Docker container.
async fn run_job_docker(
    image: &str,
    script: &str,
    variables: &[(String, String)],
    workspace: &std::path::Path,
    container_name: &str,
) -> (i32, String) {
    // `image` is repository content: validate it before it reaches the
    // `docker run` argument list, where a value like `--privileged` would be
    // consumed as an option.
    if let Err(error) = rg_ci_isolation::validate_container_image(image) {
        let msg = format!("refusing container image {image:?}: {error}");
        tracing::warn!("{}", msg);
        return (-1, msg);
    }

    // Check if Docker daemon is running
    let docker_ok = tokio::process::Command::new("docker")
        .arg("info")
        .kill_on_drop(true)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !docker_ok {
        // B-014 LIMITATION: The failure reason is written to the job log (via
        // upload_log below) and the job is marked as "failure" (via finish_job),
        // but no proactive notification is sent to the repo owner. Users must
        // check the job log to discover why their build failed.
        // Future improvement: send an email or in-app notification to the repo
        // owner when Docker unavailability causes a job failure.
        let msg = docker_unavailable_message(image);
        tracing::warn!("{}", msg);
        return (-1, msg);
    }

    let mut command = tokio::process::Command::new("docker");
    command.args(["run", "--rm", "--name", container_name, "-v"]);
    command.arg(format!("{}:/workspace", workspace.to_string_lossy()));
    command.args(["-w", "/workspace"]);
    // Bound resources and drop capabilities; same policy as the embedded
    // runner (rg_ci_isolation::DockerLimits).
    command.args(rg_ci_isolation::DockerLimits::default().hardening_args());
    for (key, _) in variables {
        command.arg("-e").arg(key);
    }
    // `--` ends option parsing so the validated image cannot be mistaken for
    // a flag even if a future Docker version accepts new options.
    command.arg("--");
    command.args([image, "sh", "-c", script]);
    for (key, value) in variables {
        command.env(key, value);
    }
    match process::job_output(&mut command).await {
        Ok(o) => {
            let code = o.status.code().unwrap_or(-1);
            let mut log = String::from_utf8_lossy(&o.stdout).to_string();
            let stderr = String::from_utf8_lossy(&o.stderr).to_string();
            if !stderr.is_empty() {
                if !log.is_empty() {
                    log.push('\n');
                }
                log.push_str(&stderr);
            }
            if code != 0 && log.is_empty() {
                log = format!("Docker exited with code {}", code);
            }
            (code, log)
        }
        Err(e) => (-1, format!("Failed to run docker: {}", e)),
    }
}

async fn execute_job(
    job: &PollJobResponse,
    workspace: &std::path::Path,
    variables: &[(String, String)],
    allow_host_execution: bool,
    stop: impl std::future::Future<Output = ()>,
) -> Result<Option<(i32, String)>> {
    let script = job.script.join("\n");
    let container = job
        .image
        .as_deref()
        .map(|image| (image, process::container_name(job.job_id)));
    let execution = async {
        if let Some((image, ref name)) = container {
            run_job_docker(image, &script, variables, workspace, name).await
        } else if allow_host_execution {
            run_job_local(&script, variables, workspace).await
        } else {
            (
                -1,
                "Job has no `image` and host execution is disabled on this runner; pass \
                 --allow-host-execution or give the job an `image`."
                    .to_string(),
            )
        }
    };
    let timeout = u64::try_from(job.timeout).unwrap_or(3600).clamp(1, 86_400);
    let outcome = tokio::select! {
        biased;
        _ = stop => None,
        result = tokio::time::timeout(std::time::Duration::from_secs(timeout), execution) => Some(result),
    };
    match outcome {
        Some(Ok(result)) => Ok(Some(result)),
        stopped => {
            if let Some((_, name)) = container {
                if !process::remove_container(&name).await && stopped.is_none() {
                    anyhow::bail!("could not confirm canceled container {name} stopped");
                }
            }
            Ok(stopped.map(|_| (-1, format!("Job timed out after {timeout} seconds"))))
        }
    }
}

fn docker_unavailable_message(image: &str) -> String {
    format!(
        "Docker daemon not available. Job requires image '{}' but cannot run in container. \
         Refusing to fall back to local execution.",
        image
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn runner_stops_a_live_process_tree_when_server_cancels() {
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let workspace = tempfile::tempdir().unwrap();
        let started = workspace.path().join("started");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let cancel_server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(socket);
            let mut request = String::new();
            stream.read_line(&mut request).await.unwrap();
            assert_eq!(request, "GET /api/v1/runners/7/jobs/12/start HTTP/1.1\r\n");
            loop {
                request.clear();
                stream.read_line(&mut request).await.unwrap();
                if request == "\r\n" {
                    break;
                }
            }
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 409 Conflict\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let job = PollJobResponse {
            job_id: 12,
            name: "long shell job".into(),
            script: vec![
                "sh -c 'touch started; sleep 2; touch late'".into(),
                "touch continued".into(),
            ],
            image: None,
            steps: None,
            variables: None,
            cache_key: None,
            cache_paths: None,
            timeout: 30,
        };
        let client = reqwest::Client::new();
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            execute_job(
                &job,
                workspace.path(),
                &[],
                true,
                wait_for_job_stop(&client, &server, 7, job.job_id, "runner-test-token"),
            ),
        )
        .await
        .expect("runner did not stop after the server canceled")
        .unwrap();
        assert!(outcome.is_none());
        cancel_server.await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(
            !workspace.path().join("late").exists(),
            "child command survived"
        );
        assert!(
            !workspace.path().join("continued").exists(),
            "script continued"
        );
    }

    /// The server writes `.ironforge-outputs/step-<workflow-index>.outputs` and
    /// the runner reads the same path back. Nothing else ties the two together,
    /// so this is the test that catches an index or directory mismatch — the
    /// failure would otherwise be "outputs are silently empty in production".
    #[tokio::test]
    async fn step_outputs_are_read_from_the_path_the_server_writes() {
        let workspace = tempfile::tempdir().unwrap();
        let outputs_dir = workspace.path().join(".ironforge-outputs");
        tokio::fs::create_dir_all(&outputs_dir).await.unwrap();
        // Index 1 is the second step in the workflow, which carries the id.
        tokio::fs::write(
            outputs_dir.join("step-1.outputs"),
            "version=1.2.3\nnotes<<EOF\nfirst\nsecond\nEOF\n",
        )
        .await
        .unwrap();

        let steps = vec![
            StepPayload {
                id: None,
                run: Some("echo nameless".into()),
            },
            StepPayload {
                id: Some("pack".into()),
                run: Some("tar czf app.tgz .".into()),
            },
            StepPayload {
                id: Some("never_ran".into()),
                run: Some("false".into()),
            },
        ];

        let values = collect_step_outputs(workspace.path(), Some(&steps), 1).await;
        assert_eq!(
            values.get("pack.version").map(String::as_str),
            Some("1.2.3"),
            "outputs are namespaced by step id: {values:?}"
        );
        assert_eq!(
            values.get("pack.notes").map(String::as_str),
            Some("first\nsecond"),
            "heredoc bodies keep their newlines: {values:?}"
        );
        // A step with no file (skipped, or without an id) contributes nothing,
        // and that is not an error.
        assert!(!values.keys().any(|key| key.starts_with("never_ran.")));
    }

    /// A job without declared steps collects nothing at all rather than
    /// scanning a directory that may hold stale files from an earlier run.
    #[tokio::test]
    async fn a_job_without_steps_collects_nothing() {
        let workspace = tempfile::tempdir().unwrap();
        let outputs_dir = workspace.path().join(".ironforge-outputs");
        tokio::fs::create_dir_all(&outputs_dir).await.unwrap();
        tokio::fs::write(outputs_dir.join("step-0.outputs"), "leftover=1\n")
            .await
            .unwrap();

        let values = collect_step_outputs(workspace.path(), None, 1).await;
        assert!(values.is_empty(), "unexpected values: {values:?}");
    }

    /// A malformed file must not fail the job: the job already has a result, and
    /// a typo in an output file is not a build failure.
    #[tokio::test]
    async fn a_malformed_output_file_is_ignored_not_fatal() {
        let workspace = tempfile::tempdir().unwrap();
        let outputs_dir = workspace.path().join(".ironforge-outputs");
        tokio::fs::create_dir_all(&outputs_dir).await.unwrap();
        tokio::fs::write(outputs_dir.join("step-0.outputs"), "no-equals-sign\n")
            .await
            .unwrap();

        let steps = vec![StepPayload {
            id: Some("bad".into()),
            run: Some("true".into()),
        }];
        let values = collect_step_outputs(workspace.path(), Some(&steps), 1).await;
        assert!(values.is_empty(), "unexpected values: {values:?}");
    }

    #[test]
    fn docker_unavailable_message_is_fail_closed() {
        let msg = docker_unavailable_message("alpine:3.20");

        assert!(msg.contains("alpine:3.20"));
        assert!(msg.contains("Refusing to fall back to local execution"));
    }

    /// Regression: the container image comes from repository content and used
    /// to be passed straight to `docker run`, where a flag-shaped value would
    /// be parsed as an option. It must be validated first.
    #[test]
    fn flag_shaped_images_are_refused_before_docker_runs() {
        for bad in ["--privileged", "-v/:/host", "alpine:3.20 --privileged", ""] {
            assert!(
                rg_ci_isolation::validate_container_image(bad).is_err(),
                "runner must refuse {bad:?}"
            );
        }
        assert!(rg_ci_isolation::validate_container_image("alpine:3.20").is_ok());
    }

    /// The runner-side hardening flags must match the embedded runner policy.
    #[test]
    fn runner_applies_hardening_flags() {
        let args = rg_ci_isolation::DockerLimits::default().hardening_args();
        let joined = args.join(" ");
        assert!(joined.contains("--cap-drop ALL"), "{joined}");
        assert!(
            joined.contains("--security-opt no-new-privileges"),
            "{joined}"
        );
        assert!(joined.contains("--pids-limit"), "{joined}");
    }

    #[tokio::test]
    async fn local_executor_injects_polled_variables_with_a_clean_environment() {
        let variables = vec![("RUNNER_MESSAGE".into(), "hello".into())];
        // The local executor runs the script with the platform shell (`sh` on
        // unix, `powershell.exe -Command` on Windows), so the assertion script
        // has to be written in that shell's syntax.
        #[cfg(unix)]
        let script =
            "test \"$RUNNER_MESSAGE\" = hello && test -z \"$IRONFORGE_HOST_SECRET\" && echo ok";
        #[cfg(windows)]
        let script = concat!(
            "if ($env:RUNNER_MESSAGE -ne 'hello') { exit 1 }; ",
            "if ($env:IRONFORGE_HOST_SECRET) { exit 1 }; ",
            "'ok'"
        );
        let (code, log) = run_job_local(script, &variables, std::path::Path::new(".")).await;
        assert_eq!(code, 0, "{log}");
        assert!(log.contains("ok"));
    }

    #[test]
    fn resolves_cache_key_from_polled_environment_and_rejects_escape() {
        let job = PollJobResponse {
            job_id: 1,
            name: "cache".into(),
            script: vec![],
            steps: None,
            image: None,
            variables: None,
            cache_key: Some("build-${CI_SHA}".into()),
            cache_paths: Some(vec!["target".into()]),
            timeout: 60,
        };
        let cache = resolved_cache(&job, &[("CI_SHA".into(), "abc".into())])
            .unwrap()
            .unwrap();
        assert_eq!(cache.0, "build-abc");
        let invalid = PollJobResponse {
            cache_paths: Some(vec!["../outside".into()]),
            ..job
        };
        assert!(resolved_cache(&invalid, &[]).is_err());
    }
}

fn job_variables(value: Option<&serde_json::Value>) -> Vec<(String, String)> {
    let mut variables = value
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
        .unwrap_or_default();
    if let Ok(path) = std::env::var("PATH") {
        variables.push(("PATH".into(), path));
    }
    if let Ok(lang) = std::env::var("LANG") {
        variables.push(("LANG".into(), lang));
    }
    variables
}

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Register {
            server,
            name,
            labels,
            save,
            auth_token,
        } => {
            let client = reqwest::Client::new();
            let labels_vec: Vec<String> = labels
                .map(|s| s.split(',').map(|s| s.trim().to_string()).collect())
                .unwrap_or_default();
            let auth_token = resolve_auth_token(auth_token)
                .context("runner registration requires --auth-token or IRONFORGE_AUTH_TOKEN")?;

            println!("Registering runner '{}' with {}...", name, server);
            let (runner_id, token) =
                register_runner(&client, &server, &name, &labels_vec, &auth_token).await?;
            println!("Runner registered successfully!");
            println!("  ID:    {}", runner_id);
            println!("  Token: {}", token);

            if save {
                let config = RunnerConfig {
                    server: Some(server),
                    runner_id: Some(runner_id),
                    token: Some(token.clone()),
                    name: Some(name),
                    labels: Some(labels_vec),
                    allow_host_execution: None,
                };
                let config_path = "~/.ironforge/runner.toml";
                save_config(config_path, &config)?;
                println!("  Config saved to {}", config_path);
            }
        }

        Commands::Run {
            server,
            name,
            labels,
            token,
            runner_id,
            auth_token,
            config,
            allow_host_execution,
        } => {
            let client = reqwest::Client::new();

            // Resolve config: CLI args > config file > defaults
            let cfg = load_config(&config);
            let resolved_server = server.as_str();
            // Host execution is opt-in; the flag or the config file can enable
            // it, and both default to off.
            let resolved_allow_host_execution = allow_host_execution
                || cfg
                    .as_ref()
                    .and_then(|c| c.allow_host_execution)
                    .unwrap_or(false);
            let (resolved_id, resolved_token, resolved_name) = match (runner_id, token, name) {
                (Some(id), Some(tok), Some(n)) => (id, tok, n),
                (Some(id), Some(tok), None) => (
                    id,
                    tok,
                    cfg.as_ref()
                        .and_then(|c| c.name.clone())
                        .unwrap_or_default(),
                ),
                _ => {
                    // Need to register
                    let cfg_name = cfg
                        .as_ref()
                        .and_then(|c| c.name.clone())
                        .unwrap_or_else(|| {
                            hostname::get().unwrap_or_else(|_| "unnamed-runner".to_string())
                        });
                    let cfg_labels = cfg
                        .as_ref()
                        .and_then(|c| c.labels.clone())
                        .unwrap_or_default();
                    let resolved_labels = labels
                        .map(|s| {
                            s.split(',')
                                .map(|s| s.trim().to_string())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or(cfg_labels);

                    println!(
                        "Registering runner '{}' with {}...",
                        cfg_name, resolved_server
                    );
                    let auth_token = resolve_auth_token(auth_token).context(
                        "runner auto-registration requires --auth-token or IRONFORGE_AUTH_TOKEN; \
                         alternatively pass --runner-id and --token",
                    )?;
                    let (id, tok) = register_runner(
                        &client,
                        resolved_server,
                        &cfg_name,
                        &resolved_labels,
                        &auth_token,
                    )
                    .await?;
                    println!("Registered! ID={}, Token={}", id, tok);

                    // Save for future runs
                    let mut updated_cfg = cfg.clone().unwrap_or_default();
                    updated_cfg.server = Some(resolved_server.to_string());
                    updated_cfg.runner_id = Some(id);
                    updated_cfg.token = Some(tok.clone());
                    updated_cfg.name = Some(cfg_name.clone());
                    updated_cfg.labels = Some(resolved_labels);
                    if save_config(&config, &updated_cfg).is_ok() {
                        println!("Config saved to {}", config);
                    }

                    (id, tok, cfg_name)
                }
            };

            println!(
                "Runner {} started (server={}, host_execution={})",
                resolved_name,
                resolved_server,
                if resolved_allow_host_execution {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            if !resolved_allow_host_execution {
                println!(
                    "  Jobs without an `image` will be refused. Pass \
                     --allow-host-execution (or set allow_host_execution = true in the \
                     runner config) to run them on this host."
                );
            }

            // Spawn heartbeat task (every 30s)
            let hb_client = client.clone();
            let hb_server = resolved_server.to_string();
            let hb_token = resolved_token.clone();
            let hb_id = resolved_id;
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    send_heartbeat(&hb_client, &hb_server, hb_id, &hb_token).await;
                }
            });

            // Main job polling loop
            loop {
                match poll_job(&client, resolved_server, resolved_id, &resolved_token).await {
                    Ok(Some(job)) => {
                        println!(
                            "→ Job #{}: {} (image={})",
                            job.job_id,
                            job.name,
                            job.image.as_deref().unwrap_or("local")
                        );

                        // Start
                        if !start_job(
                            &client,
                            resolved_server,
                            resolved_id,
                            job.job_id,
                            &resolved_token,
                        )
                        .await
                        {
                            finish_job(
                                &client,
                                resolved_server,
                                resolved_id,
                                job.job_id,
                                &resolved_token,
                                "failure",
                                -1,
                                None,
                            )
                            .await;
                            continue;
                        }

                        let workspace = match download_workspace(
                            &client,
                            resolved_server,
                            resolved_id,
                            job.job_id,
                            &resolved_token,
                        )
                        .await
                        {
                            Ok(workspace) => workspace,
                            Err(error) => {
                                let log = format!("Failed to prepare job workspace: {error}");
                                upload_log(
                                    &client,
                                    resolved_server,
                                    resolved_id,
                                    job.job_id,
                                    &resolved_token,
                                    &log,
                                )
                                .await;
                                finish_job(
                                    &client,
                                    resolved_server,
                                    resolved_id,
                                    job.job_id,
                                    &resolved_token,
                                    "failure",
                                    -1,
                                    None,
                                )
                                .await;
                                continue;
                            }
                        };

                        // Execute in the exact commit snapshot assigned by the server.
                        let mut variables = job_variables(job.variables.as_ref());
                        variables.push(("HOME".into(), workspace.to_string_lossy().into_owned()));
                        let cache = match resolved_cache(&job, &variables) {
                            Ok(cache) => cache,
                            Err(error) => {
                                let log = format!("Invalid cache configuration: {error}");
                                upload_log(
                                    &client,
                                    resolved_server,
                                    resolved_id,
                                    job.job_id,
                                    &resolved_token,
                                    &log,
                                )
                                .await;
                                finish_job(
                                    &client,
                                    resolved_server,
                                    resolved_id,
                                    job.job_id,
                                    &resolved_token,
                                    "failure",
                                    -1,
                                    None,
                                )
                                .await;
                                let _ = tokio::fs::remove_dir_all(&workspace).await;
                                continue;
                            }
                        };
                        if let Some((key, _)) = &cache {
                            if let Err(error) = restore_cache(
                                &client,
                                resolved_server,
                                resolved_id,
                                job.job_id,
                                &resolved_token,
                                key,
                                &workspace,
                            )
                            .await
                            {
                                tracing::warn!(job_id = job.job_id, %error, "cache restore failed; continuing");
                            }
                        }
                        let outcome = execute_job(
                            &job,
                            &workspace,
                            &variables,
                            resolved_allow_host_execution,
                            wait_for_job_stop(
                                &client,
                                resolved_server,
                                resolved_id,
                                job.job_id,
                                &resolved_token,
                            ),
                        )
                        .await?;
                        let Some((exit_code, log)) = outcome else {
                            finish_job(
                                &client,
                                resolved_server,
                                resolved_id,
                                job.job_id,
                                &resolved_token,
                                "canceled",
                                -1,
                                None,
                            )
                            .await;
                            let _ = tokio::fs::remove_dir_all(&workspace).await;
                            println!("  · canceled");
                            continue;
                        };

                        // Read back what the steps wrote, before the workspace
                        // is removed. Collected on failure too: an `always()`
                        // cleanup job in a later stage may still want the values
                        // the failing job managed to produce.
                        let step_outputs =
                            collect_step_outputs(&workspace, job.steps.as_deref(), job.job_id)
                                .await;

                        if exit_code == 0 {
                            if let Some((key, paths)) = &cache {
                                if let Err(error) = save_cache(
                                    &client,
                                    resolved_server,
                                    resolved_id,
                                    job.job_id,
                                    &resolved_token,
                                    key,
                                    paths,
                                    &workspace,
                                )
                                .await
                                {
                                    tracing::warn!(job_id = job.job_id, %error, "cache save failed; job remains successful");
                                }
                            }
                        }

                        // Upload log
                        upload_log(
                            &client,
                            resolved_server,
                            resolved_id,
                            job.job_id,
                            &resolved_token,
                            &log,
                        )
                        .await;

                        // Finish
                        let status = if exit_code == 0 { "success" } else { "failure" };
                        let outputs = (!step_outputs.is_empty()).then_some(&step_outputs);
                        finish_job(
                            &client,
                            resolved_server,
                            resolved_id,
                            job.job_id,
                            &resolved_token,
                            status,
                            exit_code,
                            outputs,
                        )
                        .await;

                        if let Err(error) = tokio::fs::remove_dir_all(&workspace).await {
                            tracing::warn!(job_id = job.job_id, %error, "failed to clean runner workspace");
                        }

                        println!("  ✓ {} (exit={})", status, exit_code);
                    }
                    Ok(None) => {
                        // No job available (timeout) — continue polling
                        continue;
                    }
                    Err(e) => {
                        tracing::error!("Poll error: {}", e);
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        continue;
                    }
                }
            }
        }
    }

    Ok(())
}

/// Get the system hostname via `hostname` command.
mod hostname {
    pub fn get() -> std::io::Result<String> {
        std::process::Command::new("hostname")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .map_err(std::io::Error::other)
    }
}
