//! Shared configuration selection and dispatch checks for both CI runners.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use rg_db::entities::{ci_environment, pipeline, pipeline_job, repository};
use rg_db::ops::{ci_environment_ops, ci_scope_ops, ci_secret_ops, ci_variable_ops, repo_ops};
use sea_orm::DatabaseConnection;
use serde::Serialize;

use crate::auth::encryption::{decrypt, derive_key};

pub const RESERVED: &[&str] = &[
    "CI",
    "IRONFORGE",
    "CI_PIPELINE_ID",
    "CI_COMMIT_SHA",
    "CI_SHA",
    "CI_REF",
    "CI_EVENT",
    "CI_JOB_TOKEN",
    "CI_OIDC_TOKEN_URL",
    "HOME",
    "PATH",
];
pub const OUTPUT_ENV_PREFIX: &str = "IRONFORGE_CI_OUTPUT_";

pub fn valid_ci_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('_' | 'A'..='Z'))
        && chars.all(|ch| matches!(ch, '_' | 'A'..='Z' | '0'..='9'))
        && name.len() <= 100
        && !is_reserved(name)
}

pub fn is_reserved(name: &str) -> bool {
    RESERVED.contains(&name) || name.starts_with(OUTPUT_ENV_PREFIX)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Organization,
    Repository,
    Environment,
}

impl Layer {
    fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::Repository => "repository",
            Self::Environment => "environment",
        }
    }
}

struct Entry {
    name: String,
    layer: Layer,
    secret: bool,
    payload: String,
}

impl Entry {
    fn priority(&self) -> (bool, Layer) {
        (self.secret, self.layer)
    }
}

#[derive(Serialize)]
pub struct Source {
    pub name: String,
    pub kind: &'static str,
    pub scope: &'static str,
    pub effective: Option<bool>,
}

pub struct ResolvedConfiguration {
    pub values: BTreeMap<String, String>,
    pub masks: Vec<String>,
}

async fn candidates(
    db: &DatabaseConnection,
    repo: &repository::Model,
    environment_name: Option<&str>,
    environment_id: Option<i64>,
    include_org: bool,
    include_secrets: bool,
) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    if include_org {
        for entry in ci_scope_ops::eligible(db, repo).await? {
            if include_secrets || entry.kind == "variable" {
                entries.push(Entry {
                    name: entry.name,
                    layer: Layer::Organization,
                    secret: entry.kind == "secret",
                    payload: entry.payload,
                });
            }
        }
    }
    for var in ci_variable_ops::list_by_repo(db, repo.id).await? {
        let layer = if var.environment.is_empty() {
            Layer::Repository
        } else if environment_name == Some(var.environment.as_str()) {
            Layer::Environment
        } else {
            continue;
        };
        entries.push(Entry {
            name: var.name,
            layer,
            secret: false,
            payload: var.value,
        });
    }
    if include_secrets {
        for item in ci_secret_ops::list_by_repo(db, repo.id).await? {
            entries.push(Entry {
                name: item.name,
                layer: Layer::Repository,
                secret: true,
                payload: item.encrypted_value,
            });
        }
        if let Some(env) = environment_id {
            for item in ci_scope_ops::env_list(db, env).await? {
                entries.push(Entry {
                    name: item.name,
                    layer: Layer::Environment,
                    secret: true,
                    payload: item.encrypted_value,
                });
            }
        }
    }
    entries.retain(|entry| valid_ci_name(&entry.name));
    entries.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| b.priority().cmp(&a.priority()))
    });
    Ok(entries)
}

pub async fn describe(
    db: &DatabaseConnection,
    repo: &repository::Model,
    environment: Option<&ci_environment::Model>,
    disclose_org: bool,
) -> Result<Vec<Source>> {
    let entries = candidates(
        db,
        repo,
        environment.map(|env| env.name.as_str()),
        environment.map(|env| env.id),
        disclose_org,
        true,
    )
    .await?;
    let mut sources = Vec::with_capacity(entries.len());
    for group in entries.chunk_by(|a, b| a.name == b.name) {
        for (position, entry) in group.iter().enumerate() {
            let may_have_hidden_secret =
                position == 0 && !entry.secret && repo.org_id.is_some() && !disclose_org;
            sources.push(Source {
                name: entry.name.clone(),
                kind: if entry.secret { "secret" } else { "variable" },
                scope: entry.layer.as_str(),
                effective: (!may_have_hidden_secret).then_some(position == 0),
            });
        }
    }
    Ok(sources)
}

