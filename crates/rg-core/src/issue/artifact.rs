//! Versioned issue documents and links. URLs are validated for storage only.

use chrono::Utc;
use reqwest::Url;
use rg_db::entities::{
    audit_log, issue, issue_artifact as artifact, issue_artifact_version as version, user,
};
use rg_db::ops::{issue_artifact_ops as ops, issue_ops};
use sea_orm::{ActiveModelTrait, DatabaseConnection, DatabaseTransaction, EntityTrait, Set};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, CoreResult};

pub const MAX_TITLE_BYTES: usize = 256;
pub const MAX_BODY_BYTES: usize = 32 * 1024;
pub const MAX_URL_BYTES: usize = 2048;

#[derive(serde::Serialize)]
pub enum Change {
    Create {
        kind: String,
        title: String,
        body: Option<String>,
        url: Option<String>,
    },
    Edit {
        id: i64,
        expected_version: i64,
        title: Option<String>,
        body: Option<String>,
        url: Option<String>,
    },
    Delete {
        id: i64,
        expected_version: i64,
    },
    Restore {
        id: i64,
        expected_version: i64,
    },
    RestoreVersion {
        id: i64,
        expected_version: i64,
        source_version: i64,
    },
}

pub const DELETE_OPERATION: &str = "delete";

pub struct Actor {
    pub user_id: i64,
    pub token_id: Option<i64>,
}

pub struct Snapshot {
    pub artifact: artifact::Model,
    pub version: version::Model,
    pub replay: bool,
}

async fn current(db: &DatabaseConnection, repo: i64, number: i64) -> CoreResult<issue::Model> {
    issue_ops::find_by_repo_and_number(db, repo, number)
        .await?
        .ok_or_else(|| CoreError::not_found("issue not found"))
}

pub async fn list(
    db: &DatabaseConnection,
    repo: i64,
    number: i64,
    kind: Option<&str>,
    deleted: bool,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<artifact::Model>, u64)> {
    let issue = current(db, repo, number).await?;
    Ok(ops::list(db, &issue, kind, deleted, offset, limit).await?)
}

pub async fn history(
    db: &DatabaseConnection,
    repo: i64,
    number: i64,
    id: i64,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<version::Model>, u64)> {
    let issue = current(db, repo, number).await?;
    let artifact = ops::find(db, &issue, id)
        .await?
        .ok_or_else(artifact_missing)?;
    Ok(ops::history(db, &issue, &artifact, offset, limit).await?)
}

pub async fn get(
    db: &DatabaseConnection,
    repo: i64,
    number: i64,
    id: i64,
    version: Option<i64>,
) -> CoreResult<Snapshot> {
    let issue = current(db, repo, number).await?;
    let artifact = ops::find(db, &issue, id)
        .await?
        .ok_or_else(artifact_missing)?;
    if artifact.deleted {
        return Err(artifact_missing());
    }
    let wanted = version.unwrap_or(artifact.version);
    // A version written after the scoped metadata lookup must not become
    // visible if the issue moved in the meantime.
    if wanted > artifact.version {
        return Err(version_missing());
    }
    let version = ops::version(db, id, wanted)
        .await?
        .filter(|version| version.operation.as_deref() != Some(DELETE_OPERATION))
        .ok_or_else(version_missing)?;
    Ok(Snapshot {
        artifact,
        version,
        replay: false,
    })
}

