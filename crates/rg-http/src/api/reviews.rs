//! REST API handlers for PR code reviews.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use utoipa::ToSchema;

use super::repo_access::{require_authenticated_read, require_read, require_write};
use crate::error::AppError;
use crate::AppState;

// ── Request / Response types ──────────────────────────────────────────

#[derive(Deserialize, serde::Serialize)]
pub struct SubmitReviewRequest {
    /// comment / approve / request_changes / dismiss
    pub action: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub commit_id: Option<String>,
}

#[derive(Deserialize, serde::Serialize)]
pub struct CreateReviewCommentRequest {
    #[serde(default)]
    pub review_id: Option<i64>,
    pub path: String,
    #[serde(default)]
    pub line: Option<i64>,
    #[serde(default)]
    pub start_line: Option<i64>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub start_side: Option<String>,
    pub body: String,
    #[serde(default)]
    pub suggestion: Option<String>,
    #[serde(default)]
    pub commit_id: Option<String>,
    #[serde(default)]
    pub reply_to_id: Option<i64>,
}

#[derive(Deserialize)]
pub struct RequestReviewerRequest {
    pub username: String,
}

#[derive(Serialize, ToSchema)]
pub struct RequestedReviewerResponse {
    pub id: i64,
    pub reviewer_id: i64,
    pub username: String,
    pub requested_by_id: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Deserialize)]
pub struct RequestedReviewersQuery {
    #[serde(default)]
    include_teams: bool,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum ReviewerListEntry {
    Person(RequestedReviewerResponse),
    Team(super::team_reviewers::TeamReviewerResponse),
}

#[derive(Deserialize)]
pub struct SetThreadResolutionRequest {
    pub resolved: bool,
}

#[derive(Deserialize, Default)]
pub struct TimelineQuery {
    /// Return a page object (`{events,total,offset,limit,next_offset}`)
    /// instead of the legacy flat array.
    #[serde(default)]
    pub paginated: Option<bool>,
    /// Page size for paginated mode (default 30, max 100).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Zero-based offset for paginated mode.
    #[serde(default)]
    pub offset: Option<u64>,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdatePrCommentRequest {
    pub body: String,
}

#[derive(Deserialize, ToSchema)]
pub struct ApplySuggestionsRequest {
    pub comment_ids: Vec<i64>,
}

#[derive(Serialize)]
pub struct TimelineActor {
    pub id: i64,
    pub username: String,
}

#[derive(Serialize)]
pub struct ReviewTimelineEvent {
    pub id: String,
    pub kind: String,
    pub actor: Option<TimelineActor>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub body: Option<String>,
    pub metadata: serde_json::Value,
}

/// Whether `error` (an `anyhow` chain from the db layer) is a unique-key violation.
fn is_unique_violation(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<sea_orm::DbErr>())
        .any(|db_error| {
            matches!(
                db_error.sql_err(),
                Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
            )
        })
}

pub(super) async fn require_pr_manager(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    owner: &str,
    repo: &str,
    number: i64,
) -> Result<
    (
        rg_db::entities::repository::Model,
        i64,
        rg_db::entities::pull_request::Model,
    ),
    AppError,
> {
    let (repo_model, actor_id) = require_authenticated_read(state, headers, owner, repo).await?;
    let pr = rg_core::pull_request::get_pr(&state.db, owner, repo, number)
        .await
        .map_err(|_| AppError::not_found("pull request not found"))?;
    let can_write = rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(actor_id))
        .await
        .unwrap_or(false);
    if pr.author_id != actor_id && !can_write {
        return Err(AppError::forbidden(
            "only the PR author or a repository writer may manage reviewers",
        ));
    }
    Ok((repo_model, actor_id, pr))
}

async fn require_suggestion_source(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    owner: &str,
    repo: &str,
    number: i64,
) -> Result<
    (
        i64,
        rg_db::entities::user::Model,
        rg_db::entities::pull_request::Model,
        rg_db::entities::repository::Model,
        String,
    ),
    AppError,
> {
    let (_, actor_id) = require_authenticated_read(state, headers, owner, repo).await?;
    let pr = rg_core::pull_request::get_pr(&state.db, owner, repo, number)
        .await
        .map_err(AppError::from)?;
    if pr.state != "open" {
        return Err(AppError::conflict("pull request is not open"));
    }
    let source_repo_id = pr.head_repo_id.unwrap_or(pr.repo_id);
    let source_repo = rg_db::entities::repository::Entity::find_by_id(source_repo_id)
        .one(&state.db)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::not_found("source repository not found"))?;
    let can_write = rg_core::repo::service::can_write_repo(&state.db, &source_repo, Some(actor_id))
        .await
        .unwrap_or(false);
    if !can_write {
        return Err(AppError::forbidden(
            "write access to the PR source repository is required",
        ));
    }
    let actor = rg_db::ops::user_ops::find_by_id(&state.db, actor_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::unauthorized("user not found"))?;
    let source_namespace = if let Some(org_id) = source_repo.org_id {
        rg_db::ops::org_ops::get_org(&state.db, org_id)
            .await
            .map_err(AppError::from)?
            .ok_or_else(|| AppError::not_found("source repository organization not found"))?
            .name
    } else {
        rg_db::ops::user_ops::find_by_id(&state.db, source_repo.owner_id)
            .await
            .map_err(AppError::from)?
            .ok_or_else(|| AppError::not_found("source repository owner not found"))?
            .username
    };
    Ok((actor_id, actor, pr, source_repo, source_namespace))
}

