//! Gitea Actions / GitHub Actions workflow compatibility layer.
//!
//! Parses `.gitea/workflows/*.yml` (GitHub Actions-compatible format) and
//! translates them into IronForge's internal `CiConfig` model.
//!
//! Supported features:
//! - `on: push`, `on: pull_request` triggers with branch filtering
//! - `jobs.<id>.runs-on` → runner tags
//! - `jobs.<id>.steps[].run` → script commands
//! - `jobs.<id>.steps[].uses` → `actions/checkout` is implicit, `actions/cache`
//!   maps to a native cache, `composite` Actions are expanded into plain steps,
//!   and everything else is rejected (node/docker Actions need the `actions-v1`
//!   runner that ADR-0001 defines but this tree does not implement yet)
//! - `jobs.<id>.container.image` → Docker image
//! - `jobs.<id>.env` → environment variables
//! - `jobs.<id>.needs` → stage ordering (implicit via dependency graph)
//! - Repository-local reusable workflows with `on: workflow_call`, inputs, inherited secrets, and dependency rewriting
//! - Basic `${{ }}` expression substitution

use anyhow::{Context, Result};
use rg_core::yaml::Value as YamlValue;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::action_fetch::{
    is_builtin_action, ActionError, ActionErrorKind, ActionFetcher, ActionFileSource,
    ActionManifest, ActionOutput, ActionRuns, ACTIONS_V1_CAPABILITY, MAX_COMPOSITE_DEPTH,
};
use crate::condition;
use crate::config::{CacheConfig, CiConfig, ConcurrencyConfig, JobConfig};

/// A parsed Gitea Actions workflow file.
#[derive(Debug, Clone, Deserialize)]
pub struct GiteaWorkflow {
    /// Workflow name (optional, defaults to filename).
    pub name: Option<String>,

    /// Event triggers.
    pub on: WorkflowTriggers,

    /// Job definitions.
    pub jobs: HashMap<String, GiteaJob>,

    /// Concurrency control (optional).
    pub concurrency: Option<GiteaConcurrency>,

    /// Workflow-level environment variables.
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// Workflow trigger definitions.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum WorkflowTriggers {
    /// Simple trigger: `on: push`
    Simple(String),
    /// Events with optional filters: `on: { push: { branches: [main] }, pull_request: }`
    Single(Box<WorkflowTriggerSingle>),
    /// Array of event names: `on: [push, pull_request]`
    Array(Vec<String>),
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowTriggerSingle {
    #[serde(default, deserialize_with = "deserialize_event_filter")]
    pub push: Option<EventFilter>,
    #[serde(default, deserialize_with = "deserialize_event_filter")]
    pub pull_request: Option<EventFilter>,
    #[serde(rename = "pull_request_target")]
    pub pull_request_target: Option<EventFilter>,
    pub schedule: Option<Vec<ScheduleTrigger>>,
    #[serde(default, deserialize_with = "deserialize_present_yaml")]
    pub workflow_dispatch: Option<YamlValue>,
    #[serde(default, deserialize_with = "deserialize_present_yaml")]
    pub workflow_call: Option<YamlValue>,
}

/// Event filter with optional branch/tag/path filtering.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct EventFilter {
    pub branches: Option<Vec<String>>,
    #[serde(rename = "branches-ignore")]
    pub branches_ignore: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    #[serde(rename = "tags-ignore")]
    pub tags_ignore: Option<Vec<String>>,
    pub paths: Option<Vec<String>>,
    #[serde(rename = "paths-ignore")]
    pub paths_ignore: Option<Vec<String>>,
}

/// Schedule trigger with cron expression.
#[derive(Debug, Clone, Deserialize)]
pub struct ScheduleTrigger {
    pub cron: String,
}

/// A Gitea Actions job definition.
#[derive(Debug, Clone, Deserialize)]
pub struct GiteaJob {
    /// Reusable workflow invocation. Repository-local workflow files are
    /// expanded before conversion; remote targets remain unsupported.
    pub uses: Option<String>,

    /// Inputs passed to a local reusable workflow.
    #[serde(default)]
    pub with: HashMap<String, String>,

    /// Reusable-workflow secret declaration (`inherit` is accepted implicitly
    /// because repository secrets are already scoped to every job).
    pub secrets: Option<YamlValue>,
    /// Runner label (e.g., `ubuntu-latest`, `self-hosted`).
    #[serde(rename = "runs-on")]
    pub runs_on: Option<YamlValue>,

    /// Job steps.
    #[serde(default)]
    pub steps: Vec<GiteaStep>,

    /// Container specification.
    pub container: Option<GiteaContainer>,

    /// Job-level environment variables.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Dependencies (job names that must complete before this job).
    #[serde(default, deserialize_with = "deserialize_optional_string_or_vec")]
    pub needs: Option<Vec<String>>,

    /// Job condition (if expression).
    #[serde(rename = "if")]
    pub condition: Option<String>,

    /// Job timeout in minutes.
    #[serde(rename = "timeout-minutes")]
    pub timeout_minutes: Option<u64>,

    #[serde(rename = "continue-on-error", default)]
    pub continue_on_error: bool,

    /// Deployment environment, either a name or `{ name, url }` mapping.
    pub environment: Option<YamlValue>,

    /// Matrix expansion compatible with `strategy.matrix`.
    pub strategy: Option<GiteaStrategy>,

    /// Job outputs: `name` → expression (usually `steps.<id>.outputs.<name>`),
    /// resolved from completed steps when dependent jobs are evaluated.
    #[serde(default)]
    pub outputs: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GiteaStrategy {
    #[serde(default)]
    pub matrix: std::collections::BTreeMap<String, Vec<YamlValue>>,
}

/// A step within a Gitea Actions job.
#[derive(Debug, Clone, Deserialize)]
pub struct GiteaStep {
    /// Step identifier, the `id` a later step refers to as
    /// `steps.<id>.outputs.*`.
    pub id: Option<String>,

    /// Step name (optional).
    pub name: Option<String>,

    /// The action to use (e.g., `actions/checkout@v4`).
    #[serde(rename = "uses")]
    pub uses: Option<String>,

    /// Shell command to run.
    pub run: Option<String>,

    /// Shell to use (default: bash).
    pub shell: Option<String>,

    /// Step-level environment variables.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Step condition.
    #[serde(rename = "if")]
    pub condition: Option<String>,

    /// Input parameters for the action.
    #[serde(default)]
    pub with: HashMap<String, String>,
}

/// Container specification for a job.
#[derive(Debug, Clone, Deserialize)]
pub struct GiteaContainer {
    /// Docker image.
    pub image: String,

    /// Container options.
    pub options: Option<String>,

    /// Environment variables for the container.
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// Concurrency configuration (Gitea Actions format).
#[derive(Debug, Clone, Deserialize)]
pub struct GiteaConcurrency {
    pub group: String,
    #[serde(rename = "cancel-in-progress")]
    pub cancel_in_progress: Option<bool>,
}

/// Context for workflow expression evaluation.
pub struct WorkflowContext {
    pub ref_name: String,
    pub sha: String,
    pub event: String,
    pub repo_owner: String,
    pub repo_name: String,
}

impl GiteaWorkflow {
    /// Parse a Gitea Actions workflow YAML string.
    pub fn parse(yaml: &str) -> Result<Self> {
        let wf: GiteaWorkflow = rg_core::yaml::from_str(yaml)?;
        Ok(wf)
    }

    pub fn expand_local_reusable_workflows(
        &self,
        sources: &HashMap<String, String>,
    ) -> Result<Self> {
        let mut stack = Vec::new();
        let mut expanded = self.clone();
        expanded.jobs = expand_reusable_jobs(self, sources, 0, &mut stack)?;
        Ok(expanded)
    }

