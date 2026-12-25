//! Predicates applied only after a project item's source passed visibility.
use super::{ProjectError, ProjectResult, VisibleItem};
use rg_db::entities::{issue, pull_request};
use rg_db::ops::{issue_assignee_ops, pull_request_assignee_ops};
use sea_orm::{DatabaseConnection, EntityTrait};

pub(super) async fn matches_source(
    db: &DatabaseConnection,
    entry: &VisibleItem,
    assignee_id: Option<i64>,
    label: Option<&str>,
) -> ProjectResult<bool> {
    // The source may have moved since the initial visibility pass. Never
    // inspect its labels/assignees unless it still belongs to that repo.
    let (raw, primary) = match entry.item.object_type.as_str() {
        "issue" => match issue::Entity::find_by_id(entry.item.object_id)
            .one(db)
            .await?
        {
            Some(row) if row.repo_id == entry.repo.id && row.deleted_at.is_none() => {
                (row.labels, row.assignee_id)
            }
            _ => return Ok(false),
        },
        "pr" => match pull_request::Entity::find_by_id(entry.item.object_id)
            .one(db)
            .await?
        {
            Some(row) if row.repo_id == entry.repo.id => (row.labels, None),
            _ => return Ok(false),
        },
        _ => return Ok(false),
    };
    if let Some(user_id) = assignee_id {
        let ids = match entry.item.object_type.as_str() {
            "issue" => issue_assignee_ops::list_user_ids_by_issue(db, entry.item.object_id).await,
            "pr" => pull_request_assignee_ops::list_user_ids_by_pr(db, entry.item.object_id).await,
            _ => return Ok(false),
        }
        .map_err(ProjectError::Internal)?;
        if !ids.contains(&user_id) && primary != Some(user_id) {
            return Ok(false);
        }
    }
    if let Some(wanted) = label {
        let labels = raw
            .map(|text| {
                serde_json::from_str::<Vec<String>>(&text).unwrap_or_else(|_| {
                    text.split(',')
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty())
                        .collect()
                })
            })
            .unwrap_or_default();
        if !labels.iter().any(|v| v == wanted) {
            return Ok(false);
        }
    }
    Ok(true)
}