async fn after_suggestions_applied(
    state: &AppState,
    actor_id: i64,
    pr: &rg_db::entities::pull_request::Model,
    source_repo: &rg_db::entities::repository::Model,
    source_namespace: &str,
    commit_sha: &str,
) {
    let source_repo_path = state
        .repo_root
        .join(format!("{source_namespace}/{}.git", source_repo.name));
    if state.ci_engine.has_ci_config(&source_repo_path, commit_sha) {
        let ref_name = format!("refs/heads/{}", pr.head_branch);
        if let Err(error) = state
            .ci_engine
            .trigger_pipeline(rg_core::ci::TriggerPipelineParams {
                db: &state.db,
                repo_path: &source_repo_path,
                repo_id: source_repo.id,
                commit_sha,
                ref_name: &ref_name,
                trigger_type: "suggestion",
                triggered_by: Some(actor_id),
                docker_enabled: state.docker_enabled,
                external_runners: state.external_runners,
                allow_host_execution: state.allow_host_execution,
                jwt_secret: Some(&state.jwt_secret),
                external_url: state.external_url.as_deref(),
            })
            .await
        {
            tracing::warn!(pr_id = pr.id, %error, "CI trigger after suggestion failed");
        }
    }
    if let Err(error) = rg_core::pull_request::try_auto_merges_for_head_commit(
        &state.db,
        &state.repo_root,
        source_repo.id,
        commit_sha,
    )
    .await
    {
        tracing::warn!(pr_id = pr.id, %error, "auto-merge evaluation after suggestion failed");
    }
    let ci = rg_core::pull_request::merge_queue::MergeQueueCi {
        trigger: &*state.ci_engine,
        docker_enabled: state.docker_enabled,
        external_runners: state.external_runners,
        allow_host_execution: state.allow_host_execution,
        jwt_secret: Some(&state.jwt_secret),
        external_url: state.external_url.as_deref(),
    };
    if let Err(error) = rg_core::pull_request::merge_queue::process_for_head_commit_with_ci(
        &state.db,
        &state.repo_root,
        source_repo.id,
        commit_sha,
        &ci,
    )
    .await
    {
        tracing::warn!(pr_id = pr.id, %error, "merge queue evaluation after suggestion failed");
    }
}

// ── Review handlers ───────────────────────────────────────────────────

