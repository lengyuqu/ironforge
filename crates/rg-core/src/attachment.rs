//! Durable Issue, pull-request and comment attachments.

use crate::blob_storage::{BlobKey, BlobStorage};
use crate::error::{CoreError, CoreResult};
use anyhow::Context;
use chrono::Utc;
use rg_db::entities::attachment::{ActiveModel, Model as Attachment};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait,
};
use std::path::Path;
use uuid::Uuid;

pub const MAX_ATTACHMENT_SIZE: usize = 100 * 1024 * 1024;
pub const DEFAULT_REPO_ATTACHMENT_QUOTA: i64 = 1024 * 1024 * 1024;

const ALLOWED_EXTENSIONS: &[&str] = &[
    "avif",
    "cpuprofile",
    "csv",
    "dmp",
    "docx",
    "fodg",
    "fodp",
    "fods",
    "fodt",
    "gif",
    "gz",
    "jpeg",
    "jpg",
    "json",
    "jsonc",
    "log",
    "md",
    "mov",
    "mp4",
    "odf",
    "odg",
    "odp",
    "ods",
    "odt",
    "patch",
    "pdf",
    "png",
    "pptx",
    "svg",
    "tgz",
    "txt",
    "webm",
    "webp",
    "xls",
    "xlsx",
    "zip",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttachmentTarget {
    Issue(i64),
    PullRequest(i64),
    IssueComment(i64),
    ReviewComment(i64),
    PrReview(i64),
}

impl AttachmentTarget {
    pub fn id(self) -> i64 {
        match self {
            Self::Issue(id)
            | Self::PullRequest(id)
            | Self::IssueComment(id)
            | Self::ReviewComment(id)
            | Self::PrReview(id) => id,
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            Self::Issue(_) => "issue",
            Self::PullRequest(_) => "pull-request",
            Self::IssueComment(_) => "issue-comment",
            Self::ReviewComment(_) => "inline-review-comment",
            Self::PrReview(_) => "pr-review",
        }
    }

    pub fn matches(self, attachment: &Attachment) -> bool {
        match self {
            Self::Issue(id) => attachment.issue_id == Some(id),
            Self::PullRequest(id) => attachment.pull_request_id == Some(id),
            Self::IssueComment(id) => attachment.issue_comment_id == Some(id),
            Self::ReviewComment(id) => attachment.review_comment_id == Some(id),
            Self::PrReview(id) => attachment.pr_review_id == Some(id),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn create_attachment(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    repo_id: i64,
    uploader_id: i64,
    target: AttachmentTarget,
    filename: &str,
    content_type: &str,
    data: &[u8],
) -> CoreResult<Attachment> {
    let prepared = prepare_attachment(db, repo_id, filename, data.len() as u64).await?;
    storage
        .put(&prepared.key, data)
        .await
        .context("failed to store attachment blob")?;
    persist_attachment(
        db,
        storage,
        repo_id,
        uploader_id,
        target,
        prepared,
        content_type,
    )
    .await
}

/// Persist an attachment from a bounded temporary file without buffering the
/// complete upload in application memory.
#[allow(clippy::too_many_arguments)]
pub async fn create_attachment_from_file(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    repo_id: i64,
    uploader_id: i64,
    target: AttachmentTarget,
    filename: &str,
    content_type: &str,
    source: &Path,
    size: u64,
) -> CoreResult<Attachment> {
    create_attachment_with_receipt(
        db,
        storage,
        repo_id,
        uploader_id,
        target,
        filename,
        content_type,
        source,
        size,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn create_attachment_with_receipt(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    repo_id: i64,
    uploader_id: i64,
    target: AttachmentTarget,
    filename: &str,
    content_type: &str,
    source: &Path,
    size: u64,
    receipt: Option<&crate::write_receipt::Key>,
) -> CoreResult<Attachment> {
    let actual_size = tokio::fs::metadata(source)
        .await
        .context("failed to inspect attachment upload")?
        .len();
    if actual_size != size {
        return Err(CoreError::internal(
            "attachment upload size changed before storage",
        ));
    }
    let tx = crate::issue::relations::begin_graph_write(db, repo_id).await?;
    authorize_upload(&tx, repo_id, uploader_id, target).await?;
    if let Some(receipt) = receipt {
        if let Some(previous) = receipt.existing(&tx).await? {
            let row = rg_db::entities::attachment::Entity::find_by_id(previous.object_id)
                .one(&tx)
                .await?
                .filter(|row| row.repo_id == repo_id && target.matches(row))
                .ok_or_else(|| {
                    CoreError::conflict("the attachment recorded for this recovery ID was deleted")
                })?;
            tx.commit().await?;
            return Ok(row);
        }
    }
    let prepared = prepare_attachment(&tx, repo_id, filename, size).await?;
    let key = prepared.key.clone();
    storage
        .put_file(&key, source)
        .await
        .context("failed to store attachment blob")?;
    let result = async {
        let row = attachment_model(repo_id, uploader_id, target, prepared, content_type)
            .insert(&tx)
            .await?;
        if let Some(receipt) = receipt {
            receipt.record(&tx, row.id, target.id()).await?;
        }
        Ok::<_, CoreError>(row)
    }
    .await;
    match result {
        Ok(row) => {
            // Commit errors can be ambiguous. Leave the blob so an already
            // committed database row always keeps its contents.
            tx.commit().await?;
            Ok(row)
        }
        Err(error) => {
            let _ = tx.rollback().await;
            let _ = storage.delete(&key).await;
            Err(error)
        }
    }
}

async fn authorize_upload(
    tx: &DatabaseTransaction,
    repo_id: i64,
    actor: i64,
    target: AttachmentTarget,
) -> CoreResult<()> {
    use rg_db::entities::{issue_comment, pr_review, pull_discussion_lock, review_comment};
    use rg_db::ops::{issue_ops, pull_request_ops};
    let writer = crate::repo::service::discussion_access(tx, repo_id, actor).await?;
    let (issue_id, pr_id, author) = match target {
        AttachmentTarget::Issue(id) => (Some(id), None, None),
        AttachmentTarget::PullRequest(id) => (None, Some(id), None),
        AttachmentTarget::IssueComment(id) => {
            let row = issue_comment::Entity::find_by_id(id)
                .one(tx)
                .await?
                .ok_or_else(|| CoreError::not_found("attachment parent not found"))?;
            (Some(row.issue_id), None, Some(row.author_id))
        }
        AttachmentTarget::ReviewComment(id) => {
            let row = review_comment::Entity::find_by_id(id)
                .one(tx)
                .await?
                .ok_or_else(|| CoreError::not_found("attachment parent not found"))?;
            (None, Some(row.pr_id), Some(row.author_id))
        }
        AttachmentTarget::PrReview(id) => {
            let row = pr_review::Entity::find_by_id(id)
                .one(tx)
                .await?
                .filter(|review| review.repo_id == repo_id)
                .ok_or_else(|| CoreError::not_found("attachment parent not found"))?;
            (None, Some(row.pr_id), Some(row.reviewer_id))
        }
    };
    let (parent_author, locked) = if let Some(id) = issue_id {
        let issue = issue_ops::find_by_id(tx, id)
            .await?
            .filter(|row| row.repo_id == repo_id && row.deleted_at.is_none())
            .ok_or_else(|| CoreError::not_found("attachment parent not found"))?;
        (issue.author_id, issue.is_locked)
    } else {
        let pr = pull_request_ops::find_by_id(tx, pr_id.expect("PR target"))
            .await?
            .filter(|row| row.repo_id == repo_id)
            .ok_or_else(|| CoreError::not_found("attachment parent not found"))?;
        let locked = pull_discussion_lock::Entity::find_by_id(pr.id)
            .one(tx)
            .await?
            .is_some();
        (pr.author_id, locked)
    };
    if !writer && (actor != author.unwrap_or(parent_author) || (author.is_some() && locked)) {
        return Err(CoreError::forbidden(
            "write access denied for attachment parent",
        ));
    }
    Ok(())
}

struct PreparedAttachment {
    filename: String,
    uuid: String,
    key: BlobKey,
    size: i64,
}

async fn prepare_attachment(
    db: &impl ConnectionTrait,
    repo_id: i64,
    filename: &str,
    size: u64,
) -> CoreResult<PreparedAttachment> {
    let filename = validate_filename(filename)?;
    if size == 0 {
        return Err(CoreError::invalid_input("attachment cannot be empty"));
    }
    if size > MAX_ATTACHMENT_SIZE as u64 {
        return Err(CoreError::invalid_input(
            "attachment exceeds the 100 MiB file limit",
        ));
    }
    let size = i64::try_from(size)
        .map_err(|_| CoreError::invalid_input("attachment size is too large"))?;
    let current_size = rg_db::ops::attachment_ops::repo_size(db, repo_id).await?;
    if current_size.saturating_add(size) > DEFAULT_REPO_ATTACHMENT_QUOTA {
        return Err(CoreError::invalid_input(
            "repository attachment quota exceeded",
        ));
    }

    let uuid = Uuid::new_v4().to_string();
    let repo_segment = repo_id.to_string();
    let key = BlobKey::from_segments([
        "attachments",
        repo_segment.as_str(),
        uuid.as_str(),
        filename.as_str(),
    ])
    .context("failed to build attachment blob key")?;
    Ok(PreparedAttachment {
        filename,
        uuid,
        key,
        size,
    })
}

#[allow(clippy::too_many_arguments)]
async fn persist_attachment(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    repo_id: i64,
    uploader_id: i64,
    target: AttachmentTarget,
    prepared: PreparedAttachment,
    content_type: &str,
) -> CoreResult<Attachment> {
    let key = prepared.key.clone();
    let model = attachment_model(repo_id, uploader_id, target, prepared, content_type);
    match rg_db::ops::attachment_ops::create(db, model).await {
        Ok(attachment) => Ok(attachment),
        Err(error) => {
            let _ = storage.delete(&key).await;
            Err(error
                .context("failed to persist attachment metadata")
                .into())
        }
    }
}
fn attachment_model(
    repo_id: i64,
    uploader_id: i64,
    target: AttachmentTarget,
    prepared: PreparedAttachment,
    content_type: &str,
) -> ActiveModel {
    let PreparedAttachment {
        filename,
        uuid,
        key,
        size,
    } = prepared;
    let (issue_id, pull_request_id, issue_comment_id, review_comment_id, pr_review_id) =
        match target {
            AttachmentTarget::Issue(id) => (Some(id), None, None, None, None),
            AttachmentTarget::PullRequest(id) => (None, Some(id), None, None, None),
            AttachmentTarget::IssueComment(id) => (None, None, Some(id), None, None),
            AttachmentTarget::ReviewComment(id) => (None, None, None, Some(id), None),
            AttachmentTarget::PrReview(id) => (None, None, None, None, Some(id)),
        };
    ActiveModel {
        uuid: Set(uuid),
        repo_id: Set(repo_id),
        uploader_id: Set(uploader_id),
        issue_id: Set(issue_id),
        pull_request_id: Set(pull_request_id),
        issue_comment_id: Set(issue_comment_id),
        review_comment_id: Set(review_comment_id),
        pr_review_id: Set(pr_review_id),
        filename: Set(filename),
        blob_key: Set(key.to_string()),
        content_type: Set(normalize_content_type(content_type)),
        size: Set(size),
        download_count: Set(0),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
}

pub async fn list_attachments(
    db: &DatabaseConnection,
    repo_id: i64,
    target: AttachmentTarget,
) -> CoreResult<Vec<Attachment>> {
    match target {
        AttachmentTarget::Issue(id) => {
            Ok(rg_db::ops::attachment_ops::list_by_issue(db, repo_id, id).await?)
        }
        AttachmentTarget::PullRequest(id) => {
            Ok(rg_db::ops::attachment_ops::list_by_pull_request(db, repo_id, id).await?)
        }
        AttachmentTarget::IssueComment(id) => {
            Ok(rg_db::ops::attachment_ops::list_by_issue_comment(db, repo_id, id).await?)
        }
        AttachmentTarget::ReviewComment(id) => {
            Ok(rg_db::ops::attachment_ops::list_by_review_comment(db, repo_id, id).await?)
        }
        AttachmentTarget::PrReview(id) => {
            Ok(rg_db::ops::attachment_ops::list_by_pr_review(db, repo_id, id).await?)
        }
    }
}

pub async fn get_attachment(
    db: &DatabaseConnection,
    repo_id: i64,
    target: AttachmentTarget,
    attachment_id: i64,
) -> CoreResult<Attachment> {
    let attachment = rg_db::ops::attachment_ops::find_by_id(db, attachment_id)
        .await?
        .ok_or_else(|| CoreError::not_found("attachment not found"))?;
    if attachment.repo_id != repo_id || !target.matches(&attachment) {
        return Err(CoreError::not_found("attachment not found"));
    }
    Ok(attachment)
}

pub async fn download_attachment(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    repo_id: i64,
    target: AttachmentTarget,
    attachment_id: i64,
) -> CoreResult<(Attachment, Vec<u8>)> {
    let attachment = get_attachment(db, repo_id, target, attachment_id).await?;
    let key =
        BlobKey::new(attachment.blob_key.clone()).context("invalid stored attachment blob key")?;
    let data = storage
        .get(&key)
        .await
        .context("failed to read attachment blob")?;
    rg_db::ops::attachment_ops::increment_download_count(db, attachment.id).await?;
    Ok((attachment, data))
}

pub async fn delete_attachment(
    db: &DatabaseConnection,
    storage: &dyn BlobStorage,
    repo_id: i64,
    target: AttachmentTarget,
    attachment_id: i64,
) -> CoreResult<()> {
    let attachment = get_attachment(db, repo_id, target, attachment_id).await?;
    let key =
        BlobKey::new(attachment.blob_key.clone()).context("invalid stored attachment blob key")?;
    let backup = if let Some(source) = storage.local_path(&key) {
        let path = std::env::temp_dir().join(format!(
            "ironforge-attachment-delete-{}.tmp",
            Uuid::new_v4()
        ));
        tokio::fs::copy(&source, &path)
            .await
            .context("failed to back up attachment before deletion")?;
        AttachmentBackup::File(path)
    } else {
        AttachmentBackup::Bytes(storage.get(&key).await.ok())
    };
    if let Err(error) = storage.delete(&key).await {
        backup.cleanup().await;
        return Err(anyhow::Error::new(error)
            .context("failed to delete attachment blob")
            .into());
    }
    if let Err(error) = rg_db::ops::attachment_ops::delete_by_id(db, attachment.id).await {
        match &backup {
            AttachmentBackup::File(path) => {
                let _ = storage.put_file(&key, path).await;
            }
            AttachmentBackup::Bytes(Some(data)) => {
                let _ = storage.put(&key, data).await;
            }
            AttachmentBackup::Bytes(None) => {}
        }
        backup.cleanup().await;
        return Err(error.context("failed to delete attachment metadata").into());
    }
    backup.cleanup().await;
    Ok(())
}

enum AttachmentBackup {
    File(std::path::PathBuf),
    Bytes(Option<Vec<u8>>),
}

impl AttachmentBackup {
    async fn cleanup(&self) {
        if let Self::File(path) = self {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

fn validate_filename(filename: &str) -> CoreResult<String> {
    let filename = filename.trim();
    if filename.is_empty() || filename.len() > 255 || filename.chars().any(char::is_control) {
        return Err(CoreError::invalid_input("invalid attachment filename"));
    }
    if filename.contains('/') || filename.contains('\\') || matches!(filename, "." | "..") {
        return Err(CoreError::invalid_input(
            "attachment filename must not contain a path",
        ));
    }
    let extension = filename
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    if !ALLOWED_EXTENSIONS.contains(&extension.as_str()) {
        return Err(CoreError::invalid_input(
            "attachment file type is not allowed",
        ));
    }
    Ok(filename.to_string())
}

fn normalize_content_type(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() || value.len() > 255 || value.contains(['\r', '\n']) {
        "application/octet-stream".to_string()
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{normalize_content_type, validate_filename};

    #[test]
    fn validates_gitea_default_extensions() {
        assert_eq!(validate_filename("trace.JSON").unwrap(), "trace.JSON");
        assert!(validate_filename("payload.exe").is_err());
        assert!(validate_filename("../report.pdf").is_err());
    }

    #[test]
    fn sanitizes_content_type_headers() {
        assert_eq!(normalize_content_type(""), "application/octet-stream");
        assert_eq!(
            normalize_content_type("text/plain\r\nx: y"),
            "application/octet-stream"
        );
    }
}