    /// Expand `composite` third-party Actions into the steps that invoke them.
    ///
    /// This is the only third-party Action support in this tree: it is a pure
    /// YAML-to-YAML transformation, so it does not move any execution onto the
    /// IronForge host. `node*` and `docker` Actions (and unknown runtimes) are
    /// refused here, because running them needs the `actions-v1` runner that
    /// ADR-0001 describes but this tree does not implement.
    ///
    /// Rules:
    /// - the Action's `inputs` defaults are overridden by the calling step's
    ///   `with`; `${{ inputs.x }}` and `${{ github.action_path }}` are replaced
    ///   in the child step's `run`, `env` and `with`;
    /// - nested `uses` are expanded recursively, up to
    ///   [`MAX_COMPOSITE_DEPTH`]; a cycle or a sixth level is an error;
    /// - when the calling step has an `id`, its inner step ids are namespaced
    ///   with `<id>.` and the composite's `outputs` are published by a
    ///   generated step that keeps the caller's `id`;
    /// - expanded steps keep their order in the job.
    ///
    /// Requires [`ActionFetcher`] because a `uses` must be read before it can
    /// be classified; nothing is executed and no file is written outside the
    /// Action cache.
    pub fn expand_composite_actions(&mut self, fetcher: &ActionFetcher) -> Result<()> {
        // Sorted so that a workflow with several bad Actions reports the same
        // one on every run. Expansion runs on a copy so a failure leaves the
        // caller's workflow untouched.
        let mut job_names = self.jobs.keys().cloned().collect::<Vec<_>>();
        job_names.sort();
        let mut jobs = self.jobs.clone();
        for job_name in job_names {
            let Some(job) = jobs.get_mut(&job_name) else {
                continue;
            };
            let mut expander = CompositeExpander {
                fetcher,
                stack: Vec::new(),
                mappings: Vec::new(),
            };
            let mut expanded = Vec::new();
            for step in &job.steps {
                expander
                    .expand(None, step.clone(), 1, &mut expanded)
                    .with_context(|| format!("job '{job_name}'"))?;
            }
            expander.apply_output_mappings(&mut expanded)?;
            job.steps = expanded;
        }
        self.jobs = jobs;
        Ok(())
    }

    fn is_reusable(&self) -> bool {
        match &self.on {
            WorkflowTriggers::Simple(name) => name == "workflow_call",
            WorkflowTriggers::Array(names) => names.iter().any(|name| name == "workflow_call"),
            WorkflowTriggers::Single(trigger) => trigger.workflow_call.is_some(),
        }
    }

    /// Reject workflows that would otherwise appear successful after silently
    /// dropping an action step. IronForge's native `.ironforge-ci.yml` format
    /// is the supported escape hatch for commands that do not have an Actions
    /// runtime.
    pub fn validate_supported_actions(&self) -> Result<()> {
        let mut unsupported = self
            .jobs
            .iter()
            .flat_map(|(job_name, job)| {
                job.steps.iter().filter_map(move |step| {
                    step.uses
                        .as_deref()
                        .filter(|uses| {
                            !uses.starts_with("actions/checkout@")
                                && !uses.starts_with("actions/cache@")
                        })
                        .map(|uses| format!("{job_name}: {uses}"))
                })
            })
            .collect::<Vec<_>>();
        unsupported.extend(self.jobs.iter().filter_map(|(job_name, job)| {
            job.uses
                .as_ref()
                .map(|uses| format!("{job_name}: reusable workflow {uses}"))
        }));
        unsupported.extend(self.jobs.iter().flat_map(|(job_name, job)| {
            let job_condition = job
                .condition
                .as_deref()
                .filter(|condition| !supported_condition(condition, true))
                .map(|condition| format!("{job_name}: unsupported job condition {condition}"));
            let step_conditions = job.steps.iter().filter_map(move |step| {
                step.condition
                    .as_deref()
                    .filter(|condition| {
                        !supported_condition(condition, false)
                            || (step.uses.is_some() && condition::needs_runtime(condition))
                    })
                    .map(|condition| format!("{job_name}: unsupported step condition {condition}"))
            });
            job_condition.into_iter().chain(step_conditions)
        }));
        if unsupported.is_empty() {
            Ok(())
        } else {
            anyhow::bail!(
                "unsupported action step(s): {}. Actions other than `actions/checkout`, \
`actions/cache` and composite actions require an {ACTIONS_V1_CAPABILITY} runner, which is not \
implemented. Convert them to run: commands or use .ironforge-ci.yml",
                unsupported.join(", ")
            )
        }
    }

    /// Check if this workflow should run for the given event and ref.
    /// In the map form, a present key with a null value matches without filters.
    pub fn matches_event(&self, event: &str, ref_name: &str, default_branch: &str) -> bool {
        match &self.on {
            WorkflowTriggers::Simple(name) => name.as_str() == event,
            WorkflowTriggers::Array(names) => names.iter().any(|n| n.as_str() == event),
            WorkflowTriggers::Single(trigger) => {
                let WorkflowTriggerSingle {
                    push,
                    pull_request,
                    pull_request_target: _,
                    schedule: _,
                    workflow_dispatch,
                    workflow_call: _,
                } = trigger.as_ref();
                match event {
                    "push" => {
                        if let Some(filter) = push {
                            ref_matches_filter(ref_name, filter, default_branch)
                        } else {
                            false
                        }
                    }
                    "pull_request" | "merge_group" => {
                        if let Some(filter) = pull_request {
                            // `branches` filters target the base branch, not the head ref.
                            // In production only `merge_group` reaches this arm, and its
                            // ref is `refs/merge-queue/<id>`, so this collapses to `default_branch`.
                            let base_ref = format!("refs/heads/{default_branch}");
                            ref_matches_filter(&base_ref, filter, default_branch)
                        } else {
                            false
                        }
                    }
                    // A manual dispatch runs the workflow the caller named,
                    // whatever branch filters `push` or `pull_request` declare:
                    // the event is the human asking, not a ref moving. Without
                    // this arm `on: workflow_dispatch` could never run at all.
                    "workflow_dispatch" => workflow_dispatch.is_some(),
                    _ => false,
                }
            }
        }
    }

    /// Convert this workflow into an IronForge `CiConfig`.
    ///
    /// The conversion:
    /// - Groups jobs by their dependency order (needs) into stages
    /// - Extracts `run` commands from steps into `script`
    /// - Maps `runs-on` labels to `tags`
    /// - Translates `container.image` to `image`
    pub fn to_ci_config(&self, ctx: &WorkflowContext) -> Result<CiConfig> {
        self.to_ci_config_with_inputs(ctx, &HashMap::new())
    }

