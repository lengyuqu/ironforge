//! Workflow *definitions* — the files a repository declares — as distinct from
//! a pipeline *run*.
//!
//! The types live in [`rg_core::ci::workflow`] so `rg-http` can name them
//! without depending on this crate (M-14); this module reads them out of git.
//!
//! The CI engine also has a "what should run for this event" path that merges
//! every matching `.gitea/workflows/*.yml` into one configuration and prefixes
//! job names with the file stem. That is the right answer for executing and the
//! wrong one for listing: after the merge nothing says which file a job came
//! from, a workflow that does not match the event disappears, and a file that
//! fails to parse is skipped with a debug log. The catalog below keeps the
//! per-file view.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use rg_core::ci::workflow::{
    ManualTrigger, WorkflowCatalog, WorkflowDefinition, WorkflowFormat, WorkflowInput,
    WorkflowInputKind, WorkflowTriggersInfo, GITEA_WORKFLOW_DIR, NATIVE_CONFIG_PATH,
};
use rg_core::yaml::Value as YamlValue;

use crate::action_fetch::ActionFetcher;
use crate::gitea_actions::{GiteaWorkflow, WorkflowTriggers};
/// Read every workflow definition the repository declares at `commit_sha`.
///
/// Every declared file is listed, whether or not it matches a current event:
/// a workflow that does not run today is still part of the repository, and a
/// list that hid it would make "why did nothing run" unanswerable.
pub fn catalog(repo_path: &Path, commit_sha: &str) -> Result<WorkflowCatalog> {
    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {repo_path:?}"))?;
    let mut workflows = Vec::new();

    // `.gitea/workflows/*.yml` — one definition per file.
    let sources = gitea_workflow_sources(&repo, commit_sha)?;
    for (path, yaml) in &sources {
        workflows.push(gitea_definition(&repo, commit_sha, path, yaml, &sources));
    }

    // `.ironforge-ci.yml` — the native format, a single file.
    if let Some(yaml) = native_source(&repo, commit_sha)? {
        workflows.push(native_definition(&yaml));
    }

    workflows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(WorkflowCatalog {
        commit_sha: commit_sha.to_string(),
        workflows,
    })
}

/// Load every `*.yml` / `*.yaml` under `.gitea/workflows/` at a commit.
///
/// Paths are repository-relative and include the directory, so they double as
/// the stable identifier. A file that is not valid UTF-8 is read lossily, so
/// the definition still appears and reports the parse error instead of
/// disappearing.
fn gitea_workflow_sources(
    repo: &gix::Repository,
    commit_sha: &str,
) -> Result<HashMap<String, String>> {
    let tree_revspec = format!("{commit_sha}:{GITEA_WORKFLOW_DIR}");
    let object_id = match repo.rev_parse_single(tree_revspec.as_str()) {
        Ok(object_id) => object_id,
        // No directory at this commit: no Gitea workflows, which is not an
        // error — the native config may still exist.
        Err(_) => return Ok(HashMap::new()),
    };
    let object = object_id.object()?;
    let tree = object
        .try_into_tree()
        .map_err(|_| anyhow::anyhow!("{GITEA_WORKFLOW_DIR} is not a directory"))?;

    let mut sources = HashMap::new();
    for entry in tree.iter() {
        let Ok(entry) = entry else { continue };
        let name = entry.filename().to_string();
        if !name.ends_with(".yml") && !name.ends_with(".yaml") {
            continue;
        }
        let Ok(entry_object) = repo.find_object(entry.oid()) else {
            continue;
        };
        let Ok(blob) = entry_object.try_into_blob() else {
            continue;
        };
        let yaml = String::from_utf8_lossy(&blob.data).into_owned();
        sources.insert(format!("{GITEA_WORKFLOW_DIR}/{name}"), yaml);
    }
    Ok(sources)
}

/// Read `.ironforge-ci.yml` at a commit, if present.
fn native_source(repo: &gix::Repository, commit_sha: &str) -> Result<Option<String>> {
    let revspec = format!("{commit_sha}:{NATIVE_CONFIG_PATH}");
    let Ok(object_id) = repo.rev_parse_single(revspec.as_str()) else {
        return Ok(None);
    };
    let object = object_id.object()?;
    let blob = object
        .try_into_blob()
        .with_context(|| format!("expected a blob object for {NATIVE_CONFIG_PATH}"))?;
    Ok(Some(String::from_utf8_lossy(&blob.data).into_owned()))
}