/// List reviews for a PR.
/// GET /api/v1/repos/:owner/:name/pulls/:number/reviews
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/reviews",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_reviews(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }

    match rg_core::review::service::list_reviews(&state.db, &owner, &repo, number).await {
        Ok(reviews) => {
            // T26: `reviewer_id` is unchanged; `reviewer_ref` says who that is.
            let reviews =
                super::actor_ref::annotate(&state, reviews, "reviewer_ref", |r| r.reviewer_id)
                    .await;
            (StatusCode::OK, Json(reviews)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Submit a review on a PR.
/// POST /api/v1/repos/:owner/:name/pulls/:number/reviews
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/reviews",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn submit_review(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(expected): axum::extract::Query<super::write_recovery::ExpectedParent>,
    Json(req): Json<SubmitReviewRequest>,
) -> impl IntoResponse {
    let (repo_model, user_id) =
        match require_authenticated_read(&state, &headers, &owner, &repo).await {
            Ok(access) => access,
            Err(e) => return e.into_response(),
        };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(e) => return AppError::from(e).into_response(),
    };

    let action = match rg_core::review::service::ReviewAction::parse_action(&req.action) {
        Ok(a) => a,
        Err(e) => return AppError::from(e).into_response(),
    };
    if matches!(action.as_str(), "approve" | "request_changes") && pr.author_id == user_id {
        return AppError::bad_request(
            "a PR author cannot approve or request changes on their own PR",
        )
        .into_response();
    }
    let should_attempt_auto_merge = action.as_str() == "approve";
    if should_attempt_auto_merge {
        // The gate is decided by the account type, so it runs for cookie
        // sessions too; the claims (when the session came from a token) only
        // add the branch-limit rule.
        let claims = crate::api::auth::extract_claims(&headers, &state.jwt_secret);
        if let Err(e) =
            crate::api::auth::ensure_reviewer_may_approve(&state.db, user_id, claims.as_ref()).await
        {
            return e.into_response();
        }
    }
    // Approving and requesting changes move the approval count the merge gate
    // reads, so reading the repository is not enough: the actor needs write
    // access or a seat on this PR's reviewer list. Comment reviews (and the
    // implicit comment review created by an inline comment) stay readable-only.
    // The reviewer list is written by `request_reviewer`, which requires PR
    // manager rights, and CODEOWNERS assignments land in it too, so it is a
    // grant rather than a self-service route.
    if matches!(action.as_str(), "approve" | "request_changes") {
        let can_write =
            rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(user_id))
                .await
                .unwrap_or(false);
        if !can_write {
            let requested =
                match rg_db::ops::pr_reviewer_request_ops::list_by_pr(&state.db, pr.id).await {
                    Ok(rows) => rows,
                    Err(e) => return AppError::from(e).into_response(),
                };
            if !requested.iter().any(|row| row.reviewer_id == user_id) {
                return AppError::coded(
                    axum::http::StatusCode::FORBIDDEN,
                    "REVIEW_DECISION_REQUIRES_REVIEWER",
                    "approving or requesting changes requires write access or a reviewer seat on this pull request",
                )
                .into_response();
            }
        }
    }

    let recovery = match expected.key(
        &headers,
        repo_model.id,
        user_id,
        pr.id,
        rg_core::write_receipt::Operation::PrReview,
        &req,
    ) {
        Ok(key) => key,
        Err(error) => return error.into_response(),
    };
    match rg_core::review::service::submit_review_with_receipt(
        &state.db,
        repo_model.id,
        number,
        user_id,
        action,
        req.body,
        req.commit_id,
        recovery.as_ref(),
    )
    .await
    {
        Ok((review, false)) => (StatusCode::CREATED, Json(review)).into_response(),
        Ok((review, true)) => {
            crate::api::audit::record_write(
                &state.db,
                user_id,
                "pull_request.review",
                "pull_request",
                Some(review.pr_id),
                &format!("{owner}/{repo}#{number}"),
                &headers,
                serde_json::json!({
                    "number": number,
                    "review_id": review.id,
                    "action": review.action,
                    "commit_id": review.commit_id,
                }),
            )
            .await;
            if should_attempt_auto_merge {
                match rg_core::pull_request::try_auto_merge(
                    &state.db,
                    &state.repo_root,
                    &owner,
                    &repo,
                    number,
                )
                .await
                {
                    Ok(outcome) => {
                        tracing::info!(pr_id = pr.id, status = %outcome.status, "auto-merge evaluated after approval")
                    }
                    Err(error) => {
                        tracing::warn!(pr_id = pr.id, %error, "auto-merge attempt after approval failed")
                    }
                }
                let ci = rg_core::pull_request::merge_queue::MergeQueueCi {
                    trigger: &*state.ci_engine,
                    docker_enabled: state.docker_enabled,
                    external_runners: state.external_runners,
                    allow_host_execution: state.allow_host_execution,
                    jwt_secret: Some(&state.jwt_secret),
                    external_url: state.external_url.as_deref(),
                };
                if let Err(error) = rg_core::pull_request::merge_queue::process_repository_with_ci(
                    &state.db,
                    &state.repo_root,
                    &repo_model,
                    &ci,
                )
                .await
                {
                    tracing::warn!(repo_id = repo_model.id, %error, "merge queue evaluation after approval failed");
                }
            }
            (StatusCode::CREATED, Json(review)).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Get a single review.
/// GET /api/v1/repos/:owner/:name/pulls/:number/reviews/:id
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/reviews/{id}",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_review(
    State(state): State<AppState>,
    Path((owner, repo, number, id)): Path<(String, String, i64, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let repo_model = match require_read(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(e) => return AppError::from(e).into_response(),
    };
    match rg_core::review::service::get_review(&state.db, id).await {
        Ok(review) if review.repo_id == repo_model.id && review.pr_id == pr.id => {
            (StatusCode::OK, Json(review)).into_response()
        }
        Ok(_) => AppError::not_found("review not found").into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Dismiss a review.
/// POST /api/v1/repos/:owner/:name/pulls/:number/reviews/:id/dismiss
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/reviews/{id}/dismiss",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
        ("id" = i64, Path, description = "id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn dismiss_review(
    State(state): State<AppState>,
    Path((owner, repo, number, id)): Path<(String, String, i64, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<DismissReviewRequest>,
) -> impl IntoResponse {
    let (repo_model, user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(access) => access,
        Err(e) => return e.into_response(),
    };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(e) => return AppError::from(e).into_response(),
    };
    match rg_core::review::service::dismiss_review_for_pr(
        &state.db,
        repo_model.id,
        pr.id,
        id,
        user_id,
        req.message,
    )
    .await
    {
        Ok(review) => (StatusCode::OK, Json(review)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

// ── Review comment handlers ───────────────────────────────────────────

/// List review comments for a PR.
/// GET /api/v1/repos/:owner/:name/pulls/:number/comments
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/comments",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_review_comments(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    if let Err(e) = require_read(&state, &headers, &owner, &repo).await {
        return e.into_response();
    }

    match rg_core::review::service::list_review_comments(&state.db, &owner, &repo, number).await {
        Ok(comments) => (StatusCode::OK, Json(comments)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/timeline",
    tag = "Reviews",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
    ),
    responses((status = 200, body = serde_json::Value))
)]
pub async fn get_review_timeline(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Query(query): Query<TimelineQuery>,
) -> impl IntoResponse {
    let repo_model = match require_read(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(error) => return AppError::from(error).into_response(),
    };
    let head_repo = match pr.head_repo_id {
        Some(head_repo_id) => {
            rg_core::repo::service::repo_owner_and_name_by_id(&state.db, head_repo_id)
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let persisted_events = match rg_db::ops::pr_event_ops::list_by_pr(&state.db, pr.id).await {
        Ok(events) => events,
        Err(error) => return AppError::from(error).into_response(),
    };
    let can_read_review_teams = match repo_model.org_id {
        Some(org_id)
            if persisted_events.iter().any(|event| {
                matches!(
                    event.event_type.as_str(),
                    "review_team_requested" | "review_team_removed"
                )
            }) =>
        {
            let actor = super::auth::extract_user_id(&headers, &state.jwt_secret);
            match rg_core::org::can_read_org(&state.db, org_id, actor).await {
                Ok(true) => Some(org_id),
                Ok(false) => None,
                Err(error) => return AppError::from(error).into_response(),
            }
        }
        _ => None,
    };
    let persisted_events = persisted_events
        .into_iter()
        .filter_map(|event| {
            let metadata: serde_json::Value =
                serde_json::from_str(&event.metadata).unwrap_or_else(|_| serde_json::json!({}));
            if matches!(
                event.event_type.as_str(),
                "review_team_requested" | "review_team_removed"
            ) && !can_read_review_teams
                .is_some_and(|id| metadata["organization_id"].as_i64() == Some(id))
            {
                return None;
            }
            Some((event, metadata))
        })
        .collect::<Vec<_>>();
    let reviews = match rg_db::ops::pr_review_ops::list_by_pr(&state.db, pr.id).await {
        Ok(reviews) => reviews,
        Err(error) => return AppError::from(error).into_response(),
    };
    let comments = match rg_db::ops::review_comment_ops::list_by_pr(&state.db, pr.id).await {
        Ok(comments) => comments,
        Err(error) => return AppError::from(error).into_response(),
    };
    let reviewer_requests =
        match rg_db::ops::pr_reviewer_request_ops::list_by_pr(&state.db, pr.id).await {
            Ok(requests) => requests,
            Err(error) => return AppError::from(error).into_response(),
        };
    let queue_entry = match rg_db::ops::merge_queue_ops::find_by_pr(&state.db, pr.id).await {
        Ok(entry) => entry,
        Err(error) => return AppError::from(error).into_response(),
    };

    let mut actor_ids = HashSet::from([pr.author_id]);
    actor_ids.extend(
        persisted_events
            .iter()
            .filter_map(|(event, _)| event.actor_id),
    );
    actor_ids.extend(reviews.iter().map(|review| review.reviewer_id));
    for comment in &comments {
        actor_ids.insert(comment.author_id);
        actor_ids.extend(comment.suggestion_applied_by_id);
        actor_ids.extend(comment.resolved_by_id);
    }
    for request in &reviewer_requests {
        actor_ids.insert(request.reviewer_id);
        actor_ids.insert(request.requested_by_id);
    }
    actor_ids.extend(pr.auto_merge_enabled_by_id);
    if let Some(entry) = &queue_entry {
        actor_ids.insert(entry.enqueued_by_id);
    }
    let users = match rg_db::entities::user::Entity::find()
        .filter(rg_db::entities::user::Column::Id.is_in(actor_ids))
        .all(&state.db)
        .await
    {
        Ok(users) => users
            .into_iter()
            .map(|user| (user.id, user.username))
            .collect::<HashMap<_, _>>(),
        Err(error) => return AppError::from(error).into_response(),
    };
    let actor = |id: i64| {
        users.get(&id).map(|username| TimelineActor {
            id,
            username: username.clone(),
        })
    };

    let has_event = |kind: &str| {
        persisted_events
            .iter()
            .any(|(event, _)| event.event_type == kind)
    };
    let has_resource_event = |kind: &str, field: &str, id: i64| {
        persisted_events.iter().any(|(event, metadata)| {
            event.event_type == kind
                && metadata.get(field).and_then(|value| value.as_i64()) == Some(id)
        })
    };
    let mut timeline = Vec::new();
    if !has_event("pull_request_opened") {
        timeline.push(ReviewTimelineEvent {
            id: format!("pr:{}:opened", pr.id),
            kind: "pull_request_opened".to_string(),
            actor: actor(pr.author_id),
            created_at: pr.created_at,
            body: pr.body.clone(),
            metadata: serde_json::json!({"title": pr.title, "head_sha": pr.head_sha}),
        });
    }
    for review in reviews {
        let kind = format!("review_{}", review.action);
        if has_resource_event(&kind, "review_id", review.id) {
            continue;
        }
        timeline.push(ReviewTimelineEvent {
            id: format!("review:{}", review.id),
            kind,
            actor: actor(review.reviewer_id),
            created_at: review.created_at,
            body: review.body,
            metadata: serde_json::json!({"commit_id": review.commit_id}),
        });
    }
    for comment in comments {
        let comment_kind = if comment.reply_to_id.is_some() {
            "review_reply"
        } else if comment.suggestion.is_some() {
            "code_suggestion"
        } else {
            "review_comment"
        };
        if !has_resource_event(comment_kind, "comment_id", comment.id) {
            timeline.push(ReviewTimelineEvent {
                id: format!("comment:{}", comment.id),
                kind: comment_kind.to_string(),
                actor: actor(comment.author_id),
                created_at: comment.created_at,
                body: Some(comment.body.clone()),
                metadata: serde_json::json!({
                    "comment_id": comment.id,
                    "path": comment.path,
                    "start_line": comment.start_line,
                    "line": comment.line,
                    "side": comment.side,
                    "reply_to_id": comment.reply_to_id
                }),
            });
        }
        if let (Some(applied_at), Some(applied_by_id)) = (
            comment.suggestion_applied_at,
            comment.suggestion_applied_by_id,
        ) {
            if !has_resource_event("suggestion_applied", "comment_id", comment.id) {
                timeline.push(ReviewTimelineEvent {
                    id: format!("comment:{}:applied", comment.id),
                    kind: "suggestion_applied".to_string(),
                    actor: actor(applied_by_id),
                    created_at: applied_at,
                    body: None,
                    metadata: serde_json::json!({
                        "comment_id": comment.id,
                        "commit_sha": comment.suggestion_commit_sha
                    }),
                });
            }
        }
        if let (Some(resolved_at), Some(resolved_by_id)) =
            (comment.resolved_at, comment.resolved_by_id)
        {
            if !has_resource_event("thread_resolved", "comment_id", comment.id) {
                timeline.push(ReviewTimelineEvent {
                    id: format!("comment:{}:resolved", comment.id),
                    kind: "thread_resolved".to_string(),
                    actor: actor(resolved_by_id),
                    created_at: resolved_at,
                    body: None,
                    metadata: serde_json::json!({"comment_id": comment.id}),
                });
            }
        }
    }
    for request in reviewer_requests {
        if has_resource_event("reviewer_requested", "request_id", request.id) {
            continue;
        }
        timeline.push(ReviewTimelineEvent {
            id: format!("reviewer-request:{}", request.id),
            kind: "reviewer_requested".to_string(),
            actor: actor(request.requested_by_id),
            created_at: request.created_at,
            body: None,
            metadata: serde_json::json!({
                "reviewer_id": request.reviewer_id,
                "reviewer": users.get(&request.reviewer_id)
            }),
        });
    }
    if let (Some(enabled_at), Some(enabled_by_id)) =
        (pr.auto_merge_enabled_at, pr.auto_merge_enabled_by_id)
    {
        if !has_event("auto_merge_enabled") {
            timeline.push(ReviewTimelineEvent {
                id: format!("pr:{}:auto-merge", pr.id),
                kind: "auto_merge_enabled".to_string(),
                actor: actor(enabled_by_id),
                created_at: enabled_at,
                body: None,
                metadata: serde_json::json!({"strategy": pr.auto_merge_strategy}),
            });
        }
    }
    if let Some(entry) = queue_entry {
        if !has_resource_event("merge_queue_enqueued", "entry_id", entry.id) {
            timeline.push(ReviewTimelineEvent {
                id: format!("queue:{}:enqueued", entry.id),
                kind: "merge_queue_enqueued".to_string(),
                actor: actor(entry.enqueued_by_id),
                created_at: entry.created_at,
                body: None,
                metadata: serde_json::json!({"strategy": entry.strategy}),
            });
        }
        if let Some(finished_at) = entry.finished_at {
            let kind = format!("merge_queue_{}", entry.status);
            if !has_resource_event(&kind, "entry_id", entry.id) {
                timeline.push(ReviewTimelineEvent {
                    id: format!("queue:{}:{}", entry.id, entry.status),
                    kind,
                    actor: None,
                    created_at: finished_at,
                    body: entry.failure_reason,
                    metadata: serde_json::json!({}),
                });
            }
        }
    }
    if let Some(closed_at) = pr.closed_at {
        let kind = if pr.state == "merged" {
            "pull_request_merged"
        } else {
            "pull_request_closed"
        };
        if !has_event(kind) {
            timeline.push(ReviewTimelineEvent {
                id: format!("pr:{}:{}", pr.id, pr.state),
                kind: kind.to_string(),
                actor: None,
                created_at: closed_at,
                body: None,
                metadata: serde_json::json!({
                    "strategy": pr.merge_strategy,
                    "commit_sha": pr.merge_commit_sha
                }),
            });
        }
    }
    for (event, metadata) in persisted_events {
        timeline.push(ReviewTimelineEvent {
            id: format!("event:{}", event.id),
            kind: event.event_type,
            actor: event.actor_id.and_then(actor),
            created_at: event.created_at,
            body: event.body,
            metadata,
        });
    }
    // Fork provenance is attached to the opening entry (both synthesized and
    // persisted forms) so a timeline reader sees where the head lives.
    for event in timeline.iter_mut() {
        if event.kind == "pull_request_opened" {
            if let Some(metadata) = event.metadata.as_object_mut() {
                metadata
                    .entry("is_fork".to_string())
                    .or_insert_with(|| serde_json::json!(pr.head_repo_id.is_some()));
                metadata
                    .entry("head_repo_owner".to_string())
                    .or_insert_with(|| {
                        serde_json::json!(head_repo.as_ref().map(|(owner, _)| owner.clone()))
                    });
                metadata
                    .entry("head_repo_name".to_string())
                    .or_insert_with(|| {
                        serde_json::json!(head_repo.as_ref().map(|(_, name)| name.clone()))
                    });
            }
        }
    }
    timeline.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    if query.paginated == Some(true) {
        let total = timeline.len();
        let limit = query.limit.unwrap_or(30).clamp(1, 100);
        let offset = query.offset.unwrap_or(0);
        let events: Vec<ReviewTimelineEvent> = timeline
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        let consumed = offset.saturating_add(events.len() as u64);
        let next_offset = ((consumed as usize) < total).then_some(consumed);
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "events": events,
                "total": total,
                "offset": offset,
                "limit": limit,
                "next_offset": next_offset,
            })),
        )
            .into_response();
    }
    if query.limit.is_some() || query.offset.is_some() {
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(u64::MAX);
        let events: Vec<ReviewTimelineEvent> = timeline
            .into_iter()
            .skip(offset as usize)
            .take(limit.min(usize::MAX as u64) as usize)
            .collect();
        return (StatusCode::OK, Json(events)).into_response();
    }
    (StatusCode::OK, Json(timeline)).into_response()
}

/// Create a review comment.
/// POST /api/v1/repos/:owner/:name/pulls/:number/comments
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/comments",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn create_review_comment(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(expected): axum::extract::Query<super::write_recovery::ExpectedParent>,
    Json(req): Json<CreateReviewCommentRequest>,
) -> impl IntoResponse {
    let (repo_model, user_id) =
        match require_authenticated_read(&state, &headers, &owner, &repo).await {
            Ok(access) => access,
            Err(e) => return e.into_response(),
        };
    let recovery = if expected.expected_object_id.is_some()
        || headers.contains_key(super::write_recovery::HEADER)
    {
        let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
            Ok(pr) => pr,
            Err(error) => return AppError::from(error).into_response(),
        };
        match expected.key(
            &headers,
            repo_model.id,
            user_id,
            pr.id,
            rg_core::write_receipt::Operation::InlineReviewComment,
            &req,
        ) {
            Ok(key) => key,
            Err(error) => return error.into_response(),
        }
    } else {
        None
    };
    match rg_core::review::service::create_review_comment_with_receipt(
        &state.db,
        repo_model.id,
        number,
        req.review_id,
        user_id,
        req.path,
        req.line,
        req.start_line,
        req.side,
        req.start_side,
        req.body,
        req.suggestion,
        req.commit_id,
        req.reply_to_id,
        recovery.as_ref(),
    )
    .await
    {
        Ok(comment) => (StatusCode::CREATED, Json(comment)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/comments/{id}/suggestion/apply",
    tag = "Reviews",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
        ("id" = i64, Path),
    ),
    responses((status = 200, body = serde_json::Value), (status = 409, body = serde_json::Value))
)]
pub async fn apply_review_suggestion(
    State(state): State<AppState>,
    Path((owner, repo, number, id)): Path<(String, String, i64, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let (actor_id, actor, pr, source_repo, source_namespace) =
        match require_suggestion_source(&state, &headers, &owner, &repo, number).await {
            Ok(access) => access,
            Err(error) => return error.into_response(),
        };
    match rg_core::review::service::apply_suggestion(
        &state.db,
        &state.repo_root,
        &source_repo,
        &source_namespace,
        &pr,
        id,
        &actor,
    )
    .await
    {
        Ok(applied) => {
            after_suggestions_applied(
                &state,
                actor_id,
                &pr,
                &source_repo,
                &source_namespace,
                &applied.commit_sha,
            )
            .await;
            (StatusCode::OK, Json(applied)).into_response()
        }
        // The service returns typed `CoreError` variants, so the status code
        // follows the error kind — `AppError::from` maps Forbidden → 403,
        // Conflict → 409, NotFound → 404, InvalidInput → 400.
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/suggestions/apply",
    tag = "Reviews",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
    ),
    request_body = ApplySuggestionsRequest,
    responses((status = 200, body = serde_json::Value), (status = 409, body = serde_json::Value))
)]
pub async fn apply_review_suggestions(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(request): Json<ApplySuggestionsRequest>,
) -> impl IntoResponse {
    let (actor_id, actor, pr, source_repo, source_namespace) =
        match require_suggestion_source(&state, &headers, &owner, &repo, number).await {
            Ok(access) => access,
            Err(error) => return error.into_response(),
        };
    match rg_core::review::service::apply_suggestions(
        &state.db,
        &state.repo_root,
        &source_repo,
        &source_namespace,
        &pr,
        &request.comment_ids,
        &actor,
    )
    .await
    {
        Ok(applied) => {
            after_suggestions_applied(
                &state,
                actor_id,
                &pr,
                &source_repo,
                &source_namespace,
                &applied.commit_sha,
            )
            .await;
            (StatusCode::OK, Json(applied)).into_response()
        }
        // The service returns typed `CoreError` variants, so the status code
        // follows the error kind — `AppError::from` maps Forbidden → 403,
        // Conflict → 409, NotFound → 404, InvalidInput → 400.
        Err(error) => AppError::from(error).into_response(),
    }
}

#[derive(Deserialize)]
pub struct PreviewSuggestionsRequest {
    pub comment_ids: Vec<i64>,
}

/// Preview applying review suggestions. Runs the same validations as the
/// apply endpoint and returns the files that would change, but writes no
/// commit and marks no comment as applied.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/suggestions/preview",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
    ),
    request_body(content = serde_json::Value),
    responses((status = 200, body = serde_json::Value), (status = 400, body = serde_json::Value), (status = 403, body = serde_json::Value), (status = 409, body = serde_json::Value))
)]
pub async fn preview_review_suggestions(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(request): Json<PreviewSuggestionsRequest>,
) -> impl IntoResponse {
    let (_actor_id, actor, pr, source_repo, source_namespace) =
        match require_suggestion_source(&state, &headers, &owner, &repo, number).await {
            Ok(access) => access,
            Err(error) => return error.into_response(),
        };
    match rg_core::review::service::preview_suggestions(
        &state.db,
        &state.repo_root,
        &source_repo,
        &source_namespace,
        &pr,
        &request.comment_ids,
        &actor,
    )
    .await
    {
        Ok(preview) => (
            StatusCode::OK,
            Json(suggestion_dry_run_body(&preview, &request.comment_ids)),
        )
            .into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

/// Preview answer for suggestion apply: the same validations as an apply,
/// no branch write, no comment marked applied. Webhooks, CI, notifications and
/// the merge queue run only after a real commit, so they are not evaluated.
fn suggestion_dry_run_body(
    preview: &rg_core::review::service::SuggestionsPreview,
    comment_ids: &[i64],
) -> serde_json::Value {
    let files: Vec<&str> = preview
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    serde_json::json!({
        "dry_run": true,
        "head_sha": preview.head_sha,
        "message": preview.message,
        "files": preview.files,
        "would": [{
            "effect": "apply_suggestions",
            "comment_ids": comment_ids,
            "head_sha": preview.head_sha,
            "files": files,
        }],
        "not_evaluated": ["webhook", "ci_trigger", "notification", "merge_queue"],
    })
}

// ── General PR comments (author-only edit/delete) ────────────────────

async fn require_general_comment_writer(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    owner: &str,
    repo: &str,
) -> Result<i64, AppError> {
    let (repo_model, actor_id) = require_authenticated_read(state, headers, owner, repo).await?;
    if repo_model.archived {
        return Err(AppError::forbidden("repository is archived"));
    }
    Ok(actor_id)
}

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/pulls/{number}/reviews/{id}",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
        ("id" = i64, Path, description = "review/comment id"),
    ),
    request_body = UpdatePrCommentRequest,
    responses(
        (status = 200, description = "Updated general comment", body = serde_json::Value),
        (status = 403, description = "Only the author may edit", body = serde_json::Value),
        (status = 404, description = "Comment not found", body = serde_json::Value),
        (status = 409, description = "Not a general comment", body = serde_json::Value),
    )
)]
pub async fn update_pr_comment(
    State(state): State<AppState>,
    Path((owner, repo, number, id)): Path<(String, String, i64, i64)>,
    headers: axum::http::HeaderMap,
    Json(req): Json<UpdatePrCommentRequest>,
) -> impl IntoResponse {
    let actor_id = match require_general_comment_writer(&state, &headers, &owner, &repo).await {
        Ok(actor_id) => actor_id,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::update_general_comment(
        &state.db, &owner, &repo, number, id, actor_id, req.body,
    )
    .await
    {
        Ok(review) => (StatusCode::OK, Json(review)).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pulls/{number}/reviews/{id}",
    tag = "Reviews",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("number" = i64, Path, description = "number"),
        ("id" = i64, Path, description = "review/comment id"),
    ),
    responses(
        (status = 204, description = "Deleted general comment"),
        (status = 403, description = "Only the author may delete", body = serde_json::Value),
        (status = 404, description = "Comment not found", body = serde_json::Value),
        (status = 409, description = "Not a general comment", body = serde_json::Value),
    )
)]
pub async fn delete_pr_comment(
    State(state): State<AppState>,
    Path((owner, repo, number, id)): Path<(String, String, i64, i64)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let actor_id = match require_general_comment_writer(&state, &headers, &owner, &repo).await {
        Ok(actor_id) => actor_id,
        Err(error) => return error.into_response(),
    };
    match rg_core::pull_request::delete_general_comment(
        &state.db, &owner, &repo, number, id, actor_id,
    )
    .await
    {
        Ok(keys) => {
            for key in keys {
                if let Ok(key) = rg_core::blob_storage::BlobKey::new(key) {
                    if let Err(error) = state.blob_storage.delete(&key).await {
                        tracing::warn!(%error, %key, "could not remove a deleted PR comment attachment blob");
                    }
                }
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

// ── Requested reviewers ──────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/pulls/{number}/reviewers",
    tag = "Reviews",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
        ("include_teams" = Option<bool>, Query, description = "Include team requests visible to the caller"),
    ),
    responses((status = 200, body = Vec<ReviewerListEntry>))
)]
pub async fn list_requested_reviewers(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Query(query): Query<RequestedReviewersQuery>,
) -> impl IntoResponse {
    let repo_model = match require_read(&state, &headers, &owner, &repo).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(error) => return AppError::from(error).into_response(),
    };
    let requests = match rg_db::ops::pr_reviewer_request_ops::list_by_pr(&state.db, pr.id).await {
        Ok(requests) => requests,
        Err(error) => return AppError::from(error).into_response(),
    };

    let mut response = Vec::with_capacity(requests.len());
    for request in requests {
        let username = match rg_db::ops::user_ops::find_by_id(&state.db, request.reviewer_id).await
        {
            Ok(Some(user)) => user.username,
            Ok(None) => continue,
            Err(error) => return AppError::from(error).into_response(),
        };
        response.push(ReviewerListEntry::Person(RequestedReviewerResponse {
            id: request.id,
            reviewer_id: request.reviewer_id,
            username,
            requested_by_id: request.requested_by_id,
            created_at: request.created_at,
        }));
    }
    if query.include_teams {
        let actor = super::auth::extract_user_id(&headers, &state.jwt_secret);
        match rg_core::review::team_requests::list(&state.db, &repo_model, &pr, actor).await {
            Ok(teams) => {
                response.extend(
                    teams
                        .into_iter()
                        .map(|team| ReviewerListEntry::Team(team.into())),
                );
            }
            Err(error) => return AppError::from(error).into_response(),
        }
    }
    (StatusCode::OK, Json(response)).into_response()
}

