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
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Statement,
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

// ── Cross-repository personal work items ────────────────────────────────
//
// A paginated, authorization-filtered, stably ordered view for `ifg status
// --all`, `ifg issue status` and `ifg pr status --all`. Every section is one
// SQL query that filters to repositories the actor may read *before* counting
// and paging, so invisible repositories never contribute rows or totals. The
// old `/users/me/work` preview remains unchanged for older clients.

const WORK_SECTIONS: &[&str] = &[
    "assigned_issues",
    "requested_reviews",
    "authored_pulls",
    "failed_ci",
    "pending_ci",
    "unread_notifications",
];

#[derive(Deserialize)]
pub struct WorkItemsQuery {
    section: String,
    org: Option<String>,
    #[serde(flatten)]
    pagination: PaginationParams,
    pub exclude: Option<String>,
}

/// One row of `/users/me/work-items`. Repository-scoped rows fill `owner`,
/// `repo`, `number` and resource fields; notifications also carry
/// `event_type`. Fields that do not apply are omitted.
#[derive(Serialize, utoipa::ToSchema)]
pub struct WorkItemRow {
    section: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<i64>,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ref_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    event_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
}

fn work_section_query(
    backend: sea_orm::DatabaseBackend,
    section: &str,
    actor: i64,
    readers: &[i64],
    org: Option<&str>,
) -> Result<(String, String, Vec<sea_orm::Value>), AppError> {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<sea_orm::Value> = Vec::new();
    let (visible, grants) = rg_core::search::service::visibility_clause(readers);
    let push_vis = |clauses: &mut Vec<String>, params: &mut Vec<sea_orm::Value>| {
        clauses.push(visible.clone());
        params.extend_from_slice(&grants);
    };
    let push_org = |clauses: &mut Vec<String>, params: &mut Vec<sea_orm::Value>| {
        if let Some(org) = org {
            clauses.push("COALESCE(o.name, u.username) = ?".to_string());
            params.push(sea_orm::Value::from(org.to_string()));
        }
    };
    let (select, from, order) = match section {
        "assigned_issues" => {
            push_vis(&mut clauses, &mut params);
            clauses.push(
                "i.deleted_at IS NULL AND i.state = 'open' \
                 AND (i.assignee_id = ? OR EXISTS (SELECT 1 FROM issue_assignees ia \
                      WHERE ia.issue_id = i.id AND ia.user_id = ?))"
                    .to_string(),
            );
            params.extend([sea_orm::Value::from(actor), sea_orm::Value::from(actor)]);
            push_org(&mut clauses, &mut params);
            (
                "COALESCE(o.name, u.username) AS owner, r.name AS repo, i.number, NULL AS id, \
                 i.title, i.state, NULL AS status, NULL AS ref_name, NULL AS commit_sha, \
                 NULL AS head_sha, NULL AS event_type, \
                 CAST(i.updated_at AS TEXT) AS updated_at, CAST(i.created_at AS TEXT) AS created_at",
                "FROM issues i \
                 JOIN repositories r ON r.id = i.repo_id AND NOT EXISTS (SELECT 1 FROM repository_features rf WHERE rf.repo_id = i.repo_id AND rf.issues_enabled = FALSE) \
                 LEFT JOIN organizations o ON o.id = r.org_id \
                 LEFT JOIN users u ON u.id = r.owner_id",
                "ORDER BY i.updated_at DESC, i.id DESC",
            )
        }
        "requested_reviews" => {
            let review_created = rg_core::search::dialect::date_text_expr(backend, "pr.created_at");
            let request_created =
                rg_core::search::dialect::date_text_expr(backend, "rq.created_at");
            push_vis(&mut clauses, &mut params);
            clauses.push(format!(
                "p.state = 'open' AND EXISTS (SELECT 1 FROM pr_reviewer_requests rq \
                 WHERE rq.pr_id = p.id AND rq.reviewer_id = ? \
                 AND NOT EXISTS (SELECT 1 FROM pr_reviews pr \
                  WHERE pr.pr_id = p.id AND pr.reviewer_id = rq.reviewer_id \
                  AND pr.action IN ('approve', 'request_changes') \
                  AND pr.commit_id = p.head_sha \
                  AND {review_created} >= {request_created}))"
            ));
            params.push(sea_orm::Value::from(actor));
            push_org(&mut clauses, &mut params);
            (
                "COALESCE(o.name, u.username) AS owner, r.name AS repo, p.number, NULL AS id, \
                 p.title, p.state, NULL AS status, NULL AS ref_name, NULL AS commit_sha, \
                 p.head_sha, NULL AS event_type, \
                 CAST(p.updated_at AS TEXT) AS updated_at, CAST(p.created_at AS TEXT) AS created_at",
                "FROM pull_requests p \
                 JOIN repositories r ON r.id = p.repo_id \
                 LEFT JOIN organizations o ON o.id = r.org_id \
                 LEFT JOIN users u ON u.id = r.owner_id",
                "ORDER BY p.updated_at DESC, p.id DESC",
            )
        }
        "authored_pulls" => {
            push_vis(&mut clauses, &mut params);
            clauses.push("p.state = 'open' AND p.author_id = ?".to_string());
            params.push(sea_orm::Value::from(actor));
            push_org(&mut clauses, &mut params);
            (
                "COALESCE(o.name, u.username) AS owner, r.name AS repo, p.number, NULL AS id, \
                 p.title, p.state, NULL AS status, NULL AS ref_name, NULL AS commit_sha, \
                 p.head_sha, NULL AS event_type, \
                 CAST(p.updated_at AS TEXT) AS updated_at, CAST(p.created_at AS TEXT) AS created_at",
                "FROM pull_requests p \
                 JOIN repositories r ON r.id = p.repo_id \
                 LEFT JOIN organizations o ON o.id = r.org_id \
                 LEFT JOIN users u ON u.id = r.owner_id",
                "ORDER BY p.updated_at DESC, p.id DESC",
            )
        }
        "failed_ci" | "pending_ci" => {
            push_vis(&mut clauses, &mut params);
            if section == "failed_ci" {
                clauses.push(
                    "p.triggered_by = ? AND p.status IN ('failed', 'failure', 'error')".to_string(),
                );
            } else {
                clauses.push(
                    "p.triggered_by = ? AND p.status IN ('pending', 'running', 'queued', \
                     'manual', 'waiting_approval', 'blocked')"
                        .to_string(),
                );
            }
            params.push(sea_orm::Value::from(actor));
            push_org(&mut clauses, &mut params);
            (
                "COALESCE(o.name, u.username) AS owner, r.name AS repo, NULL AS number, \
                 p.id, p.ref_name AS title, NULL AS state, p.status, p.ref_name, p.commit_sha, \
                 NULL AS head_sha, NULL AS event_type, \
                 CAST(p.created_at AS TEXT) AS updated_at, CAST(p.created_at AS TEXT) AS created_at",
                "FROM pipelines p \
                 JOIN repositories r ON r.id = p.repo_id \
                 LEFT JOIN organizations o ON o.id = r.org_id \
                 LEFT JOIN users u ON u.id = r.owner_id",
                "ORDER BY p.created_at DESC, p.id DESC",
            )
        }
        "unread_notifications" => {
            clauses.push("n.user_id = ? AND n.is_read = ?".to_string());
            params.extend([sea_orm::Value::from(actor), sea_orm::Value::from(false)]);
            clauses.push(format!(
                "(n.repo_id IS NULL OR (r.id IS NOT NULL AND {visible}))"
            ));
            params.extend_from_slice(&grants);
            if let Some(org) = org {
                clauses.push("r.id IS NOT NULL AND COALESCE(o.name, u.username) = ?".to_string());
                params.push(sea_orm::Value::from(org.to_string()));
            }
            (
                "CASE WHEN r.id IS NULL THEN NULL ELSE COALESCE(o.name, u.username) END AS owner, \
                 CASE WHEN r.id IS NULL THEN NULL ELSE r.name END AS repo, \
                 NULL AS number, n.id, n.title, NULL AS state, NULL AS status, \
                 NULL AS ref_name, NULL AS commit_sha, NULL AS head_sha, n.event_type, \
                 CAST(n.created_at AS TEXT) AS updated_at, \
                 CAST(n.created_at AS TEXT) AS created_at",
                "FROM notifications n \
                 LEFT JOIN repositories r ON r.id = n.repo_id \
                 LEFT JOIN organizations o ON o.id = r.org_id \
                 LEFT JOIN users u ON u.id = r.owner_id",
                "ORDER BY n.created_at DESC, n.id DESC",
            )
        }
        other => {
            return Err(AppError::bad_request(format!(
                "invalid section '{other}': use one of {}",
                WORK_SECTIONS.join(", ")
            )))
        }
    };
    let where_sql = if clauses.is_empty() {
        "WHERE 1=1".to_string()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let date = |column: &str| rg_core::search::dialect::date_text_expr(backend, column);
    let mut select = select.to_string();
    for column in [
        "i.updated_at",
        "i.created_at",
        "p.updated_at",
        "p.created_at",
        "n.created_at",
    ] {
        select = select.replace(&format!("CAST({column} AS TEXT)"), &date(column));
    }
    let from_where = format!("{from}\n{where_sql}");
    Ok((select, format!("{from_where}\n{order}"), params))
}

/// GET /api/v1/users/me/work-items?section=...&org=...&page=&per_page=
///
/// Paginated cross-repository work for the current user. Authorization,
/// section predicates and stable ordering are applied in SQL before counting
/// and paging; invisible repositories never affect rows or totals.
#[utoipa::path(
    get,
    path = "/users/me/work-items",
    tag = "Users",
    params(
        ("section" = String, Query, description = "assigned_issues, requested_reviews, authored_pulls, failed_ci, pending_ci or unread_notifications"),
        ("org" = Option<String>, Query, description = "Restrict to one owner or organization namespace"),
        ("exclude" = Option<String>, Query, description = "Exclude a comma-separated list of owner/name repositories"),
        ("page" = Option<u64>, Query, description = "Page number (1-based)"),
        ("per_page" = Option<u64>, Query, description = "Items per page (1-100)"),
    ),
    responses(
        (status = 200, description = "Visible work items for the section, filtered and ordered before paging", body = PaginatedResponse<WorkItemRow>),
        (status = 400, description = "Invalid section or parameters"),
        (status = 401, description = "Authentication required"),
    ),
)]
pub async fn work_items(
    State(state): State<AppState>,
    headers: HeaderMap,
    QueryParams(query): QueryParams<WorkItemsQuery>,
) -> Result<impl axum::response::IntoResponse, AppError> {
    let actor = super::auth::extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    if !WORK_SECTIONS.contains(&query.section.as_str()) {
        return Err(AppError::bad_request(format!(
            "invalid section '{}': use one of {}",
            query.section,
            WORK_SECTIONS.join(", ")
        )));
    }
    let org = query
        .org
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if org.is_some_and(|value| value.chars().count() > 100 || value.chars().any(char::is_control)) {
        return Err(AppError::bad_request(
            "org must be at most 100 printable characters",
        ));
    }
    let params = query.pagination.clamp();
    let offset = (params.page - 1).saturating_mul(params.limit());
    let db = &state.db;
    let backend = db.get_database_backend();
    let readers = rg_core::repo::service::private_repo_readers(db, Some(actor)).await?;
    let (select, mut list_tail, mut list_params) =
        work_section_query(backend, &query.section, actor, &readers, org)?;
    let mut excluded = vec![];
    if let Some(raw) = &query.exclude {
        for value in raw.split(',') {
            if excluded.len() == 32 {
                return Err(AppError::bad_request(
                    "exclude accepts at most 32 repositories",
                ));
            }
            let repo = rg_core::search::filters::RepoSelector::parse(value.trim())
                .map_err(|error| AppError::bad_request(error.0))?;
            excluded.push(repo);
        }
    }
    let order = list_tail
        .rfind("\nORDER BY ")
        .ok_or_else(|| AppError::internal("work items query lacks ORDER BY"))?;
    let mut conditions = String::new();
    for repo in &excluded {
        conditions.push_str(" AND (r.id IS NULL OR NOT (LOWER(COALESCE(o.name, u.username, '')) = ? AND LOWER(r.name) = ?))");
        list_params.extend([
            repo.owner.to_ascii_lowercase().into(),
            repo.name.to_ascii_lowercase().into(),
        ]);
    }
    list_tail.insert_str(order, &conditions);
    // The count uses the same FROM/WHERE as the list, so keep them in sync.
    let from_start = list_tail
        .find("FROM ")
        .ok_or_else(|| AppError::internal("work items query lacks FROM"))?;
    let order_start = list_tail
        .rfind("\nORDER BY ")
        .ok_or_else(|| AppError::internal("work items query lacks ORDER BY"))?;
    let from_where = &list_tail[from_start..order_start];

    let count_sql = rg_db::prepare_sql(backend, &format!("SELECT COUNT(*) {from_where}"));
    let count_rows = db
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            &count_sql,
            list_params.clone(),
        ))
        .await
        .map_err(|error| AppError::internal(error.to_string()))?;
    let total_raw = count_rows
        .first()
        .and_then(|row| row.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0);
    let total = u64::try_from(total_raw).unwrap_or(0);

    let order_sql = &list_tail[order_start + 1..];
    let list_sql = rg_db::prepare_sql(
        backend,
        &format!("SELECT {select} {from_where}\n{order_sql}\nLIMIT ? OFFSET ?"),
    );
    list_params.push(sea_orm::Value::from(
        std::cmp::min(params.limit(), i64::MAX as u64) as i64,
    ));
    list_params.push(sea_orm::Value::from(
        std::cmp::min(offset, i64::MAX as u64) as i64
    ));
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            &list_sql,
            list_params,
        ))
        .await
        .map_err(|error| AppError::internal(error.to_string()))?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let text = |index: usize| -> Option<String> {
            row.try_get_by_index::<Option<String>>(index).ok().flatten()
        };
        let integer = |index: usize| -> Option<i64> {
            row.try_get_by_index::<Option<i64>>(index).ok().flatten()
        };
        items.push(WorkItemRow {
            section: query.section.clone(),
            owner: text(0),
            repo: text(1),
            number: integer(2),
            id: integer(3),
            title: text(4).unwrap_or_default(),
            state: text(5),
            status: text(6),
            ref_name: text(7),
            commit_sha: text(8),
            head_sha: text(9),
            event_type: text(10),
            updated_at: text(11),
            created_at: text(12),
        });
    }
    let response = PaginatedResponse::new(items, &params, total);
    let mut response =
        serde_json::to_value(response).map_err(|error| AppError::internal(error.to_string()))?;
    if !excluded.is_empty() {
        response["applied_filters"] = serde_json::json!(["exclude"]);
    }
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(response),
    ))
}
