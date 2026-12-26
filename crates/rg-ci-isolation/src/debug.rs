//! Runner-generated execution diagnostics. The diagnostic formatter accepts
//! no repository-controlled text, commands, environment or workspace paths.

use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Runner {
    Embedded,
    External,
}

#[derive(Clone, Copy)]
pub enum Executor {
    Shell,
    Docker,
    Disabled,
}

#[derive(Clone, Copy)]
pub enum Outcome {
    Exited(i32),
    TimedOut,
    FailedToExecute,
}

pub struct Execution {
    runner: Runner,
    executor: Executor,
    started: Instant,
    timeout_secs: u64,
}

impl Execution {
    pub fn start(runner: Runner, executor: Executor, timeout_secs: u64) -> Self {
        Self {
            runner,
            executor,
            started: Instant::now(),
            timeout_secs,
        }
    }

    /// Prefix bounded runner diagnostics to ordinary workflow output before
    /// the whole log goes through the normal redaction path.
    pub fn log(&self, outcome: Outcome, workflow_output: &str) -> String {
        let runner = match self.runner {
            Runner::Embedded => "embedded",
            Runner::External => "external",
        };
        let executor = match self.executor {
            Executor::Shell => "shell",
            Executor::Docker => "docker",
            Executor::Disabled => "disabled",
        };
        let outcome = match outcome {
            Outcome::Exited(code) => format!("exited exit_code={code}"),
            Outcome::TimedOut => "timed_out".to_string(),
            Outcome::FailedToExecute => "failed_to_execute".to_string(),
        };
        let elapsed = self.started.elapsed().as_millis();
        let mut log = format!(
            "[ifg-debug] runner={runner} executor={executor} elapsed_ms={elapsed} timeout_seconds={} outcome={outcome}",
            self.timeout_secs
        );
        if !workflow_output.is_empty() {
            log.push('\n');
            log.push_str(workflow_output);
        }
        log
    }
}