/// Build one definition from a Gitea Actions file, keeping the reason it
/// cannot run instead of dropping it.
fn gitea_definition(
    repo: &gix::Repository,
    commit_sha: &str,
    path: &str,
    yaml: &str,
    sources: &HashMap<String, String>,
) -> WorkflowDefinition {
    let stem = path
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .trim_end_matches(".yaml")
        .trim_end_matches(".yml")
        .to_string();
    let mut definition = WorkflowDefinition {
        id: path.to_string(),
        path: path.to_string(),
        name: stem.clone(),
        format: WorkflowFormat::GiteaActions,
        triggers: WorkflowTriggersInfo::default(),
        manual: ManualTrigger::None,
        inputs: Vec::new(),
        jobs: Vec::new(),
        error: None,
    };

    let workflow = match GiteaWorkflow::parse(yaml) {
        Ok(workflow) => workflow,
        Err(error) => {
            definition.error = Some(format!("invalid workflow YAML: {error:#}"));
            return definition;
        }
    };

    if let Some(name) = workflow
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        definition.name = name.to_string();
    }
    definition.triggers = gitea_triggers(&workflow);
    definition.manual = if definition
        .triggers
        .events
        .iter()
        .any(|event| event == "workflow_dispatch")
    {
        ManualTrigger::Dispatch
    } else {
        ManualTrigger::None
    };
    definition.inputs = gitea_inputs(&workflow);
    let mut jobs: Vec<String> = workflow.jobs.keys().cloned().collect();
    jobs.sort();
    definition.jobs = jobs;

    // Run the same expansion the trigger path performs, so a file that would
    // fail at trigger time says so here rather than at dispatch.
    let cache_parent = if repo.is_bare() {
        repo.path()
            .parent()
            .unwrap_or_else(|| repo.path())
            .to_path_buf()
    } else {
        repo.path().to_path_buf()
    };
    let actions = ActionFetcher::for_git_commit(
        repo.path(),
        commit_sha,
        cache_parent.join(".ironforge").join("actions"),
    );
    let expanded = workflow
        .expand_local_reusable_workflows(sources)
        .and_then(|mut workflow| {
            workflow.expand_composite_actions(&actions)?;
            workflow.validate_supported_actions()?;
            Ok(workflow)
        });
    if let Err(error) = expanded {
        definition.error = Some(format!("{error:#}"));
    }
    definition
}

/// Events, schedules and push filters a Gitea workflow declares.
fn gitea_triggers(workflow: &GiteaWorkflow) -> WorkflowTriggersInfo {
    let mut info = WorkflowTriggersInfo::default();
    fn push(info: &mut WorkflowTriggersInfo, name: &str) {
        if !info.events.iter().any(|event| event == name) {
            info.events.push(name.to_string());
        }
    }
    match &workflow.on {
        WorkflowTriggers::Simple(name) => push(&mut info, name),
        WorkflowTriggers::Array(names) => {
            for name in names {
                push(&mut info, name);
            }
        }
        WorkflowTriggers::Single(trigger) => {
            if let Some(filter) = &trigger.push {
                push(&mut info, "push");
                if let Some(branches) = &filter.branches {
                    info.push_branches = branches.clone();
                }
            }
            if trigger.pull_request.is_some() {
                push(&mut info, "pull_request");
            }
            if trigger.pull_request_target.is_some() {
                push(&mut info, "pull_request_target");
            }
            if let Some(schedules) = &trigger.schedule {
                push(&mut info, "schedule");
                info.schedules = schedules.iter().map(|s| s.cron.clone()).collect();
            }
            if trigger.workflow_dispatch.is_some() {
                push(&mut info, "workflow_dispatch");
            }
            if trigger.workflow_call.is_some() {
                push(&mut info, "workflow_call");
            }
        }
    }
    info
}