    /// Same conversion, with the values a manual dispatch supplied for
    /// `on.workflow_dispatch.inputs`.
    ///
    /// The values are *not* spliced into the script text. Each one becomes a
    /// declared job variable (`INPUT_<NAME>`), which the runner exports into
    /// the job environment; the only textual substitution is the
    /// `${{ inputs.x }}` -> `${INPUT_X}` rewrite that already applies to
    /// `${{ secrets.x }}`. A value therefore cannot become shell syntax, and a
    /// job that never mentions the input never sees it.
    pub fn to_ci_config_with_inputs(
        &self,
        ctx: &WorkflowContext,
        inputs: &HashMap<String, String>,
    ) -> Result<CiConfig> {
        let mut job_configs: HashMap<String, JobConfig> = HashMap::new();
        let job_stages = job_stages(&self.jobs)?;
        let max_stage = job_stages.values().copied().max().unwrap_or_default();
        let stages = (0..=max_stage)
            .map(|stage| format!("stage-{stage}"))
            .collect();

        // Convert each job
        for (name, job) in &self.jobs {
            // Keep declarations alongside the executable script so both
            // runners can collect the output of an id-bearing step.
            let declared_steps: Vec<crate::config::StepConfig> = job
                .steps
                .iter()
                .map(|step| crate::config::StepConfig {
                    id: step.id.clone(),
                    name: step.name.clone(),
                    run: step.run.clone(),
                    uses: step.uses.clone(),
                    condition: step.condition.clone(),
                    env: step.env.clone(),
                    with: step.with.clone(),
                })
                .collect();
            // GitHub's default bash invocation is fail-fast; preserving this
            // prevents a later successful step from masking an earlier failure.
            let mut script: Vec<String> = vec!["set -e".into()];
            let runtime_steps = job.steps.iter().any(|step| {
                step.condition
                    .as_deref()
                    .is_some_and(condition::needs_runtime)
                    || step.run.as_deref().is_some_and(contains_output_expression)
                    || step
                        .env
                        .values()
                        .any(|value| contains_output_expression(value))
            });
            if runtime_steps {
                script.push("ironforge_job_status=0".into());
                script.push(READ_STEP_OUTPUT.into());
            }
            let output_files = job
                .steps
                .iter()
                .enumerate()
                .filter(|(_, step)| step.id.is_some())
                .map(|(index, _)| format!(".ironforge-outputs/step-{index}.outputs"))
                .collect::<Vec<_>>();
            if !output_files.is_empty() {
                script.push(format!(
                    "mkdir -p .ironforge-outputs; rm -f {}",
                    output_files.join(" ")
                ));
            }
            let mut job_vars: HashMap<String, String> = HashMap::new();
            let mut cache = None;

            // Copy workflow-level env
            for (k, v) in &self.env {
                job_vars.insert(k.clone(), substitute_expr(v, name, &self.env, &job.env));
            }
            // Copy job-level env
            for (k, v) in &job.env {
                job_vars.insert(k.clone(), substitute_expr(v, name, &self.env, &job.env));
            }
            // Dispatch inputs, as the environment variables a job reads.
            //
            // Written after the declared env so a workflow cannot shadow them
            // by declaring `env: { INPUT_FOO: ... }`, and prefixed so they can
            // never collide with a secret or a built-in CI variable.
            for (input, value) in inputs {
                job_vars.insert(
                    rg_core::ci::workflow_inputs::input_env_name(input),
                    value.clone(),
                );
            }

            if let Some(uses) = &job.uses {
                script.push(format!(
                    "echo \"IronForge does not support reusable workflow '{}'; use explicit jobs or .ironforge-ci.yml\" >&2; exit 78",
                    uses
                ));
            }

            // Process steps
            let mut has_checkout = false;
            for (step_index, step) in job.steps.iter().enumerate() {
                if let Some(condition) = step
                    .condition
                    .as_deref()
                    .filter(|condition| !condition::needs_runtime(condition))
                {
                    let mut condition_variables = job_vars.clone();
                    for (name, value) in &step.env {
                        condition_variables.insert(
                            name.clone(),
                            substitute_expr(value, name, &self.env, &job.env),
                        );
                    }
                    let context = actions_condition_context(ctx, &condition_variables);
                    if !crate::condition::evaluate_condition(condition, &context).unwrap_or(false) {
                        continue;
                    }
                }
                // Handle `uses: actions/checkout@vX` — implicit in IronForge, skip
                if let Some(ref uses) = step.uses {
                    if uses.starts_with("actions/checkout") {
                        has_checkout = true;
                        continue;
                    }
                    if uses.starts_with("actions/cache@") {
                        if let (Some(path), Some(key)) =
                            (step.with.get("path"), step.with.get("key"))
                        {
                            let paths = path
                                .lines()
                                .map(str::trim)
                                .filter(|path| !path.is_empty())
                                .map(str::to_owned)
                                .collect::<Vec<_>>();
                            cache = Some(CacheConfig {
                                key: substitute_expr(key, name, &self.env, &job_vars),
                                paths,
                            });
                        } else {
                            script.push("echo \"actions/cache requires both 'path' and 'key'\" >&2; exit 78".into());
                        }
                        continue;
                    }
                    // Direct callers should still fail visibly even if they
                    // skipped `validate_supported_actions`.
                    script.push(format!(
                        "echo \"IronForge does not support action '{}'; it needs an {} runner, which is not implemented. Use run: or .ironforge-ci.yml\" >&2; exit 78",
                        uses, ACTIONS_V1_CAPABILITY
                    ));
                    continue;
                }

                // Handle `run:` commands
                if let Some(ref run_cmd) = step.run {
                    let mut commands = Vec::new();
                    // Copy step-level env
                    for (k, v) in &step.env {
                        let expanded = substitute_expr(v, name, &self.env, &job_vars);
                        commands.push(format!("export {}={}", k, expanded));
                    }

                    // Substitute expressions in the command
                    let expanded_cmd = substitute_expr(run_cmd, name, &self.env, &job_vars);
                    // A step with an `id` may produce outputs; give it a file to
                    // write them into. The path is index-based so the runner can
                    // read it back without knowing the id, and the index is the
                    // step's position in the *workflow*, not in this script —
                    // steps skipped by their `if` still occupy their index,
                    // which keeps server and runner in agreement.
                    //
                    // Steps without an id get nothing: nothing can reference
                    // them, and adding the export would change the flattened
                    // script of every existing workflow for no benefit.
                    if step.id.is_some() {
                        // A workspace-relative path: the runner mounts the
                        // workspace into the container at `/workspace`, so the
                        // same relative path resolves on the host afterwards
                        // and the file survives without a `docker cp`.
                        commands.push(format!(
                            "export GITHUB_OUTPUT=\"$PWD/.ironforge-outputs/step-{step_index}.outputs\""
                        ));
                    }
                    commands.push(expanded_cmd);
                    if runtime_steps {
                        let mut condition_variables = job_vars.clone();
                        condition_variables.extend(step.env.clone());
                        let context = actions_condition_context(ctx, &condition_variables);
                        script.push(compile_runtime_step(
                            &commands,
                            step.condition
                                .as_deref()
                                .filter(|condition| condition::needs_runtime(condition)),
                            &job.steps[..step_index],
                            &context,
                        ));
                    } else {
                        script.extend(commands);
                    }
                }
            }
            if runtime_steps {
                script.push("exit \"$ironforge_job_status\"".into());
            }

            // If no checkout step was found, add a comment
            if !has_checkout && !script.is_empty() {
                script.insert(
                    0,
                    "# [IronForge] Repository is already checked out at /workspace".to_string(),
                );
            }

            // Determine tags from runs-on
            let tags = match &job.runs_on {
                Some(YamlValue::String(s)) => Some(vec![s.clone()]),
                Some(YamlValue::Array(arr)) => {
                    let tags: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect();
                    if tags.is_empty() {
                        None
                    } else {
                        Some(tags)
                    }
                }
                _ => None,
            };

            let stage_name = format!("stage-{}", job_stages[name.as_str()]);

            job_configs.insert(
                name.clone(),
                JobConfig {
                    steps: (!declared_steps.is_empty()).then(|| declared_steps.clone()),
                    workflow: Some(rg_db::ops::pipeline_ops::WorkflowJob {
                        workflow: String::new(),
                        name: name.clone(),
                        needs: job.needs.clone().unwrap_or_default(),
                        outputs: job.outputs.clone(),
                    }),
                    stage: Some(stage_name),
                    script,
                    image: job.container.as_ref().map(|c| c.image.clone()),
                    only: None, // filtering is done at trigger time
                    variables: if job_vars.is_empty() {
                        None
                    } else {
                        Some(job_vars)
                    },
                    when: None,
                    condition: job.condition.clone(),
                    environment: job.environment.as_ref().and_then(environment_name),
                    allow_failure: Some(job.continue_on_error),
                    timeout_seconds: job
                        .timeout_minutes
                        .map(|minutes| minutes.saturating_mul(60)),
                    tags,
                    matrix: job.strategy.as_ref().map(|strategy| {
                        strategy
                            .matrix
                            .iter()
                            .map(|(key, values)| {
                                let values = values.iter().filter_map(yaml_scalar_string).collect();
                                (key.clone(), values)
                            })
                            .collect()
                    }),
                    cache,
                },
            );
        }

        Ok(CiConfig {
            stages: Some(stages),
            concurrency: self.concurrency.as_ref().map(|c| ConcurrencyConfig {
                group: c.group.clone(),
                cancel_in_progress: c.cancel_in_progress.unwrap_or(false),
            }),
            jobs: job_configs,
        })
    }
}

/// A composite Action invocation whose declared `outputs` still need to be
/// published on the calling step.
struct PendingOutputMapping {
    /// Position of the generated publishing step in the job's final step list.
    index: usize,
    /// The calling step's `id`; also the namespace of its inner step ids.
    parent_id: String,
    /// The original `uses:`, for error messages.
    reference: String,
    outputs: BTreeMap<String, ActionOutput>,
}

/// Walks one job's steps and replaces composite Actions with their steps.
struct CompositeExpander<'a> {
    fetcher: &'a ActionFetcher,
    /// `(identity, uses)` of the Actions currently being expanded. The `uses`
    /// string is what the error message shows; the identity is what detects a
    /// cycle, so two paths to the same directory still count as one Action.
    stack: Vec<(String, String)>,
    mappings: Vec<PendingOutputMapping>,
}

fn action_error(kind: ActionErrorKind, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(ActionError::new(kind, message))
}

fn unsupported_action(uses: &str, runtime: &str) -> anyhow::Error {
    action_error(
        ActionErrorKind::Unsupported,
        format!(
            "action '{uses}' runs with '{runtime}'; JavaScript, Docker and unknown-runtime actions \
require an {ACTIONS_V1_CAPABILITY} runner, which is not implemented. Use a run: step or a \
composite action instead"
        ),
    )
}

impl CompositeExpander<'_> {
    fn expand(
        &mut self,
        parent: Option<&dyn ActionFileSource>,
        step: GiteaStep,
        depth: usize,
        out: &mut Vec<GiteaStep>,
    ) -> Result<()> {
        let Some(uses) = step.uses.clone() else {
            out.push(step);
            return Ok(());
        };
        // checkout/cache keep their built-in adapters at every nesting level.
        if is_builtin_action(&uses) {
            out.push(step);
            return Ok(());
        }
        if depth > MAX_COMPOSITE_DEPTH {
            return Err(action_error(
                ActionErrorKind::DepthLimit,
                format!(
                    "composite action nesting exceeds the maximum depth of \
{MAX_COMPOSITE_DEPTH} while expanding '{uses}'"
                ),
            ));
        }

        let resolved = match parent {
            Some(source) => self.fetcher.resolve_within(source, &uses)?,
            None => self.fetcher.resolve(&uses)?,
        };
        if self
            .stack
            .iter()
            .any(|(identity, _)| identity == &resolved.identity)
        {
            let mut chain = self
                .stack
                .iter()
                .map(|(_, uses)| uses.as_str())
                .collect::<Vec<_>>();
            chain.push(uses.as_str());
            return Err(action_error(
                ActionErrorKind::Cycle,
                format!(
                    "composite action cycle detected: {} -> {uses}",
                    chain.join(" -> ")
                ),
            ));
        }

        let ActionManifest {
            inputs: declared_inputs,
            outputs: declared_outputs,
            runs,
            ..
        } = resolved.manifest;
        match runs {
            ActionRuns::Node { using } | ActionRuns::Other { using } => {
                Err(unsupported_action(&uses, &using))
            }
            ActionRuns::Docker { image } => Err(unsupported_action(&uses, &image)),
            ActionRuns::Composite { steps } => {
                let call = InstantiatedAction::new(&step, &declared_inputs, &resolved.action_path);
                self.stack.push((resolved.identity.clone(), uses.clone()));
                for child in steps {
                    self.expand(
                        Some(resolved.child_source.as_ref()),
                        call.instantiate(child),
                        depth + 1,
                        out,
                    )?;
                }
                self.stack.pop();

                // Nothing can reference the outputs without an `id`, so an
                // anonymous invocation gets no publishing step.
                if !declared_outputs.is_empty() {
                    if let Some(parent_id) = step.id.clone() {
                        let index = out.len();
                        out.push(GiteaStep {
                            id: Some(parent_id.clone()),
                            name: step.name.clone(),
                            uses: None,
                            run: Some(String::new()),
                            shell: Some("bash".to_string()),
                            env: HashMap::new(),
                            condition: step.condition.clone(),
                            with: HashMap::new(),
                        });
                        self.mappings.push(PendingOutputMapping {
                            index,
                            parent_id,
                            reference: uses,
                            outputs: declared_outputs,
                        });
                    }
                }
                Ok(())
            }
        }
    }

