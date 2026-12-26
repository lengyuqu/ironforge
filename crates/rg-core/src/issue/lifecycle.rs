//! Repository-admin-only soft deletion and restoration.

use chrono::{DateTime, Utc};
use rg_db::entities::{audit_log, issue, repository, user};
use rg_db::ops::issue_ops;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use crate::error::{CoreError, CoreResult};

pub fn validate_issue_type(value: &str, allow_unset_filter: bool) -> CoreResult<()> {
    if matches!(value, "bug" | "feature" | "task") || (allow_unset_filter && value == "none") {
        return Ok(());
    }
    let expected = if allow_unset_filter {
        "bug, feature, task, or none"
    } else {
        "bug, feature, or task"
    };
    Err(CoreError::invalid_input(format!(
        "issue type must be {expected}"
    )))
}

pub async fn list_deleted(
    db: &DatabaseConnection,
    repo_id: i64,
    offset: u64,
    limit: u64,
) -> CoreResult<(Vec<issue::Model>, u64)> {
    let query = issue::Entity::find()
        .filter(issue::Column::RepoId.eq(repo_id))
        .filter(issue::Column::DeletedAt.is_not_null());
    let total = query.clone().count(db).await?;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let rows = query
        .order_by_desc(issue::Column::DeletedAt)
        .order_by_desc(issue::Column::Id)
        .offset(offset)
        .limit(limit)
        .all(db)
        .await?;
    Ok((rows, total))
}

/// Look up only the current coordinate. A historical number in another
/// repository never resolves to a deletion or recovery target.
pub async fn coordinate<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    number: i64,
) -> CoreResult<issue::Model> {
    match issue_ops::find_coordinate(db, repo_id, number).await {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err(CoreError::not_found(
            "issue not found at this repository and number",
        )),
        Err(error) if error.is::<issue_ops::AmbiguousIssueNumber>() => Err(CoreError::conflict(
            "issue number has conflicting transfer history",
        )),
        Err(error) => Err(error.into()),
    }
}

pub struct Change {
    pub issue_id: i64,
    pub expected_updated_at: DateTime<Utc>,
    pub deleted: bool,
}

pub struct Actor {
    pub id: i64,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub access_token_id: Option<i64>,
}

/// Serialize with transfer, relation changes and other lifecycle writes. All
/// changes keep the number claim and auxiliary rows attached to the same ID.
pub async fn change(
    db: &DatabaseConnection,
    repo_id: i64,
    number: i64,
    actor: Actor,
    change: Change,
) -> CoreResult<issue::Model> {
    let tx = super::relations::begin_graph_write(db, repo_id).await?;
    let repo = repository::Entity::find_by_id(repo_id)
        .one(&tx)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    if !crate::repo::service::can_admin_repo(&tx, &repo, Some(actor.id)).await? {
        return Err(CoreError::forbidden("repository admin access required"));
    }
    let issue = coordinate(&tx, repo_id, number).await?;
    if issue.id != change.issue_id {
        return Err(CoreError::conflict("issue identity changed"));
    }
    if issue.deleted_at.is_some() == change.deleted {
        tx.commit().await?;
        return Ok(issue);
    }
    if issue.updated_at != change.expected_updated_at {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "issue was modified concurrently; reload and retry",
        ));
    }

    let actor_row = user::Entity::find_by_id(actor.id)
        .one(&tx)
        .await?
        .filter(|user| user.is_active)
        .ok_or_else(|| CoreError::forbidden("active account required"))?;
    let now = Utc::now();
    let version = super::collab::next_version(tx.get_database_backend(), issue.updated_at, now);
    let deleted_at = change.deleted.then_some(now);

    // The version predicate also serializes against legacy updates that lock
    // only the issue row. A changed row cannot be deleted on an old decision.
    let result = issue::Entity::update_many()
        .col_expr(
            issue::Column::DeletedAt,
            sea_orm::sea_query::Expr::value(deleted_at),
        )
        .col_expr(
            issue::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(version),
        )
        .filter(issue::Column::Id.eq(issue.id))
        .filter(issue::Column::RepoId.eq(repo_id))
        .filter(issue::Column::Number.eq(number))
        .filter(issue::Column::UpdatedAt.eq(issue.updated_at))
        .exec(&tx)
        .await?;
    if result.rows_affected != 1 {
        return Err(CoreError::coded(
            409,
            "VERSION_CONFLICT",
            "issue was modified concurrently; reload and retry",
        ));
    }

    let mut details = serde_json::json!({ "repo_id": repo_id, "number": number });
    if let Some(token_id) = actor.access_token_id {
        details["access_token_id"] = serde_json::json!(token_id);
    }
    audit_log::ActiveModel {
        user_id: Set(Some(actor.id)),
        username: Set(Some(actor_row.username)),
        action: Set(if change.deleted {
            "issue.delete"
        } else {
            "issue.restore"
        }
        .into()),
        resource_type: Set(Some("issue".into())),
        resource_id: Set(Some(issue.id)),
        ip_address: Set(actor.ip_address),
        user_agent: Set(actor.user_agent),
        details: Set(Some(details.to_string())),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(&tx)
    .await?;
    let row = coordinate(&tx, repo_id, number).await?;
    tx.commit().await?;
    Ok(row)
}
