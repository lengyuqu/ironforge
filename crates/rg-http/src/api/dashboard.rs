//! Read-only personal dashboard across repositories.

use std::collections::HashMap;

use axum::{
    extract::{Path, Query as QueryParams, State},
    http::HeaderMap,
    Json,
};
use rg_db::entities::{
    issue, issue_assignee, pipeline, pr_review, pr_reviewer_request, pull_request,
};
use rg_db::ops::repo_ops::{self, RepositoryCollection};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
};
use serde::{Deserialize, Serialize};

use crate::pagination::{PaginatedResponse, PaginationParams};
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

#[derive(Deserialize)]
pub struct SavedRepositoriesQuery {
    #[serde(default)]
    collection: RepositoryCollection,
    q: Option<String>,
    #[serde(flatten)]
    pagination: PaginationParams,
}

#[utoipa::path(
    get,
    path = "/users/me/repositories",
    tag = "Users",
    params(
        ("collection" = Option<String>, Query, description = "starred (default) or watching"),
        ("q" = Option<String>, Query, description = "Search by repository name or owner/repository"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Readable repositories in the current account's collection", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
    ),
)]
pub async fn my_repositories(
    State(state): State<AppState>,
    headers: HeaderMap,
    QueryParams(query): QueryParams<SavedRepositoriesQuery>,
) -> Result<impl axum::response::IntoResponse, AppError> {
    let actor = super::auth::extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let search = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if search.is_some_and(|text| text.chars().count() > 200) {
        return Err(AppError::bad_request(
            "repository search must be at most 200 characters",
        ));
    }
    let pagination = query.pagination.clamp();
    let limit = pagination.limit();
    let readers = rg_core::repo::service::private_repo_readers(&state.db, Some(actor)).await?;
    let (repositories, total) = repo_ops::list_repository_collection(
        &state.db,
        actor,
        &readers,
        query.collection,
        search,
        (pagination.page - 1).saturating_mul(limit),
        limit,
    )
    .await?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(PaginatedResponse::new(repositories, &pagination, total)),
    ))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum WorkspaceMilestoneState {
    #[default]
    Open,
    Closed,
    All,
}

#[derive(Deserialize)]
pub struct WorkspaceMilestonesQuery {
    #[serde(default)]
    state: WorkspaceMilestoneState,
    q: Option<String>,
    #[serde(flatten)]
    pagination: PaginationParams,
}

#[derive(Serialize)]
pub struct WorkspaceMilestone {
    #[serde(flatten)]
    entry: rg_db::ops::milestone_ops::WorkspaceMilestoneRow,
    open_issues: i64,
    closed_issues: i64,
}

#[utoipa::path(
    get,
    path = "/users/me/milestones",
    tag = "Users",
    params(
        ("state" = Option<String>, Query, description = "open (default), closed or all"),
        ("q" = Option<String>, Query, description = "Milestone title or repository search"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Milestones from related and readable repositories", body = serde_json::Value),
        (status = 401, description = "Authentication required"),
    ),
)]
pub async fn my_milestones(
    State(state): State<AppState>,
    headers: HeaderMap,
    QueryParams(query): QueryParams<WorkspaceMilestonesQuery>,
) -> Result<Json<PaginatedResponse<WorkspaceMilestone>>, AppError> {
    let actor = super::auth::extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let search = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if search.is_some_and(|value| value.chars().count() > 200) {
        return Err(AppError::bad_request(
            "milestone search must be at most 200 characters",
        ));
    }
    let state_filter = match query.state {
        WorkspaceMilestoneState::Open => Some("open"),
        WorkspaceMilestoneState::Closed => Some("closed"),
        WorkspaceMilestoneState::All => None,
    };
    let pagination = query.pagination.clamp();
    let limit = pagination.limit();
    let offset = (pagination.page - 1).saturating_mul(limit);
    let readers = rg_core::repo::service::private_repo_readers(&state.db, Some(actor)).await?;
    let (entries, total) = rg_db::ops::milestone_ops::list_workspace_milestones(
        &state.db,
        actor,
        &readers,
        state_filter,
        search,
        offset,
        limit,
    )
    .await?;
    let ids: Vec<_> = entries.iter().map(|row| row.milestone.id).collect();
    let counts = rg_db::ops::milestone_ops::counts_by_milestones(&state.db, &ids).await?;
    let data = entries
        .into_iter()
        .map(|entry| {
            let (open_issues, closed_issues) =
                counts.get(&entry.milestone.id).copied().unwrap_or_default();
            WorkspaceMilestone {
                entry,
                open_issues,
                closed_issues,
            }
        })
        .collect();
    Ok(Json(PaginatedResponse::new(data, &pagination, total)))
}

// An approval or change request only satisfies an invitation for the same
// head, and only if it was submitted after the invitation.
fn pending_reviews(actor: i64) -> sea_orm::Select<pull_request::Entity> {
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
    pull_request::Entity::find()
        .filter(pull_request::Column::State.eq("open"))
        .filter(pull_request::Column::Id.in_subquery(requests))
}

/// List all outstanding review requests for the current user in one repository.
/// The dashboard's cross-repository preview limits do not apply here.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/review-requests",
    tag = "Pull Requests",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Open pull requests awaiting your review", body = PaginatedResponse<WorkItem>),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Repository access denied"),
        (status = 404, description = "Repository not found"),
    ),
)]
pub async fn repo_review_requests(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    QueryParams(params): QueryParams<PaginationParams>,
) -> Result<impl axum::response::IntoResponse, AppError> {
    let actor = super::auth::extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let repo = super::repo_access::require_read(&state, &headers, &owner, &name).await?;
    let params = params.clamp();
    let query = pending_reviews(actor).filter(pull_request::Column::RepoId.eq(repo.id));
    let total = query
        .clone()
        .count(&state.db)
        .await
        .map_err(anyhow::Error::from)?;
    let rows = query
        .select_only()
        .columns([pull_request::Column::Number, pull_request::Column::Title])
        .order_by_desc(pull_request::Column::UpdatedAt)
        .order_by_desc(pull_request::Column::Id)
        .offset(std::cmp::min(
            (params.page - 1).saturating_mul(params.limit()),
            total,
        ))
        .limit(params.limit())
        .into_tuple::<(i64, String)>()
        .all(&state.db)
        .await
        .map_err(anyhow::Error::from)?;
    let items = rows
        .into_iter()
        .map(|(number, title)| WorkItem {
            owner: owner.clone(),
            repo: repo.name.clone(),
            number,
            title,
        })
        .collect();
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(PaginatedResponse::new(items, &params, total)),
    ))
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

    let reviews = pending_reviews(actor)
        .select_only()
        .columns([
            pull_request::Column::RepoId,
            pull_request::Column::Number,
            pull_request::Column::Title,
        ])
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
