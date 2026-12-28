//! Issue workflow operations: pin/unpin, lock/unlock, cross-repository
//! transfer and development-branch links.

use std::collections::BTreeSet;

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::blob_storage::{BlobKey, BlobStorage};
use crate::error::{CoreContext, CoreError, CoreResult};

use rg_db::entities::{
    attachment, board_card, collab_task, issue, issue_branch, issue_comment, issue_label,
    issue_transfer, label, milestone, repository,
};

use super::service::get_issue;
use rg_db::entities::project_item;
use rg_db::ops::issue_ops;

/// Outcome of a successful issue transfer.
#[derive(Debug, Clone)]
pub struct IssueTransferOutcome {
    pub issue: issue::Model,
    pub from_repo_id: i64,
    pub from_number: i64,
    pub to_repo_id: i64,
    pub to_number: i64,
}

/// Set an issue's pinned flag. Requires the caller to have checked write
/// access; the route handler does that before calling.
pub async fn set_issue_pinned(
    db: &sea_orm::DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    pinned: bool,
) -> CoreResult<issue::Model> {
    let mut active: issue::ActiveModel = get_issue(db, owner, repo_name, number).await?.into();
    active.is_pinned = sea_orm::Set(pinned);
    active.updated_at = sea_orm::Set(Utc::now());
    active.update(db).await.context("db: update issue pinned")
}

/// Set an issue's locked flag. A locked issue only accepts comments from users
/// with write access (enforced by [`crate::issue::add_comment`] and the REST
/// handler).
pub async fn set_issue_locked(
    db: &sea_orm::DatabaseConnection,
    repo_id: i64,
    number: i64,
    actor: i64,
    locked: bool,
    reason: Option<crate::discussion::LockReason>,
) -> CoreResult<issue::Model> {
    use sea_orm::ConnectionTrait;
    let txn = super::relations::begin_graph_write(db, repo_id).await?;
    let current = super::reopen::current_issue_for_write(&txn, repo_id, number).await?;
    if !crate::repo::service::discussion_access(&txn, repo_id, actor).await? {
        return Err(CoreError::forbidden("write access required"));
    }
    let reason = locked
        .then(|| {
            reason
                .map(|r| r.as_str().into())
                .or(current.lock_reason.clone())
        })
        .flatten();
    if current.is_locked == locked && current.lock_reason == reason {
        txn.commit().await?;
        return Ok(current);
    }
    let version =
        super::collab::next_version(txn.get_database_backend(), current.updated_at, Utc::now());
    let mut active: issue::ActiveModel = current.into();
    active.is_locked = sea_orm::Set(locked);
    active.lock_reason = sea_orm::Set(reason);
    active.updated_at = sea_orm::Set(version);
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// List stable repository links for the issue (newest first). The API
/// must check current read access to each linked repository before display.
pub async fn list_issue_branches(
    db: &sea_orm::DatabaseConnection,
    issue_id: i64,
) -> CoreResult<Vec<issue_branch::Model>> {
    issue_branch::Entity::find()
        .filter(issue_branch::Column::IssueId.eq(issue_id))
        .order_by_desc(issue_branch::Column::CreatedAt)
        .order_by_desc(issue_branch::Column::Id)
        .all(db)
        .await
        .context("db: list issue branches")
}

/// Keep the issue at its current live coordinate until the link commits.
/// Transfers and issue deletion acquire this same repository graph lock.
pub async fn begin_issue_branch_write(
    db: &sea_orm::DatabaseConnection,
    issue: &issue::Model,
) -> CoreResult<sea_orm::DatabaseTransaction> {
    let txn = super::relations::begin_graph_write(db, issue.repo_id).await?;
    let current = super::reopen::current_issue_for_write(&txn, issue.repo_id, issue.number).await?;
    if current.id != issue.id {
        return Err(CoreError::conflict("the issue at this coordinate changed"));
    }
    Ok(txn)
}

// A deleted target is no longer listed. Discard its reservations only as
// part of a successful write on this issue. A live but unreadable repository
// must still reserve its names, including after a collaborator is removed.
async fn release_retired_links(tx: &sea_orm::DatabaseTransaction, issue_id: i64) -> CoreResult<()> {
    use sea_orm::{QuerySelect, QueryTrait};
    let retired = repository::Entity::find()
        .select_only()
        .column(repository::Column::Id)
        .filter(repository::Column::DeletedAt.is_not_null());
    issue_branch::Entity::delete_many()
        .filter(issue_branch::Column::IssueId.eq(issue_id))
        .filter(issue_branch::Column::RepoId.in_subquery(retired.into_query()))
        .exec(tx)
        .await?;
    Ok(())
}

/// Reserve the issue-local branch name before creating the Git ref. The
/// existing unique index enforces this even when the target differs.
pub async fn link_issue_branch(
    txn: &sea_orm::DatabaseTransaction,
    issue_id: i64,
    repo_id: i64,
    branch: &str,
) -> CoreResult<()> {
    release_retired_links(txn, issue_id).await?;
    issue_branch::ActiveModel {
        id: sea_orm::NotSet,
        issue_id: sea_orm::Set(issue_id),
        repo_id: sea_orm::Set(repo_id),
        branch_name: sea_orm::Set(branch.to_string()),
        created_at: sea_orm::Set(Utc::now()),
    }
    .insert(txn)
    .await
    .map_err(|error| match error.sql_err() {
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_)) => {
            CoreError::conflict(format!("branch '{branch}' is already linked to this issue"))
        }
        _ => CoreError::Internal(anyhow::Error::new(error).context("db: link issue branch")),
    })?;
    Ok(())
}