    /// Fill each generated publishing step with the shell that copies a child
    /// step's `$GITHUB_OUTPUT` entry into the caller's output file.
    ///
    /// Step indices are the positions in the final step list, which is exactly
    /// what `to_ci_config` uses when it points `GITHUB_OUTPUT` at
    /// `.ironforge-outputs/step-<index>.outputs`.
    fn apply_output_mappings(&self, steps: &mut [GiteaStep]) -> Result<()> {
        for mapping in &self.mappings {
            let mut script = String::new();
            for (name, output) in &mapping.outputs {
                if !is_safe_output_name(name) {
                    return Err(action_error(
                        ActionErrorKind::ManifestInvalid,
                        format!(
                            "composite action '{}' declares an output name '{name}' that cannot be \
published safely",
                            mapping.reference
                        ),
                    ));
                }
                let Some(value) = output.value.as_deref() else {
                    return Err(action_error(
                        ActionErrorKind::ManifestInvalid,
                        format!(
                            "composite action '{}' declares output '{name}' without a value",
                            mapping.reference
                        ),
                    ));
                };
                let Some((inner_id, inner_output)) = parse_step_output_expression(value) else {
                    return Err(action_error(
                        ActionErrorKind::ManifestInvalid,
                        format!(
                            "composite action '{}' output '{name}' uses unsupported value '{value}'; \
only ${{{{ steps.<id>.outputs.<name> }}}} is supported",
                            mapping.reference
                        ),
                    ));
                };
                if !is_safe_output_name(&inner_output) {
                    return Err(action_error(
                        ActionErrorKind::ManifestInvalid,
                        format!(
                            "composite action '{}' output '{name}' refers to an output name that \
cannot be published safely",
                            mapping.reference
                        ),
                    ));
                }
                let namespaced = format!("{}.{inner_id}", mapping.parent_id);
                let index = steps
                    .iter()
                    .position(|step| step.id.as_deref() == Some(namespaced.as_str()))
                    .or_else(|| {
                        steps
                            .iter()
                            .position(|step| step.id.as_deref() == Some(inner_id.as_str()))
                    })
                    .ok_or_else(|| {
                        action_error(
                            ActionErrorKind::ManifestInvalid,
                            format!(
                                "composite action '{}' output '{name}' refers to step '{inner_id}', \
which was not expanded",
                                mapping.reference
                            ),
                        )
                    })?;
                script.push_str(&format!(
                    "printf '%s\\n' '{name}<<IRONFORGE_COMPOSITE_OUTPUT' >> \"$GITHUB_OUTPUT\"\n\
sed -n 's/^{inner_output}=//p' \".ironforge-outputs/step-{index}.outputs\" >> \"$GITHUB_OUTPUT\"\n\
printf '%s\\n' 'IRONFORGE_COMPOSITE_OUTPUT' >> \"$GITHUB_OUTPUT\"\n"
                ));
            }
            if let Some(step) = steps.get_mut(mapping.index) {
                step.run = Some(script);
            }
        }
        Ok(())
    }
}

/// The caller-side view of one composite invocation.
struct InstantiatedAction<'a> {
    inputs: HashMap<String, String>,
    action_path: &'a str,
    caller: &'a GiteaStep,
    /// `<caller id>.` when the caller has an id. Gitea scopes step ids to the
    /// job, so two invocations of the same Action would otherwise collide.
    id_prefix: Option<String>,
}

impl<'a> InstantiatedAction<'a> {
    fn new(
        caller: &'a GiteaStep,
        declared: &BTreeMap<String, crate::action_fetch::ActionInput>,
        action_path: &'a str,
    ) -> Self {
        // Defaults first, then the caller's `with` — GitHub's precedence.
        let mut inputs = declared
            .iter()
            .map(|(name, input)| (name.clone(), input.default.clone().unwrap_or_default()))
            .collect::<HashMap<_, _>>();
        for (name, value) in &caller.with {
            inputs.insert(name.clone(), value.clone());
        }
        Self {
            inputs,
            action_path,
            caller,
            id_prefix: caller.id.as_ref().map(|id| format!("{id}.")),
        }
    }

    fn instantiate(&self, child: GiteaStep) -> GiteaStep {
        let substitute =
            |text: &str| substitute_action_expressions(text, &self.inputs, self.action_path);
        let id = match (&self.id_prefix, child.id) {
            (Some(prefix), Some(id)) => Some(format!("{prefix}{id}")),
            (_, id) => id,
        };
        let mut env = self.caller.env.clone();
        for (key, value) in &child.env {
            env.insert(key.clone(), substitute(value));
        }
        // GitHub exposes inputs as `INPUT_<NAME>` too; a composite that uses
        // shell-style access keeps working. Only values that survive the
        // converter's unquoted `export K=V` line are injected — anything with a
        // space or shell metacharacter would turn the generated script into a
        // syntax error, and quoting here would change how `$VAR` in an existing
        // `env:` value expands. Textual `${{ inputs.x }}` substitution in `run`
        // already covers those values.
        for (key, value) in &self.inputs {
            if !is_safe_env_value(value) {
                continue;
            }
            env.entry(format!(
                "INPUT_{}",
                key.to_ascii_uppercase().replace('-', "_")
            ))
            .or_insert_with(|| value.clone());
        }
        GiteaStep {
            id,
            name: child.name,
            uses: child.uses,
            run: child.run.map(|run| substitute(&run)),
            shell: child.shell,
            env,
            condition: combine_conditions(
                self.caller.condition.as_deref(),
                child.condition.as_deref(),
            ),
            with: child
                .with
                .into_iter()
                .map(|(key, value)| (key, substitute(&value)))
                .collect(),
        }
    }
}

/// Replace `${{ inputs.x }}` and `${{ github.action_path }}` with literal
/// values. Any input the caller and manifest left unset becomes empty, which is
/// GitHub's behaviour.
fn substitute_action_expressions(
    text: &str,
    inputs: &HashMap<String, String>,
    action_path: &str,
) -> String {
    let mut result = text
        .replace("${{ github.action_path }}", action_path)
        .replace("${{github.action_path}}", action_path);
    for (name, value) in inputs {
        for pattern in [
            format!("${{{{ inputs.{name} }}}}"),
            format!("${{{{inputs.{name}}}}}"),
            format!("${{{{ inputs['{name}'] }}}}"),
            format!("${{{{ inputs[\"{name}\"] }}}}"),
        ] {
            result = result.replace(&pattern, value);
        }
    }
    replace_context_expression(result, "inputs", |_| String::new())
}

fn combine_conditions(parent: Option<&str>, child: Option<&str>) -> Option<String> {
    match (parent, child) {
        (Some(parent), Some(child)) => Some(format!("({parent}) && ({child})")),
        (Some(parent), None) => Some(parent.to_string()),
        (None, child) => child.map(str::to_string),
    }
}

