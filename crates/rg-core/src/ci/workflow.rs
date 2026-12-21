//! Workflow *definitions* — the files a repository declares — as distinct from
//! a pipeline *run*.
//!
//! These types live in `rg-core` because `rg-http` may not depend on `rg-ci`
//! (M-14): the HTTP layer needs the shape, the engine needs the parser. The
//! parsing itself is [`CiTrigger::workflow_catalog`].
//!
//! The CI engine also has a "what should run for this event" path that merges
//! every matching `.gitea/workflows/*.yml` into one configuration and prefixes
//! job names with the file stem. That is the right answer for executing and the
//! wrong one for listing: after the merge nothing says which file a job came
//! from, a workflow that does not match the event disappears, and a file that
//! fails to parse is skipped. The catalog below keeps the per-file view.
//!
//! ## Supported formats
//!
//! | File | Format | Manual dispatch |
//! |---|---|---|
//! | `.gitea/workflows/<name>.yml` / `.yaml` | Gitea Actions (GitHub-compatible) | `on: workflow_dispatch` |
//! | `.ironforge-ci.yml` | IronForge native | any job with `when: manual` |
//!
//! A native job with `when: manual` is a *job* gate, not a workflow trigger:
//! the pipeline starts on push and pauses at that job. It is reported as
//! [`ManualTrigger::Job`] so a client does not offer a dispatch that would run
//! every job immediately.
//!
//! ## Stable identifiers
//!
//! [`WorkflowDefinition::id`] is the repository-relative path
//! (`".gitea/workflows/ci.yml"`). It is stable across commits, unique within a
//! repository, and readable in a log or an error message. `name` (the
//! workflow's `name:` field, else the file stem) is a display label and **not**
//! unique: two files may share it, which is why every lookup reports ambiguity
//! instead of picking one.

use serde::{Deserialize, Serialize};

/// Path of the native configuration file.
pub const NATIVE_CONFIG_PATH: &str = ".ironforge-ci.yml";
/// Directory holding Gitea Actions workflow files.
pub const GITEA_WORKFLOW_DIR: &str = ".gitea/workflows";

/// Which parser produced a definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowFormat {
    /// `.gitea/workflows/*.yml`, Gitea Actions compatible.
    GiteaActions,
    /// `.ironforge-ci.yml`, the native `script` format.
    Native,
}

impl WorkflowFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GiteaActions => "gitea_actions",
            Self::Native => "native",
        }
    }
}

/// How, if at all, this workflow can be started by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualTrigger {
    /// No manual path: the workflow runs on its own events only.
    None,
    /// `on: workflow_dispatch` — the whole workflow can be dispatched.
    Dispatch,
    /// A native job with `when: manual` pauses the pipeline; there is no
    /// workflow-level dispatch.
    Job,
}

/// One declared `workflow_dispatch` input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowInput {
    /// Input name as the workflow declares it (`inputs.<name>`).
    pub name: String,
    /// Declared type. Only `string`, `boolean` and `choice` are supported;
    /// `environment` and unknown types are carried as strings and rejected at
    /// dispatch time when they cannot be checked.
    pub kind: WorkflowInputKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Allowed values for `choice`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// The declared type of a dispatch input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowInputKind {
    String,
    Boolean,
    Choice,
}

impl WorkflowInputKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Boolean => "boolean",
            Self::Choice => "choice",
        }
    }
}

/// The events a workflow declares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowTriggersInfo {
    /// Event names in declaration order, de-duplicated.
    pub events: Vec<String>,
    /// Cron expressions from `on.schedule`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<String>,
    /// Branch filters from `on.push.branches`, when declared.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub push_branches: Vec<String>,
}

/// A workflow file as the repository declares it at one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    /// Stable identifier: the repository-relative path.
    pub id: String,
    /// Same value as `id`; named `path` because that is what it is.
    pub path: String,
    /// Display name (`name:`, else the file stem). Not unique.
    pub name: String,
    pub format: WorkflowFormat,
    pub triggers: WorkflowTriggersInfo,
    pub manual: ManualTrigger,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<WorkflowInput>,
    /// Job names this file declares, sorted (the YAML reader does not preserve
    /// mapping order, so "declaration order" would be a lie).
    pub jobs: Vec<String>,
    /// Set when the file exists but cannot become a pipeline. The definition
    /// is still listed so the reason is visible instead of the file vanishing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl WorkflowDefinition {
    /// Whether this definition could start a pipeline by hand at all, ignoring
    /// the stored enabled state.
    pub fn can_run(&self) -> bool {
        self.error.is_none() && self.manual == ManualTrigger::Dispatch
    }
}

/// Every workflow definition the repository declares at a commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowCatalog {
    pub commit_sha: String,
    pub workflows: Vec<WorkflowDefinition>,
}

impl WorkflowCatalog {
    /// Find one definition by stable id, path or display name.
    ///
    /// An id is matched exactly (and is unique by construction). A path is
    /// matched after normalising `./` and a trailing `/`. A name is matched
    /// case-sensitively, and when it matches several files this returns
    /// [`Lookup::Ambiguous`] rather than guessing — the caller must ask for a
    /// path.
    pub fn find(&self, selector: &str) -> Lookup<'_> {
        let trimmed = selector.trim();
        if let Some(found) = self
            .workflows
            .iter()
            .find(|workflow| workflow.id == trimmed)
        {
            return Lookup::Found(found);
        }
        let normalised = normalise_path(trimmed);
        let by_path: Vec<&WorkflowDefinition> = self
            .workflows
            .iter()
            .filter(|workflow| normalise_path(&workflow.path) == normalised)
            .collect();
        match by_path.len() {
            1 => return Lookup::Found(by_path[0]),
            0 => {}
            _ => return Lookup::Ambiguous(by_path),
        }
        let by_name: Vec<&WorkflowDefinition> = self
            .workflows
            .iter()
            .filter(|workflow| workflow.name == trimmed)
            .collect();
        match by_name.len() {
            1 => Lookup::Found(by_name[0]),
            0 => Lookup::Missing,
            _ => Lookup::Ambiguous(by_name),
        }
    }
}

/// Result of [`WorkflowCatalog::find`].
#[derive(Debug)]
pub enum Lookup<'a> {
    Found(&'a WorkflowDefinition),
    /// Several definitions answer to the selector; the caller must disambiguate.
    Ambiguous(Vec<&'a WorkflowDefinition>),
    Missing,
}

/// A leading `./` and a trailing `/` are noise in a path selector.
fn normalise_path(value: &str) -> &str {
    let value = value.strip_prefix("./").unwrap_or(value);
    value.trim_end_matches('/')
}