/// Verify a link after a database commit returned an ambiguous result.
pub async fn issue_branch_link_exists(
    db: &sea_orm::DatabaseConnection,
    issue_id: i64,
    repo_id: i64,
    branch: &str,
) -> CoreResult<bool> {
    Ok(issue_branch::Entity::find()
        .filter(issue_branch::Column::IssueId.eq(issue_id))
        .filter(issue_branch::Column::RepoId.eq(repo_id))
        .filter(issue_branch::Column::BranchName.eq(branch))
        .one(db)
        .await
        .context("db: verify issue branch link")?
        .is_some())
}

/// Stage link changes under the target repository's ref safety lock. Git
/// names are case-sensitive, even on databases using a case-insensitive
/// collation. Only change exact matches for this repository and branch.
/// Commit after the Git operation succeeds, otherwise leave the links intact.
pub async fn stage_branch_links(
    db: &sea_orm::DatabaseConnection,
    repo_id: i64,
    branch: &str,
    destination: Option<&str>,
) -> CoreResult<Option<sea_orm::DatabaseTransaction>> {
    use sea_orm::sea_query::Expr;
    let ids: Vec<_> = issue_branch::Entity::find()
        .filter(issue_branch::Column::RepoId.eq(repo_id))
        .filter(issue_branch::Column::BranchName.eq(branch))
        .all(db)
        .await?
        .into_iter()
        .filter(|row| row.branch_name == branch)
        .map(|row| row.id)
        .collect();
    if ids.is_empty() {
        return Ok(None);
    }
    let tx = super::relations::begin_graph_write(db, repo_id).await?;
    let matches = issue_branch::Column::Id.is_in(ids);
    if let Some(name) = destination {
        validate_develop_branch_name(name)?;
        issue_branch::Entity::update_many()
            .filter(matches)
            .col_expr(issue_branch::Column::BranchName, Expr::value(name))
            .exec(&tx)
            .await
            .map_err(|err| match err.sql_err() {
                Some(sea_orm::SqlErr::UniqueConstraintViolation(_)) => {
                    CoreError::conflict("the destination name is already linked to the same issue")
                }
                _ => err.into(),
            })?;
    } else {
        issue_branch::Entity::delete_many()
            .filter(matches)
            .exec(&tx)
            .await?;
    }
    Ok(Some(tx))
}