pub async fn write(
    db: &DatabaseConnection,
    repo: i64,
    number: i64,
    actor: Actor,
    idempotency_key: Option<&str>,
    change: Change,
) -> CoreResult<Snapshot> {
    let tx = super::relations::begin_graph_write(db, repo).await?;
    let issue = super::reopen::current_issue_for_write(&tx, repo, number).await?;
    let writer = crate::repo::service::discussion_access(&tx, repo, actor.user_id).await?;
    if !writer && issue.author_id != actor.user_id {
        return Err(CoreError::forbidden(
            "only the issue author or a repository writer may change artifacts",
        ));
    }
    if !writer && issue.is_locked {
        return Err(CoreError::coded(
            403,
            "DISCUSSION_LOCKED",
            "issue discussion is locked",
        ));
    }

    // This hash is scoped to the actor, credential and stable issue. It is
    // checked after authorization and uses the same transaction as the write.
    let receipt = idempotency_key
        .map(|key| -> CoreResult<_> {
            let scope = format!(
                "{}:{}:{}:{key}",
                issue.id,
                actor.user_id,
                actor.token_id.unwrap_or(0)
            );
            let request = serde_json::to_vec(&change).map_err(CoreError::internal)?;
            Ok((
                hex::encode(Sha256::digest(scope)),
                hex::encode(Sha256::digest(request)),
            ))
        })
        .transpose()?;
    if let Some((key, hash)) = &receipt {
        if let Some(version) = ops::receipt(&tx, key).await? {
            if version.request_hash.as_ref() != Some(hash) {
                return Err(CoreError::coded(
                    422,
                    "IDEMPOTENCY_KEY_REUSED",
                    "this Idempotency-Key was already used with a different artifact request",
                ));
            }
            let artifact = ops::find(&tx, &issue, version.artifact_id)
                .await?
                .ok_or_else(artifact_missing)?;
            // A receipt can carry document bytes even if the original change
            // only renamed the document. Keep deleted content inaccessible.
            if artifact.deleted && version.operation.as_deref() != Some(DELETE_OPERATION) {
                return Err(artifact_missing());
            }
            tx.commit().await?;
            return Ok(Snapshot {
                artifact,
                version,
                replay: true,
            });
        }
    }

    let now = Utc::now();
    let who = Some(actor.user_id);
    let revision = match change {
        Change::Create {
            kind,
            title,
            body,
            url,
        } => {
            let title = validate_title(&title)?;
            let (body, url) = validate_content(&kind, body, url)?;
            let artifact = artifact::ActiveModel {
                issue_id: Set(issue.id),
                kind: Set(kind),
                title: Set(title),
                version: Set(1),
                deleted: Set(false),
                created_by: Set(who),
                updated_by: Set(who),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(&tx)
            .await?;
            Revision {
                artifact,
                body,
                url,
                operation: "create",
                restored_from_version: None,
            }
        }
        Change::Edit {
            id,
            expected_version,
            title,
            body,
            url,
        } => {
            revise(
                &tx,
                &issue,
                id,
                expected_version,
                who,
                now,
                Action::Edit { title, body, url },
            )
            .await?
        }
        Change::Delete {
            id,
            expected_version,
        } => revise(&tx, &issue, id, expected_version, who, now, Action::Delete).await?,
        Change::Restore {
            id,
            expected_version,
        } => revise(&tx, &issue, id, expected_version, who, now, Action::Restore).await?,
        Change::RestoreVersion {
            id,
            expected_version,
            source_version,
        } => {
            revise(
                &tx,
                &issue,
                id,
                expected_version,
                who,
                now,
                Action::RestoreVersion(source_version),
            )
            .await?
        }
    };

    let Revision {
        artifact,
        body,
        url,
        operation,
        restored_from_version,
    } = revision;
    let (key_hash, request_hash) = receipt.unzip();
    let version = version::ActiveModel {
        artifact_id: Set(artifact.id),
        version: Set(artifact.version),
        title: Set(artifact.title.clone()),
        body: Set(body),
        url: Set(url),
        operation: Set(Some(operation.into())),
        restored_from_version: Set(restored_from_version),
        updated_by: Set(who),
        updated_at: Set(artifact.updated_at),
        key_hash: Set(key_hash),
        request_hash: Set(request_hash),
    }
    .insert(&tx)
    .await?;
    if matches!(operation, DELETE_OPERATION | "restore" | "restore_version") {
        audit_lifecycle(&tx, &issue, &actor, &version, operation).await?;
    }
    tx.commit().await?;
    Ok(Snapshot {
        artifact,
        version,
        replay: false,
    })
}

async fn audit_lifecycle(
    tx: &DatabaseTransaction,
    issue: &issue::Model,
    actor: &Actor,
    version: &version::Model,
    operation: &str,
) -> CoreResult<()> {
    let username = user::Entity::find_by_id(actor.user_id)
        .one(tx)
        .await?
        .map(|user| user.username);
    let details = serde_json::json!({
        "repo_id": issue.repo_id,
        "issue_id": issue.id,
        "number": issue.number,
        "version": version.version,
        "restored_from_version": version.restored_from_version,
        "access_token_id": actor.token_id,
    });
    audit_log::ActiveModel {
        user_id: Set(Some(actor.user_id)),
        username: Set(username),
        action: Set(format!("issue_artifact.{operation}")),
        resource_type: Set(Some("issue_artifact".into())),
        resource_id: Set(Some(version.artifact_id)),
        details: Set(Some(details.to_string())),
        created_at: Set(version.updated_at),
        ..Default::default()
    }
    .insert(tx)
    .await?;
    Ok(())
}

struct Revision {
    artifact: artifact::Model,
    body: Option<String>,
    url: Option<String>,
    operation: &'static str,
    restored_from_version: Option<i64>,
}

enum Action {
    Edit {
        title: Option<String>,
        body: Option<String>,
        url: Option<String>,
    },
    Delete,
    Restore,
    RestoreVersion(i64),
}

async fn revise(
    tx: &DatabaseTransaction,
    issue: &issue::Model,
    id: i64,
    expected_version: i64,
    actor: Option<i64>,
    now: chrono::DateTime<Utc>,
    action: Action,
) -> CoreResult<Revision> {
    if expected_version <= 0 {
        return Err(CoreError::invalid_input(
            "expected_version must be positive",
        ));
    }
    let artifact = ops::find(tx, issue, id)
        .await?
        .ok_or_else(artifact_missing)?;
    if artifact.version != expected_version {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            format!(
                "artifact has version {}; reload before writing",
                artifact.version
            ),
        ));
    }
    if artifact.deleted != matches!(action, Action::Restore) {
        return Err(CoreError::coded(
            409,
            "ARTIFACT_STATE_CONFLICT",
            if artifact.deleted {
                "restore the deleted artifact first"
            } else {
                "artifact is already active"
            },
        ));
    }
    let mut deleted = false;
    let mut restored_from_version = None;
    let (operation, title, body, url) = match action {
        Action::Edit { title, body, url } => {
            if title.is_none() && body.is_none() && url.is_none() {
                return Err(CoreError::invalid_input("provide at least one change"));
            }
            let title = match title {
                Some(title) => validate_title(&title)?,
                None => artifact.title.clone(),
            };
            let (body, url) = content_for_edit(tx, &artifact, body, url).await?;
            ("edit", title, body, url)
        }
        Action::RestoreVersion(source) => {
            if !(1..expected_version).contains(&source) {
                return Err(CoreError::invalid_input(
                    "source_version must be an earlier version",
                ));
            }
            let snapshot = ops::version(tx, id, source)
                .await?
                .filter(|entry| entry.operation.as_deref() != Some(DELETE_OPERATION))
                .ok_or_else(version_missing)?;
            restored_from_version = Some(source);
            (
                "restore_version",
                snapshot.title,
                snapshot.body,
                snapshot.url,
            )
        }
        Action::Delete | Action::Restore => {
            let snapshot = ops::version(tx, id, artifact.version)
                .await?
                .ok_or_else(version_missing)?;
            deleted = matches!(action, Action::Delete);
            let operation = if deleted { DELETE_OPERATION } else { "restore" };
            (operation, snapshot.title, snapshot.body, snapshot.url)
        }
    };
    let next = artifact
        .version
        .checked_add(1)
        .ok_or_else(|| CoreError::conflict("artifact version limit reached"))?;
    let mut update: artifact::ActiveModel = artifact.into();
    update.title = Set(title);
    update.version = Set(next);
    update.deleted = Set(deleted);
    update.updated_by = Set(actor);
    update.updated_at = Set(now);
    Ok(Revision {
        artifact: update.update(tx).await?,
        body,
        url,
        operation,
        restored_from_version,
    })
}

