//! Pull-request collaboration metadata: labels, assignees and general comments.
//!
//! General PR comments are stored as `pr_reviews` rows with `action = "comment"`
//! and a non-empty body that carry no inline review comments. Review threads
//! live in `review_comments`; the two are kept apart here so editing or
//! deleting a general comment can never touch a thread (and the reverse).

use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};

use rg_db::entities::{pr_review, pull_request};
use rg_db::ops::{label_ops, pr_review_ops, pull_request_assignee_ops, pull_request_ops, user_ops};

use crate::error::{CoreError, CoreResult};

async fn resolve_pr(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<pull_request::Model> {
    let repo = crate::repo::service::find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    pull_request_ops::find_by_repo_and_number(db, repo.id, number)
        .await?
        .ok_or_else(|| CoreError::not_found("pull request not found"))
}

fn parse_labels(raw: &Option<String>) -> Vec<String> {
    match raw.as_deref() {
        Some(text) if !text.trim().is_empty() => serde_json::from_str::<Vec<String>>(text)
            .unwrap_or_else(|_| {
                text.split(',')
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect()
            }),
        _ => Vec::new(),
    }
}

fn labels_json(labels: &[String]) -> Option<String> {
    if labels.is_empty() {
        None
    } else {
        serde_json::to_string(labels).ok()
    }
}

fn check_label_names(names: &[String]) -> CoreResult<Vec<String>> {
    let mut cleaned = Vec::with_capacity(names.len());
    for name in names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(CoreError::invalid_input("label name cannot be empty"));
        }
        if !cleaned.iter().any(|existing| existing == trimmed) {
            cleaned.push(trimmed.to_string());
        }
    }
    if cleaned.is_empty() {
        return Err(CoreError::invalid_input("at least one label is required"));
    }
    Ok(cleaned)
}

/// Labels currently applied to the pull request (stored order).
pub async fn list_labels(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<Vec<String>> {
    let pr = resolve_pr(db, owner, repo_name, number).await?;
    Ok(parse_labels(&pr.labels))
}

/// Incrementally add labels. Every label must exist in this repository; a
/// label of another repository is rejected, just like an unknown one.
pub async fn add_labels(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    actor_id: i64,
    names: Vec<String>,
) -> CoreResult<Vec<String>> {
    let names = check_label_names(&names)?;
    let pr = resolve_pr(db, owner, repo_name, number).await?;
    let repo_labels = label_ops::list_by_repo(db, pr.repo_id).await?;
    for name in &names {
        if !repo_labels.iter().any(|label| label.name == *name) {
            return Err(CoreError::invalid_input(format!(
                "label '{name}' does not exist in this repository"
            )));
        }
    }
    let mut labels = parse_labels(&pr.labels);
    let mut added = Vec::new();
    for name in names {
        if !labels.contains(&name) {
            labels.push(name.clone());
            added.push(name);
        }
    }
    if added.is_empty() {
        return Ok(labels);
    }
    let mut active: pull_request::ActiveModel = pr.into();
    active.labels = Set(labels_json(&labels));
    active.updated_at = Set(chrono::Utc::now());
    let updated = pull_request_ops::update(db, active).await?;
    rg_db::ops::pr_event_ops::record(
        db,
        updated.repo_id,
        updated.id,
        Some(actor_id),
        "pull_request_labels_added",
        None,
        serde_json::json!({ "labels": added, "labels_after": labels }),
    )
    .await?;
    Ok(labels)
}

/// Incrementally remove one label. Removing a label that is not present is a
/// no-op that returns the current labels.
pub async fn remove_label(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    actor_id: i64,
    name: &str,
) -> CoreResult<Vec<String>> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CoreError::invalid_input("label name cannot be empty"));
    }
    let pr = resolve_pr(db, owner, repo_name, number).await?;
    let mut labels = parse_labels(&pr.labels);
    let before = labels.len();
    labels.retain(|existing| existing != name);
    if labels.len() == before {
        return Ok(labels);
    }
    let mut active: pull_request::ActiveModel = pr.into();
    active.labels = Set(labels_json(&labels));
    active.updated_at = Set(chrono::Utc::now());
    let updated = pull_request_ops::update(db, active).await?;
    rg_db::ops::pr_event_ops::record(
        db,
        updated.repo_id,
        updated.id,
        Some(actor_id),
        "pull_request_labels_removed",
        None,
        serde_json::json!({ "label": name, "labels_after": labels }),
    )
    .await?;
    Ok(labels)
}