/// `on.workflow_dispatch.inputs`, as declared.
fn gitea_inputs(workflow: &GiteaWorkflow) -> Vec<WorkflowInput> {
    let WorkflowTriggers::Single(trigger) = &workflow.on else {
        return Vec::new();
    };
    let Some(dispatch) = &trigger.workflow_dispatch else {
        return Vec::new();
    };
    let Some(inputs) = dispatch.get("inputs").and_then(|inputs| inputs.as_object()) else {
        return Vec::new();
    };
    inputs
        .iter()
        .map(|(name, spec)| {
            let kind = spec
                .get("type")
                .and_then(|value| value.as_str())
                .map(|value| match value {
                    "boolean" => WorkflowInputKind::Boolean,
                    "choice" => WorkflowInputKind::Choice,
                    // `environment` and anything else is carried as a string;
                    // dispatch refuses the ones it cannot validate.
                    _ => WorkflowInputKind::String,
                })
                .unwrap_or(WorkflowInputKind::String);
            WorkflowInput {
                name: name.clone(),
                kind,
                description: spec
                    .get("description")
                    .and_then(|value| value.as_str())
                    .map(str::to_string),
                required: spec.get("required").and_then(|value| value.as_bool()),
                default: spec.get("default").and_then(yaml_scalar),
                options: spec
                    .get("options")
                    .and_then(|value| value.as_array())
                    .map(|options| options.iter().filter_map(yaml_scalar).collect())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// Render a YAML scalar as the string a dispatch input carries.
fn yaml_scalar(value: &YamlValue) -> Option<String> {
    match value {
        YamlValue::String(text) => Some(text.clone()),
        YamlValue::Bool(flag) => Some(flag.to_string()),
        YamlValue::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Build one definition from the native `.ironforge-ci.yml`.
fn native_definition(yaml: &str) -> WorkflowDefinition {
    let mut definition = WorkflowDefinition {
        id: NATIVE_CONFIG_PATH.to_string(),
        path: NATIVE_CONFIG_PATH.to_string(),
        name: NATIVE_CONFIG_PATH.trim_start_matches('.').to_string(),
        format: WorkflowFormat::Native,
        triggers: WorkflowTriggersInfo::default(),
        manual: ManualTrigger::None,
        inputs: Vec::new(),
        jobs: Vec::new(),
        error: None,
    };
    match rg_core::yaml::from_str::<crate::config::CiConfig>(yaml) {
        Ok(config) => {
            let mut jobs: Vec<String> = config.jobs.keys().cloned().collect();
            jobs.sort();
            definition.jobs = jobs;
            // A native job with `when: manual` pauses the pipeline; there is
            // no workflow-level dispatch, so this is reported separately.
            if config
                .jobs
                .values()
                .any(|job| job.when.as_deref() == Some("manual"))
            {
                definition.manual = ManualTrigger::Job;
            }
        }
        Err(error) => definition.error = Some(format!("invalid {NATIVE_CONFIG_PATH}: {error}")),
    }
    definition
}

#[cfg(test)]
mod tests {
    use super::*;
    use rg_core::ci::workflow::Lookup;

    /// Commit `files` into a fresh repository and return its commit SHA.
    fn commit(dir: &std::path::Path, files: &[(&str, &str)]) -> String {
        for (relative, contents) in files {
            let path = dir.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, contents).unwrap();
        }
        let git = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
        assert!(git.run(&["init"], Some(dir)).unwrap().success());
        assert!(git
            .run(&["config", "user.name", "CI"], Some(dir))
            .unwrap()
            .success());
        assert!(git
            .run(&["config", "user.email", "ci@example.com"], Some(dir))
            .unwrap()
            .success());
        assert!(git.run(&["add", "-A"], Some(dir)).unwrap().success());
        assert!(git
            .run(&["commit", "-m", "workflows"], Some(dir))
            .unwrap()
            .success());
        git.run(&["rev-parse", "HEAD"], Some(dir))
            .unwrap()
            .stdout_str()
            .trim()
            .to_owned()
    }

    const DISPATCH: &str = r#"
name: Release
on:
  workflow_dispatch:
    inputs:
      target:
        description: Where to deploy
        required: true
        type: string
      dry_run:
        type: boolean
        default: "false"
      region:
        type: choice
        options: [eu, us]
jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - run: echo deploying
"#;

    #[test]
    fn every_workflow_file_becomes_its_own_definition() {
        let temp = tempfile::tempdir().unwrap();
        let sha = commit(
            temp.path(),
            &[
                (".gitea/workflows/release.yml", DISPATCH),
                (
                    ".gitea/workflows/ci.yaml",
                    "name: CI\non: push\njobs:\n  build:\n    steps: [{run: echo build}]\n",
                ),
            ],
        );
        let catalog = catalog(temp.path(), &sha).unwrap();
        let ids: Vec<&str> = catalog
            .workflows
            .iter()
            .map(|workflow| workflow.id.as_str())
            .collect();
        // Paths are the stable ids, and both extensions are read.
        assert_eq!(
            ids,
            vec![".gitea/workflows/ci.yaml", ".gitea/workflows/release.yml"]
        );
        let release = &catalog.workflows[1];
        assert_eq!(release.name, "Release");
        assert_eq!(release.format, WorkflowFormat::GiteaActions);
        assert_eq!(release.triggers.events, vec!["workflow_dispatch"]);
        assert_eq!(release.manual, ManualTrigger::Dispatch);
        assert_eq!(release.jobs, vec!["deploy"]);
        assert!(release.error.is_none(), "{:?}", release.error);
    }

    #[test]
    fn dispatch_inputs_are_reported_with_their_types_and_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let sha = commit(temp.path(), &[(".gitea/workflows/release.yml", DISPATCH)]);
        let catalog = catalog(temp.path(), &sha).unwrap();
        let inputs = &catalog.workflows[0].inputs;
        let by_name = |name: &str| inputs.iter().find(|input| input.name == name).unwrap();
        assert_eq!(by_name("target").kind, WorkflowInputKind::String);
        assert_eq!(by_name("target").required, Some(true));
        assert_eq!(by_name("dry_run").kind, WorkflowInputKind::Boolean);
        assert_eq!(by_name("dry_run").default.as_deref(), Some("false"));
        assert_eq!(by_name("region").kind, WorkflowInputKind::Choice);
        assert_eq!(by_name("region").options, vec!["eu", "us"]);
    }

    #[test]
    fn a_broken_workflow_is_listed_with_its_reason_instead_of_vanishing() {
        let temp = tempfile::tempdir().unwrap();
        let sha = commit(
            temp.path(),
            &[
                (
                    ".gitea/workflows/broken.yml",
                    "on: push\njobs: [not a map]\n",
                ),
                (".gitea/workflows/good.yml", "on: push\njobs: {}\n"),
            ],
        );
        let catalog = catalog(temp.path(), &sha).unwrap();
        assert_eq!(catalog.workflows.len(), 2);
        let broken = catalog.find(".gitea/workflows/broken.yml");
        let Lookup::Found(broken) = broken else {
            panic!("broken workflow must still be listed");
        };
        assert!(!broken.can_run());
        assert!(broken.error.is_some());
    }

    #[test]
    fn the_native_config_is_a_definition_and_manual_jobs_are_not_a_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let sha = commit(
            temp.path(),
            &[(
                ".ironforge-ci.yml",
                "stages: [deploy]\ngate:\n  stage: deploy\n  when: manual\n  script: [echo hi]\n",
            )],
        );
        let catalog = catalog(temp.path(), &sha).unwrap();
        assert_eq!(catalog.workflows.len(), 1);
        let native = &catalog.workflows[0];
        assert_eq!(native.format, WorkflowFormat::Native);
        assert_eq!(native.id, NATIVE_CONFIG_PATH);
        assert_eq!(native.jobs, vec!["gate"]);
        // A manual *job* is not a workflow dispatch: dispatching would run
        // every job immediately instead of pausing at the gate.
        assert_eq!(native.manual, ManualTrigger::Job);
        assert!(native.inputs.is_empty());
    }

    #[test]
    fn duplicate_names_are_ambiguous_and_paths_are_not() {
        let temp = tempfile::tempdir().unwrap();
        let sha = commit(
            temp.path(),
            &[
                (
                    ".gitea/workflows/a.yml",
                    "name: Deploy\non: push\njobs: {build: {steps: [{run: echo a}]}}\n",
                ),
                (
                    ".gitea/workflows/b.yml",
                    "name: Deploy\non: push\njobs: {build: {steps: [{run: echo b}]}}\n",
                ),
            ],
        );
        let catalog = catalog(temp.path(), &sha).unwrap();
        match catalog.find("Deploy") {
            Lookup::Ambiguous(matches) => {
                assert_eq!(matches.len(), 2);
                assert_eq!(matches[0].id, ".gitea/workflows/a.yml");
                assert_eq!(matches[1].id, ".gitea/workflows/b.yml");
            }
            other => panic!("expected ambiguity, got {other:?}"),
        }
        let Lookup::Found(found) = catalog.find(".gitea/workflows/b.yml") else {
            panic!("a path must resolve");
        };
        assert_eq!(found.name, "Deploy");
        // A leading "./" is noise, not a different workflow.
        assert!(matches!(
            catalog.find("./.gitea/workflows/b.yml"),
            Lookup::Found(_)
        ));
        assert!(matches!(catalog.find("missing"), Lookup::Missing));
    }

    #[test]
    fn a_workflow_with_an_unsupported_action_reports_it_rather_than_listing_a_dead_run() {
        let temp = tempfile::tempdir().unwrap();
        let sha = commit(
            temp.path(),
            &[(
                ".gitea/workflows/node.yml",
                "on: push\njobs:\n  build:\n    steps:\n      - uses: actions/setup-node@v4\n",
            )],
        );
        let catalog = catalog(temp.path(), &sha).unwrap();
        let workflow = &catalog.workflows[0];
        let error = workflow.error.as_deref().unwrap_or_default();
        assert!(error.contains("actions-v1"), "{error}");
        assert!(!workflow.can_run());
    }

    #[test]
    fn a_repository_without_workflows_has_an_empty_catalog() {
        let temp = tempfile::tempdir().unwrap();
        let sha = commit(temp.path(), &[("README.md", "hello\n")]);
        let catalog = catalog(temp.path(), &sha).unwrap();
        assert!(catalog.workflows.is_empty());
    }
}
