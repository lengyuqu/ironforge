//! Manage organization branch rules and inspect inherited repository policy.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::Utc;
use rg_core::{
    auth::pat_scope::has_scope,
    branch_protection::organization::{self, Rules},
};
use rg_db::{
    entities::{organization::Model as Organization, organization_branch_rule as rule},
    ops::org_ops,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
    TransactionTrait,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    auth,
    branch_protection::{CreateProtectionRequest, UpdateProtectionRequest},
    repo_access,
};
use crate::{error::AppError, AppState};

#[utoipa::path(get, path = "/orgs/{name}/branches/protection", tag = "Organizations",
    params(("name" = String, Path)), responses((status = 200, body = [Value]), (status = 403), (status = 404)))]
pub async fn list(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<Value>>, AppError> {
    let org = rg_core::org::require_org_read(
        &state.db,
        &name,
        auth::extract_user_id(&headers, &state.jwt_secret),
    )
    .await?;
    Ok(Json(
        organization::list(&state.db, org.id)
            .await?
            .iter()
            .map(|rule| organization::response(rule, &org.name))
            .collect(),
    ))
}

async fn check_token(
    state: &AppState,
    db: &impl sea_orm::ConnectionTrait,
    headers: &HeaderMap,
) -> Result<(), AppError> {
    if headers.contains_key(super::audit::ACCESS_TOKEN_ID_HEADER)
        && auth::extract_bearer_claims(headers, &state.jwt_secret).is_none()
    {
        return Err(AppError::forbidden("access token is no longer valid"));
    }
    for claims in [
        auth::extract_claims(headers, &state.jwt_secret),
        auth::extract_bearer_claims(headers, &state.jwt_secret),
    ]
    .into_iter()
    .flatten()
    {
        if auth::validate_session(db, &claims).await.is_none() {
            return Err(AppError::forbidden("session is no longer valid"));
        }
        if let Some(token) = auth::session_access_token(db, &claims).await? {
            if !has_scope(&token.scopes, "repo:write")
                || token.repo_allowlist.is_some()
                || token.ref_allowlist.is_some()
            {
                return Err(AppError::forbidden(
                    "organization rules require an unrestricted write credential",
                ));
            }
        }
    }
    Ok(())
}

async fn write(
    state: &AppState,
    headers: &HeaderMap,
    name: &str,
) -> Result<(DatabaseTransaction, Organization, i64), AppError> {
    let actor = auth::extract_user_id(headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let org = rg_core::org::require_org_admin(&state.db, name, actor).await?;
    let txn = state.db.begin().await?;
    let locked = org_ops::lock_org(&txn, org.id)
        .await?
        .filter(|row| row.name == org.name)
        .ok_or_else(|| AppError::not_found("organization not found"))?;
    check_token(state, &txn, headers).await?;
    if !rg_core::org::can_admin_org(&txn, locked.id, actor).await? {
        return Err(AppError::forbidden("requires organization admin"));
    }
    Ok((txn, locked, actor))
}

fn validate(
    pattern: &str,
    count: Option<i64>,
    checks: Option<&[String]>,
    users: Option<&[i64]>,
) -> Result<(), AppError> {
    let literal = pattern.replace('*', "x");
    if pattern.chars().count() > 255
        || pattern.is_empty()
        || pattern.starts_with("refs/")
        || gix::refs::FullName::try_from(format!("refs/heads/{literal}")).is_err()
    {
        return Err(AppError::bad_request("invalid branch pattern"));
    }
    if count.is_some_and(|value| value < 0) {
        return Err(AppError::bad_request(
            "required_approvals cannot be negative",
        ));
    }
    if checks.is_some_and(|items| {
        items
            .iter()
            .any(|value| value.trim().is_empty() || value.chars().any(char::is_control))
    }) {
        return Err(AppError::bad_request(
            "required checks must be nonempty printable names",
        ));
    }
    if users.is_some_and(|items| items.iter().any(|&value| value <= 0)) {
        return Err(AppError::bad_request("allowed user IDs must be positive"));
    }
    Ok(())
}

async fn audit(
    state: &AppState,
    headers: &HeaderMap,
    org: &Organization,
    actor: i64,
    action: &str,
    rule: &rule::Model,
) {
    super::audit::record_write(
        &state.db,
        actor,
        action,
        "organization_branch_rule",
        Some(rule.id),
        &org.name,
        headers,
        json!({"org_id": org.id, "branch_name": rule.branch_name}),
    )
    .await;
}

#[utoipa::path(post, path = "/orgs/{name}/branches/protection", tag = "Organizations",
    params(("name" = String, Path)), request_body = CreateProtectionRequest,
    responses((status = 201, body = Value), (status = 403), (status = 409)))]
pub async fn create(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CreateProtectionRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    validate(
        &body.branch_name,
        body.required_approvals,
        body.required_status_checks.as_deref(),
        body.allowed_push_user_ids.as_deref(),
    )?;
    let (txn, org, actor) = write(&state, &headers, &name).await?;
    if rule::Entity::find()
        .filter(rule::Column::OrgId.eq(org.id))
        .filter(rule::Column::BranchName.eq(&body.branch_name))
        .one(&txn)
        .await?
        .is_some()
    {
        return Err(AppError::conflict(
            "organization rule already exists for this pattern",
        ));
    }
    let now = Utc::now();
    let row = rule::ActiveModel {
        org_id: Set(org.id),
        branch_name: Set(body.branch_name),
        require_pr: Set(body.require_pr),
        require_status_check: Set(body.require_status_check),
        required_status_checks: Set(body
            .required_status_checks
            .map(|value| json!(value).to_string())),
        require_approval: Set(body.require_approval),
        required_approvals: Set(body.required_approvals),
        allow_force_push: Set(body.allow_force_push),
        require_signed_commits: Set(body.require_signed_commits),
        allowed_push_user_ids: Set(body
            .allowed_push_user_ids
            .map(|value| json!(value).to_string())),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    audit(
        &state,
        &headers,
        &org,
        actor,
        "organization.branch_rule.create",
        &row,
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(organization::response(&row, &org.name)),
    ))
}