async fn content_for_edit(
    tx: &DatabaseTransaction,
    artifact: &artifact::Model,
    body: Option<String>,
    url: Option<String>,
) -> CoreResult<(Option<String>, Option<String>)> {
    if body.is_some() || url.is_some() {
        return validate_content(&artifact.kind, body, url);
    }
    let current = ops::version(tx, artifact.id, artifact.version)
        .await?
        .ok_or_else(version_missing)?;
    Ok((current.body, current.url))
}

fn validate_title(title: &str) -> CoreResult<String> {
    let title = title.trim_matches(' ');
    if title.is_empty() || title.len() > MAX_TITLE_BYTES || title.chars().any(control) {
        return Err(CoreError::invalid_input(
            "artifact title must be 1–256 UTF-8 bytes without control characters",
        ));
    }
    Ok(title.to_owned())
}

fn validate_content(
    kind: &str,
    body: Option<String>,
    url: Option<String>,
) -> CoreResult<(Option<String>, Option<String>)> {
    match (kind, body, url) {
        ("text" | "markdown", Some(body), None) => {
            let length = body.len();
            let body = body.replace("\r\n", "\n");
            if length > MAX_BODY_BYTES
                || body.trim().is_empty()
                || body
                    .chars()
                    .any(|ch| control(ch) && !matches!(ch, '\n' | '\t'))
            {
                return Err(CoreError::invalid_input(
                    "artifact document requires text up to 32 KiB without control characters other than newline and tab",
                ));
            }
            Ok((Some(body), None))
        }
        ("link", None, Some(url)) => {
            let authority = url
                .split_once("://")
                .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
                .filter(|authority| !authority.is_empty() && !authority.contains('@'));
            if url.len() > MAX_URL_BYTES
                || authority.is_none()
                || url
                    .chars()
                    .any(|ch| control(ch) || ch.is_whitespace() || ch == '\\')
                || !Url::parse(&url)
                    .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            {
                return Err(CoreError::invalid_input("artifact link must be an absolute HTTP(S) URL up to 2048 UTF-8 bytes without credentials or whitespace"));
            }
            Ok((None, Some(url)))
        }
        _ => Err(CoreError::invalid_input(
            "text and markdown artifacts require a body; link artifacts require a URL",
        )),
    }
}

fn control(ch: char) -> bool {
    ch.is_control()
        || matches!(ch,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' |
            '\u{2066}'..='\u{2069}' | '\u{feff}'
        )
}

fn artifact_missing() -> CoreError {
    CoreError::not_found("artifact not found on this issue")
}

fn version_missing() -> CoreError {
    CoreError::not_found("artifact version not found")
}