async fn assignee_names(db: &DatabaseConnection, pr_id: i64) -> CoreResult<Vec<String>> {
    let user_ids = pull_request_assignee_ops::list_user_ids_by_pr(db, pr_id).await?;
    let mut names = Vec::with_capacity(user_ids.len());
    for user_id in user_ids {
        if let Some(user) = user_ops::find_by_id(db, user_id).await? {
            names.push(user.username);
        }
    }
    Ok(names)
}

/// Assignee usernames of the pull request in assignment order.
pub async fn list_assignees(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<Vec<String>> {
    let pr = resolve_pr(db, owner, repo_name, number).await?;
    assignee_names(db, pr.id).await
}

fn clean_usernames(usernames: &[String]) -> CoreResult<Vec<String>> {
    let mut cleaned = Vec::with_capacity(usernames.len());
    for raw in usernames {
        let name = raw.trim();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err(CoreError::invalid_input(format!(
                "invalid assignee username {raw:?}"
            )));
        }
        if !cleaned.iter().any(|existing| existing == name) {
            cleaned.push(name.to_string());
        }
    }
    if cleaned.is_empty() {
        return Err(CoreError::invalid_input(
            "at least one assignee is required",
        ));
    }
    Ok(cleaned)
}

/// Incrementally add assignees. Every username must resolve to an active user
/// that can read this repository; unknown users fail the whole request before
/// anything is written.
pub async fn add_assignees(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    actor_id: i64,
    usernames: Vec<String>,
) -> CoreResult<Vec<String>> {
    let usernames = clean_usernames(&usernames)?;
    let repo = crate::repo::service::find_repo_by_owner_name(db, owner, repo_name)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    let pr = pull_request_ops::find_by_repo_and_number(db, repo.id, number)
        .await?
        .ok_or_else(|| CoreError::not_found("pull request not found"))?;
    let mut users = Vec::with_capacity(usernames.len());
    for name in &usernames {
        let user = user_ops::find_by_username(db, name)
            .await?
            .filter(|user| user.is_active && user.deleted_at.is_none())
            .ok_or_else(|| CoreError::invalid_input(format!("unknown assignee: {name}")))?;
        let can_read = crate::repo::service::can_read_repo(db, &repo, Some(user.id))
            .await
            .unwrap_or(false);
        if !can_read {
            return Err(CoreError::invalid_input(format!(
                "assignee '{name}' does not have access to this repository"
            )));
        }
        users.push(user);
    }
    let mut added = Vec::new();
    for user in users {
        if pull_request_assignee_ops::add(db, pr.id, user.id).await? {
            added.push(user.username);
        }
    }
    if !added.is_empty() {
        rg_db::ops::pr_event_ops::record(
            db,
            pr.repo_id,
            pr.id,
            Some(actor_id),
            "pull_request_assignees_added",
            None,
            serde_json::json!({ "assignees": added }),
        )
        .await?;
    }
    assignee_names(db, pr.id).await
}

/// Remove one assignee. A username that is not assigned is a no-op.
pub async fn remove_assignee(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    actor_id: i64,
    username: &str,
) -> CoreResult<Vec<String>> {
    let username = username.trim();
    if username.is_empty() {
        return Err(CoreError::invalid_input(
            "assignee username cannot be empty",
        ));
    }
    let pr = resolve_pr(db, owner, repo_name, number).await?;
    let user = user_ops::find_by_username(db, username)
        .await?
        .ok_or_else(|| CoreError::not_found("assignee not found"))?;
    if pull_request_assignee_ops::remove(db, pr.id, user.id).await? {
        rg_db::ops::pr_event_ops::record(
            db,
            pr.repo_id,
            pr.id,
            Some(actor_id),
            "pull_request_assignees_removed",
            None,
            serde_json::json!({ "assignee": user.username }),
        )
        .await?;
    }
    assignee_names(db, pr.id).await
}

/// General (non-inline) PR comments in creation order. Inline-comment review
/// rows carry no body of their own and are excluded; a review row that still
/// carries inline comments is a thread and is excluded as well.
pub async fn list_general_comments(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
) -> CoreResult<Vec<pr_review::Model>> {
    let pr = resolve_pr(db, owner, repo_name, number).await?;
    let reviews = pr_review_ops::list_by_pr(db, pr.id).await?;
    let mut comments = Vec::new();
    for review in reviews {
        if !is_general_comment_candidate(&review) {
            continue;
        }
        if !rg_db::ops::review_comment_ops::list_by_review(db, review.id)
            .await?
            .is_empty()
        {
            continue;
        }
        comments.push(review);
    }
    Ok(comments)
}

