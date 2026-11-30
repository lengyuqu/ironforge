//! Keep host children and named Docker containers tied to CI execution.

use std::io;
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::process::Command;

/// Like `Command::output`, with process-tree cleanup if the future is dropped.
pub async fn job_output(command: &mut Command) -> io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let child = command.spawn()?;
    let pid = child.id();
    let mut output = std::pin::pin!(child.wait_with_output());
    // Drop the group guard before the child future kills/reaps the leader.
    let mut cleanup = ProcessTree(pid);
    let result = output.as_mut().await;
    cleanup.0 = None;
    result
}

struct ProcessTree(Option<u32>);

impl Drop for ProcessTree {
    fn drop(&mut self) {
        let Some(pid) = self.0 else {
            return;
        };
        #[cfg(unix)]
        {
            // SAFETY: the child was spawned as leader of its own process group.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Give each invocation a name so cleanup cannot remove a job's next attempt.
pub fn container_name(job_id: i64) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("ironforge-job-{job_id}-{}-{attempt}", std::process::id())
}

/// Stopping the attached Docker CLI is insufficient to stop its container.
pub async fn remove_container(name: &str) -> bool {
    let mut command = Command::new("docker");
    command.args(["rm", "-f", name]).kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(5), command.output()).await {
        Ok(Ok(output)) if output.status.success() => return true,
        Ok(Ok(output)) if String::from_utf8_lossy(&output.stderr).contains("No such container") => {
            return true;
        }
        Ok(Ok(output)) => {
            tracing::warn!(container = name, status = %output.status, "could not remove stopped CI container");
        }
        Ok(Err(error)) => {
            tracing::warn!(container = name, %error, "could not remove stopped CI container")
        }
        Err(_) => tracing::warn!(container = name, "timed out removing stopped CI container"),
    }
    false
}