#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/pulls/{number}/reviewers",
    tag = "Reviews",
    request_body(content = serde_json::Value),
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
    ),
    responses(
        (status = 201, body = serde_json::Value),
        (status = 403, body = serde_json::Value),
        (status = 409, body = serde_json::Value),
    )
)]
pub async fn request_reviewer(
    State(state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, i64)>,
    headers: axum::http::HeaderMap,
    Json(body): Json<RequestReviewerRequest>,
) -> impl IntoResponse {
    let (repo_model, actor_id, pr) =
        match require_pr_manager(&state, &headers, &owner, &repo, number).await {
            Ok(result) => result,
            Err(error) => return error.into_response(),
        };
    let username = body.username.trim();
    if username.is_empty() {
        return AppError::bad_request("reviewer username is required").into_response();
    }
    let reviewer = match rg_db::ops::user_ops::find_by_username(&state.db, username).await {
        Ok(Some(user)) if user.is_active && user.deleted_at.is_none() => user,
        Ok(_) => return AppError::not_found("reviewer not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    if reviewer.id == pr.author_id {
        return AppError::bad_request("the PR author cannot be requested as a reviewer")
            .into_response();
    }
    let reviewer_can_read =
        rg_core::repo::service::can_read_repo(&state.db, &repo_model, Some(reviewer.id))
            .await
            .unwrap_or(false);
    if !reviewer_can_read {
        return AppError::bad_request("reviewer does not have access to this repository")
            .into_response();
    }
    match rg_db::ops::pr_reviewer_request_ops::find(&state.db, pr.id, reviewer.id).await {
        Ok(Some(_)) => return AppError::conflict("reviewer is already requested").into_response(),
        Ok(None) => {}
        Err(error) => return AppError::from(error).into_response(),
    }

    let model = rg_db::entities::pr_reviewer_request::ActiveModel {
        id: sea_orm::NotSet,
        pr_id: sea_orm::Set(pr.id),
        reviewer_id: sea_orm::Set(reviewer.id),
        requested_by_id: sea_orm::Set(actor_id),
        created_at: sea_orm::Set(chrono::Utc::now()),
    };
    match rg_db::ops::pr_reviewer_request_ops::create(&state.db, model).await {
        Ok(request) => {
            if let Err(error) = rg_db::ops::pr_event_ops::record(
                &state.db,
                repo_model.id,
                pr.id,
                Some(actor_id),
                "reviewer_requested",
                None,
                serde_json::json!({
                    "request_id": request.id,
                    "reviewer_id": request.reviewer_id,
                    "reviewer": reviewer.username
                }),
            )
            .await
            {
                return AppError::from(error).into_response();
            }
            (
                StatusCode::CREATED,
                Json(RequestedReviewerResponse {
                    id: request.id,
                    reviewer_id: request.reviewer_id,
                    username: reviewer.username,
                    requested_by_id: request.requested_by_id,
                    created_at: request.created_at,
                }),
            )
                .into_response()
        }
        // Lost a race with a concurrent request for the same reviewer.
        Err(error) if is_unique_violation(&error) => {
            AppError::conflict("reviewer is already requested").into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/pulls/{number}/reviewers/{username}",
    tag = "Reviews",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
        ("username" = String, Path),
    ),
    responses((status = 204), (status = 404, body = serde_json::Value))
)]
pub async fn remove_requested_reviewer(
    State(state): State<AppState>,
    Path((owner, repo, number, username)): Path<(String, String, i64, String)>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let (repo_model, actor_id, pr) =
        match require_pr_manager(&state, &headers, &owner, &repo, number).await {
            Ok(result) => result,
            Err(error) => return error.into_response(),
        };
    let reviewer = match rg_db::ops::user_ops::find_by_username(&state.db, &username).await {
        Ok(Some(user)) => user,
        Ok(None) => return AppError::not_found("requested reviewer not found").into_response(),
        Err(error) => return AppError::from(error).into_response(),
    };
    match rg_db::ops::pr_reviewer_request_ops::delete(&state.db, pr.id, reviewer.id).await {
        Ok(0) => AppError::not_found("requested reviewer not found").into_response(),
        Ok(_) => {
            if let Err(error) = rg_db::ops::pr_event_ops::record(
                &state.db,
                repo_model.id,
                pr.id,
                Some(actor_id),
                "reviewer_removed",
                None,
                serde_json::json!({
                    "reviewer_id": reviewer.id,
                    "reviewer": reviewer.username
                }),
            )
            .await
            {
                return AppError::from(error).into_response();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => AppError::from(error).into_response(),
    }
}

// ── Review thread resolution ─────────────────────────────────────────

#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/pulls/{number}/comments/{id}/resolution",
    tag = "Reviews",
    request_body(content = serde_json::Value),
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("number" = i64, Path),
        ("id" = i64, Path),
    ),
    responses((status = 200, body = serde_json::Value), (status = 403, body = serde_json::Value))
)]
pub async fn set_thread_resolution(
    State(state): State<AppState>,
    Path((owner, repo, number, comment_id)): Path<(String, String, i64, i64)>,
    headers: axum::http::HeaderMap,
    Json(body): Json<SetThreadResolutionRequest>,
) -> impl IntoResponse {
    let (repo_model, actor_id) =
        match require_authenticated_read(&state, &headers, &owner, &repo).await {
            Ok(result) => result,
            Err(error) => return error.into_response(),
        };
    let pr = match rg_core::pull_request::get_pr(&state.db, &owner, &repo, number).await {
        Ok(pr) => pr,
        Err(error) => return AppError::from(error).into_response(),
    };
    let root = match rg_core::review::service::get_thread_root(&state.db, pr.id, comment_id).await {
        Ok(root) => root,
        Err(rg_core::error::CoreError::NotFound(_)) => {
            return AppError::not_found("review thread not found").into_response()
        }
        Err(error) => return AppError::from(error).into_response(),
    };
    let can_write = rg_core::repo::service::can_write_repo(&state.db, &repo_model, Some(actor_id))
        .await
        .unwrap_or(false);
    if root.author_id != actor_id && pr.author_id != actor_id && !can_write {
        return AppError::forbidden(
            "only the thread author, PR author, or a repository writer may resolve this thread",
        )
        .into_response();
    }

    match rg_core::review::service::set_thread_resolved(
        &state.db,
        pr.id,
        root.id,
        actor_id,
        body.resolved,
    )
    .await
    {
        Ok(comment) => (StatusCode::OK, Json(comment)).into_response(),
        Err(error) => AppError::from(error).into_response(),
    }
}

// ── Extra request types ───────────────────────────────────────────────

#[derive(Deserialize)]
pub struct DismissReviewRequest {
    pub message: String,
}