/// Validate a branch name for `issue develop`.
pub fn validate_develop_branch_name(name: &str) -> CoreResult<()> {
    // issue_branches.branch_name is VARCHAR(255) on PostgreSQL and MySQL.
    if name.chars().count() > 255 {
        return Err(CoreError::invalid_input(
            "development branch names cannot exceed 255 characters",
        ));
    }
    if name.is_empty()
        || name.len() > 1024
        || name.starts_with('-')
        || name == "HEAD"
        || name.chars().any(char::is_control)
        || name
            .split('/')
            .any(|part| part.is_empty() || part.len() > 255)
    {
        return Err(CoreError::invalid_input(format!(
            "'{name}' is not a valid branch name"
        )));
    }
    gix::refs::FullName::try_from(format!("refs/heads/{name}"))
        .map(|_| ())
        .map_err(|_| CoreError::invalid_input(format!("'{name}' is not a valid branch name")))
}

/// Default branch name for `issue develop`: `issue-<number>-<slug>`.
pub fn default_develop_branch_name(number: i64, title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    let mut name = if slug.is_empty() {
        format!("issue-{number}")
    } else {
        format!("issue-{number}-{slug}")
    };
    if name.len() > 100 {
        name.truncate(100);
        while name.ends_with('-') {
            name.pop();
        }
    }
    name
}