async fn by_id(
    db: &impl sea_orm::ConnectionTrait,
    org: i64,
    id: i64,
) -> Result<rule::Model, AppError> {
    rule::Entity::find_by_id(id)
        .filter(rule::Column::OrgId.eq(org))
        .one(db)
        .await?
        .ok_or_else(|| AppError::not_found("organization branch rule not found"))
}

#[utoipa::path(get, path = "/orgs/{name}/branches/protection/{id}", tag = "Organizations",
    params(("name" = String, Path), ("id" = i64, Path)), responses((status = 200, body = Value), (status = 403), (status = 404)))]
pub async fn get(
    State(state): State<AppState>,
    Path((name, id)): Path<(String, i64)>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let org = rg_core::org::require_org_read(
        &state.db,
        &name,
        auth::extract_user_id(&headers, &state.jwt_secret),
    )
    .await?;
    let row = by_id(&state.db, org.id, id).await?;
    Ok(Json(organization::response(&row, &org.name)))
}

#[utoipa::path(patch, path = "/orgs/{name}/branches/protection/{id}", tag = "Organizations",
    params(("name" = String, Path), ("id" = i64, Path)), request_body = UpdateProtectionRequest,
    responses((status = 200, body = Value), (status = 403), (status = 404)))]
pub async fn update(
    State(state): State<AppState>,
    Path((name, id)): Path<(String, i64)>,
    headers: HeaderMap,
    Json(body): Json<UpdateProtectionRequest>,
) -> Result<Json<Value>, AppError> {
    let (txn, org, actor) = write(&state, &headers, &name).await?;
    let row = by_id(&txn, org.id, id).await?;
    validate(
        &row.branch_name,
        body.required_approvals,
        body.required_status_checks.as_deref(),
        body.allowed_push_user_ids.as_deref(),
    )?;
    let mut active: rule::ActiveModel = row.into();
    if let Some(value) = body.require_pr {
        active.require_pr = Set(value);
    }
    if let Some(value) = body.require_status_check {
        active.require_status_check = Set(value);
    }
    if let Some(value) = body.required_status_checks {
        active.required_status_checks = Set(Some(json!(value).to_string()));
    }
    if let Some(value) = body.require_approval {
        active.require_approval = Set(value);
    }
    if let Some(value) = body.required_approvals {
        active.required_approvals = Set(Some(value));
    }
    if let Some(value) = body.allow_force_push {
        active.allow_force_push = Set(value);
    }
    if let Some(value) = body.require_signed_commits {
        active.require_signed_commits = Set(value);
    }
    if let Some(value) = body.allowed_push_user_ids {
        active.allowed_push_user_ids = Set(Some(json!(value).to_string()));
    }
    active.updated_at = Set(Utc::now());
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    audit(
        &state,
        &headers,
        &org,
        actor,
        "organization.branch_rule.update",
        &updated,
    )
    .await;
    Ok(Json(organization::response(&updated, &org.name)))
}

#[utoipa::path(delete, path = "/orgs/{name}/branches/protection/{id}", tag = "Organizations",
    params(("name" = String, Path), ("id" = i64, Path)), responses((status = 204), (status = 403), (status = 404)))]
pub async fn delete(
    State(state): State<AppState>,
    Path((name, id)): Path<(String, i64)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let (txn, org, actor) = write(&state, &headers, &name).await?;
    let row = by_id(&txn, org.id, id).await?;
    rule::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    audit(
        &state,
        &headers,
        &org,
        actor,
        "organization.branch_rule.delete",
        &row,
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/branches/protection/inherited", tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path)), responses((status = 200, body = [Value]), (status = 403), (status = 404)))]
pub async fn inherited(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Vec<Value>>, AppError> {
    let repo = repo_access::require_read(&state, &headers, &owner, &name).await?;
    let Some(id) = repo.org_id else {
        return Ok(Json(Vec::new()));
    };
    let org = org_ops::get_org(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found("organization not found"))?;
    Ok(Json(
        organization::list(&state.db, org.id)
            .await?
            .iter()
            .map(|rule| organization::response(rule, &org.name))
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct EffectiveQuery {
    branch: String,
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/branches/protection/effective", tag = "Repositories",
    params(("owner" = String, Path), ("name" = String, Path), ("branch" = String, Query)),
    responses((status = 200, body = Value), (status = 400), (status = 403), (status = 404)))]
pub async fn effective(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<EffectiveQuery>,
) -> Result<Json<Value>, AppError> {
    let repo = repo_access::require_read(&state, &headers, &owner, &name).await?;
    if query.branch.is_empty()
        || query.branch.len() > 1024
        || query.branch.starts_with("refs/")
        || gix::refs::FullName::try_from(format!("refs/heads/{}", query.branch)).is_err()
    {
        return Err(AppError::bad_request("invalid branch name"));
    }
    let rules = Rules::load(&state.db, repo.id).await?;
    Ok(Json(
        rules.effective(&state.db, repo.id, &query.branch).await?,
    ))
}