fn is_general_comment_candidate(review: &pr_review::Model) -> bool {
    review.action == "comment"
        && review
            .body
            .as_deref()
            .is_some_and(|body| !body.trim().is_empty())
}

async fn resolve_general_comment(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    review_id: i64,
) -> CoreResult<(pull_request::Model, pr_review::Model)> {
    let pr = resolve_pr(db, owner, repo_name, number).await?;
    let review = pr_review_ops::find_by_id(db, review_id)
        .await?
        .filter(|review| review.pr_id == pr.id && review.repo_id == pr.repo_id)
        .ok_or_else(|| CoreError::not_found("comment not found"))?;
    if !is_general_comment_candidate(&review) {
        return Err(CoreError::conflict(
            "this review is not a general pull request comment; approve, request-changes and inline review threads are not edited here",
        ));
    }
    if !rg_db::ops::review_comment_ops::list_by_review(db, review.id)
        .await?
        .is_empty()
    {
        return Err(CoreError::conflict(
            "this review carries inline review comments (a review thread), not a general pull request comment",
        ));
    }
    Ok((pr, review))
}

/// Edit a general PR comment. Only its author may edit it.
pub async fn update_general_comment(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    review_id: i64,
    actor_id: i64,
    body: String,
) -> CoreResult<pr_review::Model> {
    if body.trim().is_empty() {
        return Err(CoreError::invalid_input("comment body cannot be empty"));
    }
    let (pr, review) = resolve_general_comment(db, owner, repo_name, number, review_id).await?;
    if review.reviewer_id != actor_id {
        return Err(CoreError::forbidden(
            "only the comment author can edit this comment",
        ));
    }
    let txn = super::discussion::begin_discussion_write(db, pr.repo_id, pr.id, actor_id).await?;
    let review = pr_review::Entity::find_by_id(review.id)
        .one(&txn)
        .await?
        .filter(|review| {
            review.pr_id == pr.id
                && review.reviewer_id == actor_id
                && is_general_comment_candidate(review)
        })
        .ok_or_else(|| CoreError::not_found("comment not found"))?;
    if !rg_db::ops::review_comment_ops::list_by_review(&txn, review.id)
        .await?
        .is_empty()
    {
        return Err(CoreError::conflict(
            "this review carries inline review comments",
        ));
    }
    let mut active: pr_review::ActiveModel = review.into();
    active.body = Set(Some(body));
    let updated = active
        .update(&txn)
        .await
        .map_err(|error| CoreError::Internal(error.into()))?;
    rg_db::ops::pr_event_ops::record(
        &txn,
        pr.repo_id,
        pr.id,
        Some(actor_id),
        "pull_request_comment_edited",
        None,
        serde_json::json!({ "review_id": updated.id }),
    )
    .await?;
    txn.commit().await?;
    Ok(updated)
}

/// Delete a general PR comment. Only its author may delete it.
pub async fn delete_general_comment(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    number: i64,
    review_id: i64,
    actor_id: i64,
) -> CoreResult<Vec<String>> {
    let (pr, review) = resolve_general_comment(db, owner, repo_name, number, review_id).await?;
    if review.reviewer_id != actor_id {
        return Err(CoreError::forbidden(
            "only the comment author can delete this comment",
        ));
    }
    let (txn, _) = super::discussion::lock_pr(db, pr.repo_id, pr.id).await?;
    crate::repo::service::discussion_access(&txn, pr.repo_id, actor_id).await?;
    let review = pr_review::Entity::find_by_id(review.id)
        .one(&txn)
        .await?
        .filter(|row| {
            row.pr_id == pr.id && row.reviewer_id == actor_id && is_general_comment_candidate(row)
        })
        .ok_or_else(|| CoreError::not_found("comment not found"))?;
    if !rg_db::ops::review_comment_ops::list_by_review(&txn, review.id)
        .await?
        .is_empty()
    {
        return Err(CoreError::conflict(
            "this review carries inline review comments",
        ));
    }
    let keys = rg_db::ops::attachment_ops::list_by_pr_review(&txn, pr.repo_id, review.id)
        .await?
        .into_iter()
        .map(|row| row.blob_key)
        .collect();
    pr_review::Entity::delete_by_id(review.id)
        .exec(&txn)
        .await?;
    rg_db::ops::pr_event_ops::record(
        &txn,
        pr.repo_id,
        pr.id,
        Some(actor_id),
        "pull_request_comment_deleted",
        None,
        serde_json::json!({ "review_id": review.id }),
    )
    .await?;
    txn.commit().await?;
    Ok(keys)
}