/// `${{ steps.<id>.outputs.<name> }}` → `(id, name)`.
fn parse_step_output_expression(expression: &str) -> Option<(String, String)> {
    let inner = expression
        .trim()
        .strip_prefix("${{")?
        .strip_suffix("}}")?
        .trim();
    let rest = inner.strip_prefix("steps.")?;
    let (id, output) = rest.split_once(".outputs.")?;
    if id.is_empty() || output.is_empty() || output.contains('.') {
        return None;
    }
    let valid = |value: &str| {
        value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    };
    (valid(id) && valid(output)).then(|| (id.to_string(), output.to_string()))
}

fn is_safe_output_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Whether a value can be emitted as `export NAME=value` without breaking the
/// generated script. See the `INPUT_*` injection in `InstantiatedAction`.
fn is_safe_env_value(value: &str) -> bool {
    value.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '-' | '.' | '/' | ':' | '@' | '+' | ',' | '=')
    })
}

fn environment_name(value: &YamlValue) -> Option<String> {
    match value {
        YamlValue::String(name) => Some(name.clone()),
        YamlValue::Object(mapping) => mapping
            .get("name")
            .and_then(YamlValue::as_str)
            .map(str::to_string),
        _ => None,
    }
}

fn job_stages(jobs: &HashMap<String, GiteaJob>) -> Result<HashMap<&str, usize>> {
    let mut job_names: Vec<_> = jobs.keys().map(String::as_str).collect();
    job_names.sort_unstable();

    let mut stages = HashMap::<_, usize>::with_capacity(jobs.len());
    let mut prerequisites_left = HashMap::with_capacity(jobs.len());
    let mut dependents = HashMap::<&str, Vec<&str>>::new();
    let mut ready = VecDeque::new();
    for &name in &job_names {
        let needs = jobs[name].needs.as_deref().unwrap_or_default();
        for dependency in needs {
            if dependency == name {
                anyhow::bail!("job '{name}' cannot depend on itself in needs");
            }
            if !jobs.contains_key(dependency) {
                anyhow::bail!("job '{name}' has unknown needs dependency '{dependency}'");
            }
            dependents.entry(dependency).or_default().push(name);
        }

        stages.insert(name, 0);
        prerequisites_left.insert(name, needs.len());
        if needs.is_empty() {
            ready.push_back(name);
        }
    }

    // A job reaches the queue when every prerequisite has a stage. Its
    // own stage follows the latest of those prerequisites.
    while let Some(name) = ready.pop_front() {
        let next_stage = stages[name] + 1;
        for &dependent in dependents.get(name).into_iter().flatten() {
            let stage = stages.get_mut(dependent).expect("known job");
            *stage = (*stage).max(next_stage);
            let count = prerequisites_left.get_mut(dependent).expect("known job");
            *count -= 1;
            if *count == 0 {
                ready.push_back(dependent);
            }
        }
    }

    job_names.retain(|name| prerequisites_left[name] != 0);
    if !job_names.is_empty() {
        anyhow::bail!(
            "cyclic needs dependencies block jobs: {}",
            job_names.join(", ")
        );
    }
    Ok(stages)
}

fn expand_reusable_jobs(
    workflow: &GiteaWorkflow,
    sources: &HashMap<String, String>,
    depth: usize,
    stack: &mut Vec<String>,
) -> Result<HashMap<String, GiteaJob>> {
    if depth > 4 {
        anyhow::bail!("reusable workflow nesting exceeds the maximum depth of 4");
    }
    // Check references in their source workflow before rewriting them to the
    // leaf jobs of each invocation.
    job_stages(&workflow.jobs)?;

    let mut jobs = HashMap::new();
    let mut expansion: HashMap<String, Vec<String>> = HashMap::new();

    for (name, original) in &workflow.jobs {
        let Some(uses) = original.uses.as_deref() else {
            let mut job = original.clone();
            for (key, value) in &workflow.env {
                job.env.entry(key.clone()).or_insert_with(|| value.clone());
            }
            jobs.insert(name.clone(), job);
            expansion.insert(name.clone(), vec![name.clone()]);
            continue;
        };

        let target = uses
            .strip_prefix("./.gitea/workflows/")
            .ok_or_else(|| anyhow::anyhow!("only repository-local reusable workflows under .gitea/workflows/ are supported: {uses}"))?;
        if target.is_empty() || target.contains('/') || target.contains("..") {
            anyhow::bail!("invalid local reusable workflow path: {uses}");
        }
        if stack.iter().any(|entry| entry == target) {
            anyhow::bail!(
                "reusable workflow cycle detected: {} -> {target}",
                stack.join(" -> ")
            );
        }
        if let Some(secrets) = &original.secrets {
            if secrets.as_str() != Some("inherit") {
                anyhow::bail!("reusable workflow '{name}' supports only `secrets: inherit`; named secret remapping is not supported");
            }
        }
        let source = sources
            .get(target)
            .ok_or_else(|| anyhow::anyhow!("local reusable workflow not found: {uses}"))?;
        let called = GiteaWorkflow::parse(source).map_err(|error| {
            anyhow::anyhow!("failed to parse reusable workflow {target}: {error}")
        })?;
        if !called.is_reusable() {
            anyhow::bail!("workflow {target} is not reusable; declare `on: workflow_call`");
        }
        stack.push(target.to_owned());
        let called_jobs = expand_reusable_jobs(&called, sources, depth + 1, stack)
            .with_context(|| format!("reusable workflow '{target}' called by job '{name}'"))?;
        stack.pop();
        if called_jobs.is_empty() {
            anyhow::bail!("reusable workflow '{target}' called by job '{name}' declares no jobs");
        }

        let depended_on = called_jobs
            .values()
            .flat_map(|job| job.needs.clone().unwrap_or_default())
            .collect::<std::collections::HashSet<_>>();
        let leaves = called_jobs
            .keys()
            .filter(|job_name| !depended_on.contains(*job_name))
            .cloned()
            .collect::<Vec<_>>();
        let roots = called_jobs
            .iter()
            .filter(|(_, job)| job.needs.as_ref().is_none_or(Vec::is_empty))
            .map(|(job_name, _)| job_name.clone())
            .collect::<std::collections::HashSet<_>>();

        for (child_name, mut child) in called_jobs {
            child.needs = child.needs.map(|needs| {
                needs
                    .into_iter()
                    .map(|dependency| format!("{name}/{dependency}"))
                    .collect()
            });
            if roots.contains(&child_name) {
                child.needs = original.needs.clone();
            }
            for (input, value) in &original.with {
                let env_name = format!("INPUT_{}", input.to_ascii_uppercase().replace('-', "_"));
                child.env.insert(env_name, value.clone());
            }
            jobs.insert(format!("{name}/{child_name}"), child);
        }
        expansion.insert(
            name.clone(),
            leaves
                .into_iter()
                .map(|leaf| format!("{name}/{leaf}"))
                .collect(),
        );
    }

    for job in jobs.values_mut() {
        if let Some(needs) = job.needs.take() {
            let mut rewritten = Vec::new();
            for dependency in needs {
                if let Some(leaves) = expansion.get(&dependency) {
                    rewritten.extend(leaves.clone());
                } else {
                    rewritten.push(dependency);
                }
            }
            rewritten.sort();
            rewritten.dedup();
            job.needs = (!rewritten.is_empty()).then_some(rewritten);
        }
    }
    Ok(jobs)
}

fn deserialize_optional_string_or_vec<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrVec {
        String(String),
        Vec(Vec<String>),
    }
    Ok(match Option::<StringOrVec>::deserialize(deserializer)? {
        Some(StringOrVec::String(value)) => Some(vec![value]),
        Some(StringOrVec::Vec(values)) => Some(values),
        None => None,
    })
}

fn deserialize_present_yaml<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<YamlValue>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    YamlValue::deserialize(deserializer).map(Some)
}

fn deserialize_event_filter<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<EventFilter>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let filter = Option::<EventFilter>::deserialize(deserializer)?.unwrap_or_default();
    Ok(Some(filter))
}

/// Check if a ref matches an event filter.
fn ref_matches_filter(ref_name: &str, filter: &EventFilter, default_branch: &str) -> bool {
    // Extract branch name from ref (e.g., "refs/heads/main" → "main")
    let branch = ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name);

    // Check branches filter
    if let Some(ref branches) = filter.branches {
        if !branches
            .iter()
            .any(|pattern| match_branch_pattern(branch, pattern, default_branch))
        {
            return false;
        }
    }

    // Check branches-ignore filter
    if let Some(ref ignored) = filter.branches_ignore {
        if ignored
            .iter()
            .any(|pattern| match_branch_pattern(branch, pattern, default_branch))
        {
            return false;
        }
    }

    // Check tags filter
    let is_tag = ref_name.starts_with("refs/tags/");
    let tag = ref_name.strip_prefix("refs/tags/").unwrap_or(ref_name);
    if let Some(ref tags) = filter.tags {
        if !is_tag || !tags.iter().any(|p| match_glob(tag, p)) {
            return false;
        }
    }

    true
}