/// Escape a name for a simple subprocess-free error message.
fn quote_list(items: &BTreeSet<String>) -> String {
    items
        .iter()
        .map(|item| format!("'{item}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Transfer an issue from `source` to `target`.
///
/// The operation is transactional and refuses (409) any association that
/// cannot be preserved without data loss:
/// - board cards (boards belong to the source repository);
/// - collaboration tasks linked to the issue number (tasks are per repository);
/// - development branches linked to the issue;
/// - labels or a milestone that do not exist in the target repository.
///
/// Labels and milestones with the same name in the target repository are
/// remapped. Issue comments, reactions, assignees, time entries and
/// attachments follow the issue; attachment blobs are moved to the target
/// repository's blob prefix before the transaction commits, and the old blobs
/// are removed after commit.
pub async fn transfer_issue(
    db: &sea_orm::DatabaseConnection,
    storage: &dyn BlobStorage,
    source: &repository::Model,
    target: &repository::Model,
    number: i64,
) -> CoreResult<IssueTransferOutcome> {
    if source.id == target.id {
        return Err(CoreError::invalid_input(
            "source and target repository are the same",
        ));
    }

    // Always lock both repositories in the same order, including for
    // simultaneous A -> B and B -> A moves. Do this before any blob I/O.
    let txn = super::relations::begin_graph_write(db, source.id.min(target.id)).await?;
    super::relations::lock_repository(&txn, source.id.max(target.id)).await?;
    use crate::repo::features::{self, Feature};
    features::require(&txn, source.id, Feature::Issues).await?;
    features::require(&txn, target.id, Feature::Issues).await?;
    let existing = issue_ops::find_by_repo_and_number(&txn, source.id, number)
        .await?
        .filter(|i| i.deleted_at.is_none())
        .ok_or_else(|| CoreError::not_found("issue not found"))?;
    let new_number = issue_ops::next_number(&txn, target.id).await?;
    // Retain the source URL even for a row inserted outside the usual paths.
    if issue_ops::number_owner(&txn, source.id, number)
        .await?
        .is_none()
    {
        issue_ops::claim_number(&txn, &existing).await?;
    }

    // Associations that cannot cross repositories.
    if super::relations::has_links(&txn, &existing).await? {
        return Err(blocked(
            "unlink parent, child and blocking issue relationships before transferring",
        ));
    }
    if board_card::Entity::find()
        .filter(board_card::Column::IssueId.eq(existing.id))
        .one(&txn)
        .await
        .context("db: check board cards for transfer")?
        .is_some()
    {
        return Err(blocked(
            "issue is on a board in the source repository; remove it from the board before transferring",
        ));
    }
    if collab_task::Entity::find()
        .filter(collab_task::Column::RepoId.eq(source.id))
        .filter(collab_task::Column::IssueNumber.eq(number))
        .one(&txn)
        .await
        .context("db: check collaboration tasks for transfer")?
        .is_some()
    {
        return Err(blocked(
            "a collaboration task in the source repository references this issue; update or remove that link before transferring",
        ));
    }
    release_retired_links(&txn, existing.id).await?;
    if issue_branch::Entity::find()
        .filter(issue_branch::Column::IssueId.eq(existing.id))
        .one(&txn)
        .await
        .context("db: check issue branches for transfer")?
        .is_some()
    {
        return Err(blocked(
            "the issue has a linked development branch; remove the branch before transferring the issue",
        ));
    }

    // Labels: every label must exist in the target repository by name.
    let mut source_label_names: BTreeSet<String> = existing
        .labels
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .collect();
    let junction_rows = issue_label::Entity::find()
        .filter(issue_label::Column::IssueId.eq(existing.id))
        .all(&txn)
        .await
        .context("db: load issue labels for transfer")?;
    if !junction_rows.is_empty() {
        let label_ids: Vec<i64> = junction_rows.iter().map(|row| row.label_id).collect();
        let labels = label::Entity::find()
            .filter(label::Column::Id.is_in(label_ids))
            .all(&txn)
            .await
            .context("db: load labels for transfer")?;
        for row in labels {
            source_label_names.insert(row.name);
        }
    }
    let target_labels = label::Entity::find()
        .filter(label::Column::RepoId.eq(target.id))
        .all(&txn)
        .await
        .context("db: load target labels for transfer")?;
    let mut target_label_by_name = std::collections::HashMap::new();
    for row in target_labels {
        target_label_by_name.insert(row.name, row.id);
    }
    let missing_labels: BTreeSet<String> = source_label_names
        .iter()
        .filter(|name| !target_label_by_name.contains_key(*name))
        .cloned()
        .collect();
    if !missing_labels.is_empty() {
        return Err(blocked(format!(
            "target repository is missing labels: {}; create them in the target repository before transferring",
            quote_list(&missing_labels)
        )));
    }
    let target_label_ids: Vec<i64> = source_label_names
        .iter()
        .filter_map(|name| target_label_by_name.get(name).copied())
        .collect();

    // Milestone: map by title when the target has exactly one with that name.
    let target_milestone_id = match existing.milestone_id {
        None => None,
        Some(milestone_id) => {
            let source_milestone = milestone::Entity::find_by_id(milestone_id)
                .one(&txn)
                .await
                .context("db: load milestone for transfer")?
                .filter(|row| row.repo_id == source.id)
                .ok_or_else(|| blocked("issue milestone is missing from the source repository"))?;
            let matches = milestone::Entity::find()
                .filter(milestone::Column::RepoId.eq(target.id))
                .filter(milestone::Column::Title.eq(source_milestone.title.clone()))
                .all(&txn)
                .await
                .context("db: find target milestone for transfer")?;
            match matches.len() {
                0 => {
                    return Err(blocked(format!(
                        "target repository is missing milestone '{}'; create it before transferring",
                        source_milestone.title
                    )))
                }
                1 => Some(matches[0].id),
                _ => {
                    return Err(blocked(format!(
                        "target repository has multiple milestones named '{}'; disambiguate before transferring",
                        source_milestone.title
                    )))
                }
            }
        }
    };

    // Attachments of the issue and its comments follow the issue. Their blobs
    // are keyed by repository id, so move each blob to the target prefix.
    let comments = issue_comment::Entity::find()
        .filter(issue_comment::Column::IssueId.eq(existing.id))
        .all(&txn)
        .await
        .context("db: load issue comments for transfer")?;
    let comment_ids: Vec<i64> = comments.iter().map(|comment| comment.id).collect();
    let mut attachment_filter =
        sea_orm::Condition::any().add(attachment::Column::IssueId.eq(existing.id));
    if !comment_ids.is_empty() {
        attachment_filter = attachment_filter
            .add(attachment::Column::IssueCommentId.is_in(comment_ids.iter().copied()));
    }
    let attachments = attachment::Entity::find()
        .filter(attachment::Column::RepoId.eq(source.id))
        .filter(attachment_filter)
        .order_by_asc(attachment::Column::Id)
        .all(&txn)
        .await
        .context("db: load attachments for transfer")?;

    let mut moved_blobs: Vec<(attachment::Model, String, String)> =
        Vec::with_capacity(attachments.len());
    let mut written_blobs: Vec<BlobKey> = Vec::new();
    for row in attachments {
        let old_key = BlobKey::new(row.blob_key.clone())
            .map_err(|_| CoreError::internal("stored attachment blob key is invalid"))?;
        let new_key = BlobKey::from_segments([
            "attachments",
            target.id.to_string().as_str(),
            row.uuid.as_str(),
            row.filename.as_str(),
        ])
        .map_err(|_| CoreError::internal("could not build target attachment blob key"))?;
        let data = match storage.get(&old_key).await {
            Ok(data) => data,
            Err(crate::blob_storage::BlobStorageError::NotFound(_)) => {
                cleanup_blobs(storage, &written_blobs).await;
                return Err(blocked(format!(
                    "attachment '{}' content is missing from storage; restore it before transferring",
                    row.filename
                )));
            }
            Err(error) => {
                cleanup_blobs(storage, &written_blobs).await;
                return Err(CoreError::Internal(
                    anyhow::Error::new(error).context("failed to read attachment for transfer"),
                ));
            }
        };
        if let Err(error) = storage.put(&new_key, &data).await {
            cleanup_blobs(storage, &written_blobs).await;
            return Err(CoreError::Internal(
                anyhow::Error::new(error).context("failed to write transferred attachment"),
            ));
        }
        written_blobs.push(new_key.clone());
        moved_blobs.push((row, old_key.to_string(), new_key.to_string()));
    }

    let now = Utc::now();
    let mut active: issue::ActiveModel = existing.clone().into();
    active.repo_id = sea_orm::Set(target.id);
    active.number = sea_orm::Set(new_number);
    active.milestone_id = sea_orm::Set(target_milestone_id);
    active.original_repo_id = sea_orm::Set(Some(existing.original_repo_id.unwrap_or(source.id)));
    active.original_number = sea_orm::Set(Some(existing.original_number.unwrap_or(number)));
    active.updated_at = sea_orm::Set(now);
    let updated = match active.update(&txn).await {
        Ok(updated) => updated,
        Err(error) => {
            cleanup_blobs(storage, &written_blobs).await;
            let message = error.to_string();
            if message.contains("UNIQUE")
                || message.contains("Duplicate")
                || message.contains("duplicate key")
            {
                return Err(CoreError::conflict(
                    "the issue or target issue number changed concurrently; re-read and retry the transfer",
                ));
            }
            return Err(CoreError::Internal(
                anyhow::Error::from(error).context("db: transfer issue"),
            ));
        }
    };

    if let Err(error) = (|| async {
        issue_label::Entity::delete_many()
            .filter(issue_label::Column::IssueId.eq(existing.id))
            .exec(&txn)
            .await
            .context("db: clear source issue labels")?;
        for label_id in &target_label_ids {
            issue_label::ActiveModel {
                id: sea_orm::NotSet,
                issue_id: sea_orm::Set(existing.id),
                label_id: sea_orm::Set(*label_id),
                created_at: sea_orm::Set(now),
            }
            .insert(&txn)
            .await
            .context("db: insert target issue labels")?;
        }
        for (row, _, new_key) in &moved_blobs {
            let mut attachment_active: attachment::ActiveModel = row.clone().into();
            attachment_active.repo_id = sea_orm::Set(target.id);
            attachment_active.blob_key = sea_orm::Set(new_key.clone());
            attachment_active
                .update(&txn)
                .await
                .context("db: move attachment ownership")?;
        }
        issue_ops::claim_number(&txn, &updated).await?;
        // Rebinding is part of transfer, not an edit of the owner's project.
        // Keep private notes, status and identity, even for closed projects.
        use sea_orm::{sea_query::Expr, ExprTrait};
        project_item::Entity::update_many()
            .filter(project_item::Column::ObjectType.eq("issue"))
            .filter(project_item::Column::ObjectId.eq(updated.id))
            .col_expr(project_item::Column::SourceRepoId, Expr::value(target.id))
            .col_expr(
                project_item::Column::Version,
                Expr::col(project_item::Column::Version).add(1),
            )
            .col_expr(project_item::Column::UpdatedAt, Expr::value(now))
            .exec(&txn)
            .await
            .context("db: rebind project issue after transfer")?;
        issue_transfer::ActiveModel {
            id: sea_orm::NotSet,
            issue_id: sea_orm::Set(updated.id),
            from_repo_id: sea_orm::Set(source.id),
            from_number: sea_orm::Set(number),
            to_repo_id: sea_orm::Set(target.id),
            to_number: sea_orm::Set(new_number),
            created_at: sea_orm::Set(now),
        }
        .insert(&txn)
        .await
        .context("db: record issue transfer")?;
        Ok::<(), anyhow::Error>(())
    })()
    .await
    {
        cleanup_blobs(storage, &written_blobs).await;
        return Err(CoreError::Internal(error));
    }

    if let Err(error) = txn.commit().await {
        cleanup_blobs(storage, &written_blobs).await;
        return Err(CoreError::Internal(
            anyhow::Error::from(error).context("db: commit issue transfer"),
        ));
    }

    // Old blobs are no longer referenced; remove them best-effort.
    for (_, old_key, _) in &moved_blobs {
        if let Ok(key) = BlobKey::new(old_key.clone()) {
            if let Err(error) = storage.delete(&key).await {
                tracing::warn!(%error, %key, "failed to remove old attachment blob after transfer");
            }
        }
    }

    Ok(IssueTransferOutcome {
        issue: updated,
        from_repo_id: source.id,
        from_number: number,
        to_repo_id: target.id,
        to_number: new_number,
    })
}

/// Where a transferred issue moved from an old `(repo_id, number)` reference.
#[derive(Debug, Clone)]
pub struct IssueTransferTarget {
    pub to_repo_id: i64,
    pub to_number: i64,
}

/// Resolve an old reference directly to the current live location. Never
/// follow a chain of mutable coordinates or redirect a number to itself.
pub async fn find_transfer_target(
    db: &sea_orm::DatabaseConnection,
    from_repo_id: i64,
    from_number: i64,
) -> CoreResult<Option<IssueTransferTarget>> {
    let Some(id) = issue_ops::number_owner(db, from_repo_id, from_number).await? else {
        return Ok(None);
    };
    let Some(row) = issue_ops::find_by_id(db, id)
        .await?
        .filter(|row| row.deleted_at.is_none())
    else {
        return Ok(None);
    };
    if (row.repo_id, row.number) == (from_repo_id, from_number) {
        return Ok(None);
    }
    if issue_ops::number_owner(db, row.repo_id, row.number)
        .await?
        .is_some_and(|other| other != id)
    {
        return Err(CoreError::coded(
            409,
            "ISSUE_NUMBER_AMBIGUOUS",
            "ambiguous destination issue number",
        ));
    }
    Ok(Some(IssueTransferTarget {
        to_repo_id: row.repo_id,
        to_number: row.number,
    }))
}

fn blocked(message: impl Into<String>) -> CoreError {
    CoreError::Coded {
        status: 409,
        code: "ISSUE_TRANSFER_BLOCKED",
        message: message.into(),
    }
}

async fn cleanup_blobs(storage: &dyn BlobStorage, keys: &[BlobKey]) {
    for key in keys {
        if let Err(error) = storage.delete(key).await {
            tracing::warn!(%error, %key, "failed to clean up staged transfer blob");
        }
    }
}
