//! Read-only personal dashboard across repositories.

use std::collections::HashMap;

use axum::{extract::State, http::HeaderMap, Json};
use rg_db::entities::{
    issue, issue_assignee, pipeline, pr_review, pr_reviewer_request, pull_request,
};
use sea_orm::sea_query::{Expr, Query};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::Serialize;

use crate::{error::AppError, AppState};

const ITEMS_PER_SECTION: usize = 8;
const CANDIDATE_LIMIT: u64 = 100;

#[derive(Serialize, utoipa::ToSchema)]
struct WorkItem {
    owner: String,
    repo: String,
    number: i64,
    title: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DashboardWork {
    assigned_issues: Vec<WorkItem>,
    requested_reviews: Vec<WorkItem>,
    failed_runs: Vec<WorkItem>,
}

#[utoipa::path(
    get,
    path = "/users/me/work",
    tag = "Users",
    responses(
        (status = 200, description = "Recent work in repositories the current user can read", body = DashboardWork),
        (status = 401, description = "Authentication required"),
    ),
)]
pub async fn my_work(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<DashboardWork>, AppError> {
    let actor = super::auth::extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let db = &state.db;

    let assignees = Query::select()
        .column(issue_assignee::Column::IssueId)
        .from(issue_assignee::Entity)
        .and_where(issue_assignee::Column::UserId.eq(actor))
        .to_owned();
    let issues = issue::Entity::find()
        .select_only()
        .columns([
            issue::Column::RepoId,
            issue::Column::Number,
            issue::Column::Title,
        ])
        .filter(issue::Column::State.eq("open"))
        .filter(issue::Column::DeletedAt.is_null())
        .filter(
            Condition::any()
                .add(issue::Column::AssigneeId.eq(actor))
                .add(issue::Column::Id.in_subquery(assignees)),
        )
        .order_by_desc(issue::Column::UpdatedAt)
        .order_by_desc(issue::Column::Id)
        .limit(CANDIDATE_LIMIT)
        .into_tuple::<(i64, i64, String)>();

    let submitted = Query::select()
        .column(pr_review::Column::Id)
        .from(pr_review::Entity)
        .and_where(pr_review::Column::ReviewerId.eq(actor))
        .and_where(pr_review::Column::Action.is_in(["approve", "request_changes"]))
        .and_where(
            Expr::col((pr_review::Entity, pr_review::Column::PrId)).equals((
                pr_reviewer_request::Entity,
                pr_reviewer_request::Column::PrId,
            )),
        )
        .and_where(
            Expr::col((pr_review::Entity, pr_review::Column::CommitId))
                .equals((pull_request::Entity, pull_request::Column::HeadSha)),
        )
        .and_where(
            Expr::col((pr_review::Entity, pr_review::Column::CreatedAt)).gte(Expr::col((
                pr_reviewer_request::Entity,
                pr_reviewer_request::Column::CreatedAt,
            ))),
        )
        .to_owned();
    let requests = Query::select()
        .column(pr_reviewer_request::Column::PrId)
        .from(pr_reviewer_request::Entity)
        .and_where(pr_reviewer_request::Column::ReviewerId.eq(actor))
        .and_where(Expr::exists(submitted).not())
        .to_owned();
    let reviews = pull_request::Entity::find()
        .select_only()
        .columns([
            pull_request::Column::RepoId,
            pull_request::Column::Number,
            pull_request::Column::Title,
        ])
        .filter(pull_request::Column::State.eq("open"))
        .filter(pull_request::Column::Id.in_subquery(requests))
        .order_by_desc(pull_request::Column::UpdatedAt)
        .order_by_desc(pull_request::Column::Id)
        .limit(CANDIDATE_LIMIT)
        .into_tuple::<(i64, i64, String)>();

    let pipelines = pipeline::Entity::find()
        .select_only()
        .columns([
            pipeline::Column::RepoId,
            pipeline::Column::Id,
            pipeline::Column::RefName,
        ])
        .filter(pipeline::Column::TriggeredBy.eq(actor))
        .filter(pipeline::Column::Status.is_in(["failed", "failure", "error"]))
        .order_by_desc(pipeline::Column::Id)
        .limit(CANDIDATE_LIMIT)
        .into_tuple::<(i64, i64, String)>();

    let (issues, reviews, pipelines) =
        tokio::try_join!(issues.all(db), reviews.all(db), pipelines.all(db))
            .map_err(anyhow::Error::from)?;
    let mut namespaces = HashMap::new();
    Ok(Json(DashboardWork {
        assigned_issues: visible_work(db, actor, &mut namespaces, issues).await?,
        requested_reviews: visible_work(db, actor, &mut namespaces, reviews).await?,
        failed_runs: visible_work(db, actor, &mut namespaces, pipelines).await?,
    }))
}

async fn visible_work(
    db: &rg_db::DatabaseConnection,
    actor: i64,
    namespaces: &mut HashMap<i64, Option<(String, String)>>,
    candidates: Vec<(i64, i64, String)>,
) -> Result<Vec<WorkItem>, AppError> {
    let mut items = Vec::with_capacity(ITEMS_PER_SECTION);
    for (repo_id, number, title) in candidates {
        let location = match namespaces.entry(repo_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let repo = rg_db::ops::repo_ops::find_by_id(db, repo_id).await?;
                let location = if let Some(repo) = repo {
                    if rg_core::repo::service::can_read_repo(db, &repo, Some(actor)).await? {
                        Some((
                            rg_core::repo::service::repo_namespace(db, &repo).await?,
                            repo.name,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };
                entry.insert(location)
            }
        };
        if let Some((owner, repo)) = location {
            items.push(WorkItem {
                owner: owner.clone(),
                repo: repo.clone(),
                number,
                title,
            });
            if items.len() == ITEMS_PER_SECTION {
                break;
            }
        }
    }
    Ok(items)
}