/// Match a branch name against a pattern (supports `*` wildcard and `**`).
fn match_branch_pattern(branch: &str, pattern: &str, _default_branch: &str) -> bool {
    match pattern {
        // Special case: pattern is empty (shouldn't happen but guard)
        "" => branch.is_empty(),
        // Exact match
        p if !p.contains('*') => branch == p,
        // Glob match
        p => match_glob(branch, p),
    }
}

/// Simple glob matching supporting `*` (single segment) and `**` (multi segment).
fn match_glob(s: &str, pattern: &str) -> bool {
    // Simple cases
    if pattern == "*" {
        return true;
    }
    if pattern == "**" {
        return true;
    }
    // `**/*` matches anything with at least one path segment
    if pattern == "**/*" {
        return s.contains('/') || !s.is_empty();
    }
    // Simple prefix/suffix glob
    if let Some(prefix) = pattern.strip_suffix('*') {
        return s.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return s.ends_with(suffix);
    }
    // `*middle*` case
    if pattern.starts_with('*') && pattern.ends_with('*') && pattern.len() > 2 {
        let middle = &pattern[1..pattern.len() - 1];
        return s.contains(middle);
    }
    s == pattern
}

// Read one output without sourcing the file. Quote every lookup use so values
// remain literal even if a previous step wrote shell syntax or whitespace.
const READ_STEP_OUTPUT: &str = r#"ironforge_step_output() {
    [ -r "$1" ] || return 0
    value=
    cr=$(printf '\r')
    while IFS= read -r line || [ -n "$line" ]; do
        line=${line%"$cr"}
        case $line in
            '') continue ;;
            *'<<'*)
                key=${line%%<<*}
                case $key in
                    *=*) key=${line%%=*}; item=${line#*=} ;;
                    *)
                        delimiter=${line#*<<}
                        [ -n "$delimiter" ] || return 0
                        item=
                        separator=
                        closed=no
                        while IFS= read -r part || [ -n "$part" ]; do
                            part=${part%"$cr"}
                            if [ "$part" = "$delimiter" ]; then
                                closed=yes
                                break
                            fi
                            item=$item$separator$part
                            separator='
'
                        done
                        [ "$closed" = yes ] || return 0
                        ;;
                esac
                ;;
            *=*) key=${line%%=*}; item=${line#*=} ;;
            *) return 0 ;;
        esac
        key=${key#"${key%%[![:space:]]*}"}
        key=${key%"${key##*[![:space:]]}"}
        if [ "$key" = "$2" ]; then
            value=$item
        fi
    done < "$1"
    printf '%s' "$value"
}"#;

fn output_expressions(script: &str, mut replace: impl FnMut(&str) -> Option<String>) -> String {
    let mut result = String::new();
    let mut rest = script;
    while let Some((prefix, expression)) = rest.split_once("${{") {
        let Some((name, tail)) = expression.split_once("}}") else {
            break;
        };
        result.push_str(prefix);
        if let Some(value) = replace(name.trim()) {
            result.push_str(&value);
        } else {
            result.push_str("${{");
            result.push_str(name);
            result.push_str("}}");
        }
        rest = tail;
    }
    result.push_str(rest);
    result
}

fn contains_output_expression(script: &str) -> bool {
    let mut found = false;
    output_expressions(script, |name| {
        found |= condition::output_reference(name).is_some();
        None
    });
    found
}

fn compile_runtime_step(
    commands: &[String],
    expression: Option<&str>,
    earlier: &[GiteaStep],
    context: &HashMap<String, String>,
) -> String {
    let mut reads = BTreeMap::new();
    let mut output_parameter = |name: &str| {
        let (kind, id, output) = condition::output_reference(name)?;
        let variable = condition::output_env(name);
        if kind == "steps" {
            if let Some(index) = earlier
                .iter()
                .rposition(|step| step.id.as_deref() == Some(id))
            {
                reads.insert(variable.clone(), (index, output.to_owned()));
            } else {
                return Some(String::new());
            }
        }
        Some(format!("${{{variable}-}}"))
    };
    let commands = commands
        .iter()
        .map(|command| output_expressions(command, &mut output_parameter))
        .collect::<Vec<_>>()
        .join("\n");
    let test = expression.map(|expression| {
        condition::compile_shell_test(expression, |name| {
            if let Some(parameter) = output_parameter(name) {
                format!("\"{parameter}\"")
            } else {
                condition::shell_quote(context.get(name).map(String::as_str).unwrap_or(""))
            }
        })
        // Workflow validation reports invalid expressions before anything is
        // scheduled. Direct conversion of an unvalidated workflow fails visibly.
        .unwrap_or_else(|_| "exit 78".into())
    });
    let gate = "[ \"$ironforge_job_status\" -eq 0 ]";
    let test = match (test, expression.is_some_and(condition::has_status_check)) {
        (None, _) => gate.to_owned(),
        (Some(test), true) => test,
        (Some(test), false) => format!("{gate} && {{ {test}; }}"),
    };
    let mut script = String::new();
    for (variable, (index, name)) in reads {
        // The trailing sentinel preserves newlines through command substitution.
        script.push_str(&format!(
            "{variable}=$(ironforge_step_output \".ironforge-outputs/step-{index}.outputs\" '{name}'; printf .)\n\
             {variable}=${{{variable}%.}}\n"
        ));
    }
    script.push_str(&format!(
        "if {test}; then\n\
            set +e\n\
            (\n\
            set -e\n\
            {commands}\n\
            )\n\
            ironforge_step_status=$?\n\
            set -e\n\
            if [ \"$ironforge_job_status\" -eq 0 ]; then\n\
                ironforge_job_status=$ironforge_step_status\n\
            fi\n\
        fi"
    ));
    script
}

fn supported_condition(condition: &str, allow_matrix: bool) -> bool {
    crate::condition::validate_condition(condition).is_ok()
        && (allow_matrix || !condition.contains("matrix."))
}

fn actions_condition_context(
    ctx: &WorkflowContext,
    variables: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut context = HashMap::from([
        ("github.ref".into(), ctx.ref_name.clone()),
        (
            "github.ref_name".into(),
            ctx.ref_name
                .strip_prefix("refs/heads/")
                .or_else(|| ctx.ref_name.strip_prefix("refs/tags/"))
                .unwrap_or(&ctx.ref_name)
                .to_string(),
        ),
        ("github.event_name".into(), ctx.event.clone()),
        ("github.sha".into(), ctx.sha.clone()),
    ]);
    for (name, value) in variables {
        context.insert(format!("env.{name}"), value.clone());
    }
    context
}

/// Basic `${{ expression }}` substitution.
fn substitute_expr(
    input: &str,
    _job_name: &str,
    workflow_env: &HashMap<String, String>,
    job_env: &HashMap<String, String>,
) -> String {
    let mut result = input.to_string();

    // Substitute ${{ env.VAR }} and ${{ vars.VAR }}
    for (key, value) in workflow_env.iter().chain(job_env.iter()) {
        let pattern = format!("${{{{ env.{} }}}}", key);
        result = result.replace(&pattern, value);
        let pattern2 = format!("${{{{ vars.{} }}}}", key);
        result = result.replace(&pattern2, value);
    }

    // Handle common built-in expressions
    result = result.replace("${{ github.ref }}", "${CI_REF}");
    result = result.replace("${{ github.sha }}", "${CI_SHA}");
    result = result.replace("${{ github.event_name }}", "${CI_EVENT}");

    result = replace_context_expression(result, "secrets", |name| format!("${{{name}}}"));
    result = replace_context_expression(result, "matrix", |name| {
        format!(
            "${{MATRIX_{}}}",
            name.to_ascii_uppercase().replace('-', "_")
        )
    });
    result = replace_context_expression(result, "inputs", |name| {
        format!("${{INPUT_{}}}", name.to_ascii_uppercase().replace('-', "_"))
    });

    result
}

fn yaml_scalar_string(value: &YamlValue) -> Option<String> {
    match value {
        YamlValue::String(v) => Some(v.clone()),
        YamlValue::Bool(v) => Some(v.to_string()),
        YamlValue::Number(v) => Some(v.to_string()),
        _ => None,
    }
}

