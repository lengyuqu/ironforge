//! Metadata loaded only after a project item's source passed visibility.
use super::{ProjectError, ProjectResult, VisibleItem};
use rg_db::entities::{issue, pull_request};
use rg_db::ops::{issue_assignee_ops, pull_request_assignee_ops};
use sea_orm::{DatabaseConnection, EntityTrait};

pub(super) struct SourceFacets {
    assignees: Vec<i64>,
    labels: Vec<String>,
}

impl SourceFacets {
    pub(super) fn assigned_to(&self, id: i64) -> bool {
        self.assignees.contains(&id)
    }

    pub(super) fn has_label(&self, label: &str) -> bool {
        self.labels.iter().any(|value| value == label)
    }
}

pub(super) async fn load_source(
    db: &DatabaseConnection,
    entry: &VisibleItem,
    load_assignees: bool,
    load_labels: bool,
) -> ProjectResult<Option<SourceFacets>> {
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
            _ => return Ok(None),
        },
        "pr" => match pull_request::Entity::find_by_id(entry.item.object_id)
            .one(db)
            .await?
        {
            Some(row) if row.repo_id == entry.repo.id => (row.labels, None),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    let mut assignees = if load_assignees {
        match entry.item.object_type.as_str() {
            "issue" => issue_assignee_ops::list_user_ids_by_issue(db, entry.item.object_id).await,
            _ => pull_request_assignee_ops::list_user_ids_by_pr(db, entry.item.object_id).await,
        }
        .map_err(ProjectError::Internal)?
    } else {
        Vec::new()
    };
    if let Some(primary) = primary {
        assignees.push(primary);
    }
    let labels = raw
        .filter(|_| load_labels)
        .map(|text| {
            serde_json::from_str::<Vec<String>>(&text).unwrap_or_else(|_| {
                text.split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
        })
        .unwrap_or_default();
    Ok(Some(SourceFacets { assignees, labels }))
}