pub async fn current_approval_count(
    db: &DatabaseConnection,
    repo: &repository::Model,
    job_id: i64,
    environment: &ci_environment::Model,
) -> Result<u64> {
    let allowed: Vec<i64> = environment
        .allowed_approver_ids
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let mut count = 0;
    for approval in ci_environment_ops::list_approvals(db, job_id).await? {
        let actor = Some(approval.approved_by);
        if approval.environment_id == environment.id
            && crate::agent::is_human_account(db, approval.approved_by).await?
            && crate::repo::service::ci_dispatch_access(db, repo, approval.approved_by, false)
                .await?
            && (allowed.contains(&approval.approved_by)
                || crate::repo::service::can_admin_repo(db, repo, actor).await?)
        {
            count += 1;
        }
    }
    Ok(count)
}

pub async fn resolve_for_job(
    db: &DatabaseConnection,
    pipeline: &pipeline::Model,
    job: Option<&pipeline_job::Model>,
    key: Option<&str>,
) -> Result<ResolvedConfiguration> {
    if pipeline.repo_id <= 0 {
        return Ok(ResolvedConfiguration {
            values: BTreeMap::new(),
            masks: Vec::new(),
        });
    }
    let repo = repo_ops::find_by_id(db, pipeline.repo_id)
        .await?
        .context("CI job repository no longer exists")?;
    let environment_name = job.and_then(|job| job.environment_name.as_deref());
    if let Some(job) = job {
        if let Some(id) = job.environment_id {
            let env = ci_environment_ops::find_by_id(db, id)
                .await?
                .filter(|env| env.repo_id == repo.id)
                .context("CI job environment no longer exists in this repository")?;
            if env.protected
                && (env.required_approvals <= 0
                    || current_approval_count(db, &repo, job.id, &env).await?
                        < env.required_approvals as u64)
            {
                anyhow::bail!("protected CI environment approvals are no longer valid");
            }
            return resolve_entries(
                db,
                pipeline,
                Some(job),
                &repo,
                Some(&env.name),
                Some(id),
                key,
            )
            .await;
        } else if let Some(name) = environment_name {
            if ci_environment_ops::find_by_name(db, repo.id, name)
                .await?
                .is_some_and(|env| env.protected)
            {
                anyhow::bail!("protected CI environment was created after the job was queued");
            }
        }
    }
    resolve_entries(db, pipeline, job, &repo, environment_name, None, key).await
}

async fn resolve_entries(
    db: &DatabaseConnection,
    pipeline: &pipeline::Model,
    job: Option<&pipeline_job::Model>,
    repo: &repository::Model,
    environment_name: Option<&str>,
    environment_id: Option<i64>,
    key: Option<&str>,
) -> Result<ResolvedConfiguration> {
    let draft = crate::repo::draft::find_namespace(db, repo.id, &pipeline.ref_name)
        .await?
        .is_some();
    let untrusted = draft
        || pipeline.trigger_type.starts_with("pull_request")
        || pipeline.ref_name.starts_with("refs/pull/");
    let actor_allowed = match pipeline.triggered_by {
        Some(actor) => crate::repo::service::ci_dispatch_access(db, repo, actor, true).await?,
        None => true,
    };
    let trusted = !untrusted && actor_allowed;
    let key = key.map(derive_key);
    let entries = candidates(
        db,
        repo,
        environment_name.filter(|_| trusted),
        environment_id.filter(|_| trusted),
        trusted,
        trusted && key.is_some(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("failed to load CI configuration"))?;
    let mut values = BTreeMap::new();
    let mut masks = Vec::new();
    for group in entries.chunk_by(|a, b| a.name == b.name) {
        let entry = &group[0];
        let value = if entry.secret {
            let key = key.as_ref().context("CI encryption key unavailable")?;
            let value = decrypt(&entry.payload, key)
                .map_err(|_| anyhow::anyhow!("could not decrypt CI Secret"))?;
            masks.push(value.clone());
            value
        } else {
            entry.payload.clone()
        };
        values.insert(entry.name.clone(), value);
        if let Some(job) = job {
            tracing::info!(
                job_id = job.id, name = %entry.name, secret = entry.secret,
                scope = entry.layer.as_str(), "resolved CI configuration source"
            );
        }
    }
    Ok(ResolvedConfiguration { values, masks })
}