fn replace_context_expression(
    mut input: String,
    context: &str,
    replacement: impl Fn(&str) -> String,
) -> String {
    let prefix = format!("${{{{ {context}.");
    while let Some(start) = input.find(&prefix) {
        let name_start = start + prefix.len();
        let Some(relative_end) = input[name_start..].find(" }}") else {
            break;
        };
        let end = name_start + relative_end;
        let name = input[name_start..end].trim();
        if name.is_empty() {
            break;
        }
        input.replace_range(start..end + 3, &replacement(name));
    }
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_workflow() {
        let yml = r#"
name: CI
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    environment:
      name: production
      url: https://example.invalid
    steps:
      - uses: actions/checkout@v4
      - name: Build
        run: cargo build --release
      - name: Test
        run: cargo test
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        wf.validate_supported_actions().unwrap();
        assert_eq!(wf.name.as_deref(), Some("CI"));
        assert!(wf.matches_event("push", "refs/heads/main", "main"));

        let ctx = WorkflowContext {
            ref_name: "refs/heads/main".into(),
            sha: "abc123".into(),
            event: "push".into(),
            repo_owner: "owner".into(),
            repo_name: "repo".into(),
        };
        let ci_config = wf.to_ci_config(&ctx).unwrap();
        assert_eq!(ci_config.jobs.len(), 1);

        let build = ci_config.jobs.get("build").unwrap();
        assert_eq!(build.image, None);
        assert_eq!(build.environment.as_deref(), Some("production"));
        assert!(build.script.len() > 1);
        // checkout should be skipped, build and test run commands present
        let script_str = build.script.join("\n");
        assert!(script_str.contains("cargo build --release"));
        assert!(script_str.contains("cargo test"));
    }

    #[test]
    fn unsupported_actions_are_rejected_instead_of_silently_skipped() {
        let yml = r#"
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
"#;
        let workflow = GiteaWorkflow::parse(yml).unwrap();
        let error = workflow.validate_supported_actions().unwrap_err();
        assert!(error.to_string().contains("actions/setup-node@v4"));
        assert!(error.to_string().contains(".ironforge-ci.yml"));
    }

    #[test]
    fn reusable_workflow_jobs_are_rejected_instead_of_becoming_empty_successes() {
        let wf = GiteaWorkflow::parse(
            r#"
on: push
jobs:
  delegated:
    uses: ./.gitea/workflows/reusable.yml
"#,
        )
        .unwrap();
        let error = wf.validate_supported_actions().unwrap_err().to_string();
        assert!(error.contains("reusable workflow"));
        assert!(error.contains("delegated"));
    }

    #[test]
    fn actions_cache_maps_to_native_cache_without_executing_an_unknown_action() {
        let wf = GiteaWorkflow::parse(
            r#"
on: push
jobs:
  test:
    steps:
      - uses: actions/cache@v4
        with:
          path: |
            target
            .cargo/registry
          key: build-${{ github.sha }}
      - run: cargo test
"#,
        )
        .unwrap();
        wf.validate_supported_actions().unwrap();
        let ci = wf
            .to_ci_config(&WorkflowContext {
                ref_name: "refs/heads/main".into(),
                sha: "abc".into(),
                event: "push".into(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
            })
            .unwrap();
        let cache = ci.jobs["test"].cache.as_ref().unwrap();
        assert_eq!(cache.key, "build-${CI_SHA}");
        assert_eq!(cache.paths, vec!["target", ".cargo/registry"]);
    }

    #[test]
    fn expands_local_reusable_workflow_jobs_inputs_and_dependencies() {
        let caller = GiteaWorkflow::parse(
            r#"
on: push
jobs:
  shared:
    uses: ./.gitea/workflows/shared.yml
    with:
      target: production
    secrets: inherit
  publish:
    needs: shared
    steps:
      - run: echo publish
"#,
        )
        .unwrap();
        let sources = HashMap::from([(
            "shared.yml".into(),
            r#"
on:
  workflow_call:
env:
  SHARED: yes
jobs:
  build:
    steps:
      - run: echo "${{ inputs.target }} $SHARED"
  verify:
    needs: build
    steps:
      - run: echo verify
"#
            .into(),
        )]);
        let expanded = caller.expand_local_reusable_workflows(&sources).unwrap();
        assert!(expanded.jobs.contains_key("shared/build"));
        assert_eq!(
            expanded.jobs["shared/verify"].needs.as_ref().unwrap(),
            &vec!["shared/build"]
        );
        assert_eq!(
            expanded.jobs["publish"].needs.as_ref().unwrap(),
            &vec!["shared/verify"]
        );
        assert_eq!(
            expanded.jobs["shared/build"].env["INPUT_TARGET"],
            "production"
        );
        let ci = expanded
            .to_ci_config(&WorkflowContext {
                ref_name: "refs/heads/main".into(),
                sha: "abc".into(),
                event: "push".into(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
            })
            .unwrap();
        assert!(ci.jobs["shared/build"]
            .script
            .iter()
            .any(|line| line.contains("${INPUT_TARGET} $SHARED")));
        assert_eq!(ci.jobs["shared/build"].stage.as_deref(), Some("stage-0"));
        assert_eq!(ci.jobs["shared/verify"].stage.as_deref(), Some("stage-1"));
        assert_eq!(ci.jobs["publish"].stage.as_deref(), Some("stage-2"));
    }

    #[test]
    fn reusable_workflow_cycles_and_remote_targets_fail_closed() {
        let remote = GiteaWorkflow::parse(
            "on: push\njobs:\n  call:\n    uses: owner/repo/.gitea/workflows/x.yml@main\n",
        )
        .unwrap();
        assert!(remote
            .expand_local_reusable_workflows(&HashMap::new())
            .is_err());
        let caller =
            GiteaWorkflow::parse("on: push\njobs:\n  call:\n    uses: ./.gitea/workflows/a.yml\n")
                .unwrap();
        let sources = HashMap::from([(
            "a.yml".into(),
            "on: workflow_call\njobs:\n  again:\n    uses: ./.gitea/workflows/a.yml\n".into(),
        )]);
        assert!(caller.expand_local_reusable_workflows(&sources).is_err());
    }

    #[test]
    fn maps_execution_policy_and_evaluates_static_conditions() {
        let workflow = GiteaWorkflow::parse(
            "on: push\njobs:\n  test:\n    continue-on-error: true\n    timeout-minutes: 3\n    steps:\n      - run: exit 1\n",
        ).unwrap();
        workflow.validate_supported_actions().unwrap();
        let ci = workflow
            .to_ci_config(&WorkflowContext {
                ref_name: "refs/heads/main".into(),
                sha: "abc".into(),
                event: "push".into(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
            })
            .unwrap();
        assert_eq!(ci.jobs["test"].allow_failure, Some(true));
        assert_eq!(ci.jobs["test"].timeout_seconds, Some(180));

        let conditional = GiteaWorkflow::parse(
            "on: push\njobs:\n  test:\n    if: github.ref == 'refs/heads/main'\n    steps:\n      - if: startsWith(github.ref, 'refs/heads/')\n        run: echo yes\n      - if: github.event_name == 'schedule'\n        run: echo no\n",
        ).unwrap();
        conditional.validate_supported_actions().unwrap();
        let ci = conditional
            .to_ci_config(&WorkflowContext {
                ref_name: "refs/heads/main".into(),
                sha: "abc".into(),
                event: "push".into(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
            })
            .unwrap();
        assert_eq!(
            ci.jobs["test"].condition.as_deref(),
            Some("github.ref == 'refs/heads/main'")
        );
        assert!(ci.jobs["test"].script.iter().any(|line| line == "echo yes"));
        assert!(!ci.jobs["test"].script.iter().any(|line| line == "echo no"));

        let unsupported = GiteaWorkflow::parse(
            "on: push\njobs:\n  test:\n    if: secrets.TOKEN == 'x'\n    steps:\n      - run: echo no\n",
        ).unwrap();
        assert!(unsupported
            .validate_supported_actions()
            .unwrap_err()
            .to_string()
            .contains("unsupported job condition"));
    }

    #[test]
    fn test_parse_push_with_branches() {
        let yml = r#"
on:
  push:
    branches: [main, develop]
  pull_request:
    branches: [main]
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - run: echo test
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        assert!(wf.matches_event("push", "refs/heads/main", "main"));
        assert!(wf.matches_event("push", "refs/heads/develop", "main"));
        assert!(!wf.matches_event("push", "refs/heads/feature", "main"));
        assert!(wf.matches_event("pull_request", "refs/heads/feature", "main"));
    }

    #[test]
    fn on_mapping_distinguishes_null_filters_from_missing_events() {
        let wf = GiteaWorkflow::parse("on:\n  push:\n  pull_request: null\njobs: {}\n").unwrap();
        assert!(wf.matches_event("push", "refs/heads/topic", "main"));
        assert!(wf.matches_event("pull_request", "refs/heads/topic", "main"));

        let only_pull = GiteaWorkflow::parse("on:\n  pull_request:\njobs: {}\n").unwrap();
        assert!(!only_pull.matches_event("push", "refs/heads/topic", "main"));
        let only_push = GiteaWorkflow::parse("on:\n  push: {}\njobs: {}\n").unwrap();
        assert!(!only_push.matches_event("pull_request", "refs/heads/topic", "main"));
    }

    #[test]
    fn dispatch_without_inputs_is_distinct_from_an_absent_dispatch() {
        let dispatch = GiteaWorkflow::parse("on:\n  workflow_dispatch:\njobs: {}\n").unwrap();
        let push = GiteaWorkflow::parse("on:\n  push:\njobs: {}\n").unwrap();
        assert!(dispatch.matches_event("workflow_dispatch", "refs/heads/main", "main"));
        assert!(!push.matches_event("workflow_dispatch", "refs/heads/main", "main"));
    }

    #[test]
    fn test_parse_on_array() {
        let yml = r#"
on: [push, pull_request]
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo hi
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        assert!(wf.matches_event("push", "refs/heads/main", "main"));
        assert!(wf.matches_event("pull_request", "refs/heads/main", "main"));
        assert!(!wf.matches_event("schedule", "", "main"));
    }

    #[test]
    fn test_parse_with_container() {
        let yml = r#"
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    container:
      image: rust:1.75
    steps:
      - run: cargo build
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        let ctx = WorkflowContext {
            ref_name: "refs/heads/main".into(),
            sha: "abc".into(),
            event: "push".into(),
            repo_owner: "o".into(),
            repo_name: "r".into(),
        };
        let ci = wf.to_ci_config(&ctx).unwrap();
        let job = ci.jobs.get("build").unwrap();
        assert_eq!(job.image.as_deref(), Some("rust:1.75"));
    }

    #[test]
    fn test_parse_with_env() {
        let yml = r#"
on: push
env:
  GLOBAL_VAR: global
jobs:
  build:
    runs-on: ubuntu-latest
    env:
      JOB_VAR: job-level
    steps:
      - run: echo $GLOBAL_VAR
      - run: echo $JOB_VAR
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        let ctx = WorkflowContext {
            ref_name: "refs/heads/main".into(),
            sha: "abc".into(),
            event: "push".into(),
            repo_owner: "o".into(),
            repo_name: "r".into(),
        };
        let ci = wf.to_ci_config(&ctx).unwrap();
        let job = ci.jobs.get("build").unwrap();
        let vars = job.variables.as_ref().unwrap();
        assert_eq!(vars.get("GLOBAL_VAR").unwrap(), "global");
        assert_eq!(vars.get("JOB_VAR").unwrap(), "job-level");
    }

    #[test]
    fn test_parse_with_needs() {
        let yml = r#"
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: cargo build
  test:
    runs-on: ubuntu-latest
    needs: [build]
    steps:
      - run: cargo test
  deploy:
    runs-on: ubuntu-latest
    needs: [build, test]
    steps:
      - run: deploy.sh
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        let ctx = WorkflowContext {
            ref_name: "refs/heads/main".into(),
            sha: "abc".into(),
            event: "push".into(),
            repo_owner: "o".into(),
            repo_name: "r".into(),
        };
        let ci = wf.to_ci_config(&ctx).unwrap();
        assert_eq!(ci.jobs.len(), 3);

        // build should be stage-0, test stage-1, deploy stage-2
        let build_stage = ci.jobs.get("build").unwrap().stage.as_deref();
        let test_stage = ci.jobs.get("test").unwrap().stage.as_deref();
        let deploy_stage = ci.jobs.get("deploy").unwrap().stage.as_deref();
        assert_eq!(build_stage, Some("stage-0"));
        assert_eq!(test_stage, Some("stage-1"));
        assert_eq!(deploy_stage, Some("stage-2"));
    }

    #[test]
    fn test_parse_concurrency() {
        let yml = r#"
on: push
concurrency:
  group: deploy-group
  cancel-in-progress: true
jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - run: deploy.sh
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        let ctx = WorkflowContext {
            ref_name: "refs/heads/main".into(),
            sha: "abc".into(),
            event: "push".into(),
            repo_owner: "o".into(),
            repo_name: "r".into(),
        };
        let ci = wf.to_ci_config(&ctx).unwrap();
        let cc = ci.concurrency.as_ref().unwrap();
        assert_eq!(cc.group, "deploy-group");
        assert!(cc.cancel_in_progress);
    }

    /// Stage A of CI-202: the declaration is parsed and carried, and the
    /// flattened `script` is byte-identical to what it was before — nothing
    /// executes differently yet.
    #[test]
    fn step_ids_and_job_outputs_are_parsed_and_step_list_is_kept() {
        let yml = r#"
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      digest: ${{ steps.pack.outputs.digest }}
    steps:
      - id: version
        run: echo "v=1.2.3" >> "$GITHUB_OUTPUT"
      - id: pack
        run: tar czf app.tgz .
      - name: unnamed step
        run: echo done
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        let job = wf.jobs.get("build").expect("job parsed");
        assert_eq!(job.steps[0].id.as_deref(), Some("version"));
        assert_eq!(job.steps[1].id.as_deref(), Some("pack"));
        assert_eq!(job.steps[2].id, None);
        assert_eq!(
            job.outputs.get("digest").map(String::as_str),
            Some("${{ steps.pack.outputs.digest }}"),
            "the output declaration must survive parsing verbatim"
        );

        let ci = wf
            .to_ci_config(&WorkflowContext {
                ref_name: "refs/heads/main".into(),
                sha: "abc".into(),
                event: "push".into(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
            })
            .unwrap();
        let config = ci.jobs.get("build").expect("job converted");
        let steps = config.steps.as_ref().expect("declared steps are kept");
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].id.as_deref(), Some("version"));
        assert!(steps[0].run.as_deref().unwrap().contains("GITHUB_OUTPUT"));

        // The flattened script is unchanged: same three commands, same order,
        // still prefixed with `set -e`. Stage A must not alter behaviour.
        // The flattened script is unchanged: the same commands, in the same
        // order, still prefixed with the fail-fast setup. A checkout step may be
        // inserted ahead of them, so only the relative order is asserted.
        let joined = config.script.join("\n");
        assert!(joined.contains("set -e"), "script: {joined}");
        let version = joined.find("GITHUB_OUTPUT").expect("first step");
        let pack = joined.find("tar czf app.tgz").expect("second step");
        let done = joined.find("echo done").expect("third step");
        assert!(
            version < pack && pack < done,
            "step order must be preserved: {joined}"
        );
    }

    /// Only a step with an `id` gets an output file: nothing can reference a
    /// nameless step, and adding the export everywhere would rewrite the
    /// flattened script of every existing workflow for no benefit.
    #[test]
    fn only_steps_with_ids_get_an_output_file() {
        let yml = r#"
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo nameless
      - id: version
        run: echo "v=1" >> "$GITHUB_OUTPUT"
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        let ci = wf
            .to_ci_config(&WorkflowContext {
                ref_name: "refs/heads/main".into(),
                sha: "abc".into(),
                event: "push".into(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
            })
            .unwrap();
        let joined = ci.jobs["build"].script.join("\n");
        assert_eq!(
            joined.matches("export GITHUB_OUTPUT=").count(),
            1,
            "exactly one step has an id: {joined}"
        );
        // The index is the workflow position, not the position within the
        // generated script.
        assert!(
            joined.contains(".ironforge-outputs/step-1.outputs"),
            "the id-bearing step is second in the workflow: {joined}"
        );
    }

    /// A hand-written config has no `steps`; the field must stay absent so the
    /// serialized shape does not change for existing users.
    #[test]
    fn a_job_without_steps_serializes_without_the_field() {
        let config = crate::config::JobConfig {
            steps: None,
            workflow: None,
            stage: Some("stage-0".into()),
            script: vec!["set -e".into()],
            image: None,
            only: None,
            variables: None,
            when: None,
            condition: None,
            environment: None,
            allow_failure: None,
            timeout_seconds: None,
            tags: None,
            matrix: None,
            cache: None,
        };
        let json = serde_json::to_string(&config).unwrap();
        assert!(!json.contains("steps"), "unexpected steps field: {json}");
    }

    #[test]
    fn converts_actions_matrix_and_secret_expressions() {
        let yml = r#"
on: push
jobs:
  test:
    strategy:
      matrix:
        os: [linux, macos]
        version: [1, 2]
    steps:
      - run: echo "${{ matrix.os }} ${{ secrets.DEPLOY_TOKEN }}"
"#;
        let wf = GiteaWorkflow::parse(yml).unwrap();
        let ci = wf
            .to_ci_config(&WorkflowContext {
                ref_name: "refs/heads/main".into(),
                sha: "abc".into(),
                event: "push".into(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
            })
            .unwrap();
        let job = ci.jobs.get("test").unwrap();
        let matrix = job.matrix.as_ref().unwrap();
        assert_eq!(matrix["os"], vec!["linux", "macos"]);
        assert_eq!(matrix["version"], vec!["1", "2"]);
        assert!(job
            .script
            .iter()
            .any(|line| line.contains("${MATRIX_OS} ${DEPLOY_TOKEN}")));
    }
}
