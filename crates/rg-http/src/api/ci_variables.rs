//! REST API for CI variables: plain configuration injected into pipeline jobs.
//!
//! Variables are scoped either to the repository (`environment` absent/empty)
//! or to one deployment environment. An environment-scoped value overrides the
//! repository value of the same name in jobs that name that environment. A
//! secret with the same name still wins at injection time.
//!
//! Reads need repository read access; writes need repository admin. Values are
//! ordinary configuration (not encrypted and returned by reads).

use super::ci_names::{valid_ci_name, OUTPUT_ENV_PREFIX, RESERVED};
use super::repo_access::{require_admin, require_read};
use crate::error::AppError;
use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

pub(crate) const MAX_VARIABLE_VALUE_BYTES: usize = 65_536;
const MAX_ENVIRONMENT_NAME_BYTES: usize = 255;

#[derive(Debug, Deserialize, ToSchema)]
pub struct PutVariableRequest {
    pub value: String,
    /// Deployment environment scope; absent or empty is repository-wide.
    #[serde(default)]
    pub environment: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VariableResponse {
    pub name: String,
    pub value: String,
    /// `null` for a repository-wide variable.
    pub environment: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct VariableQuery {
    /// Filter by deployment environment. Omitted on the list route returns
    /// every scope; an empty value selects repository-scoped variables.
    pub environment: Option<String>,
}

fn response(model: rg_db::entities::ci_variable::Model) -> VariableResponse {
    VariableResponse {
        name: model.name,
        value: model.value,
        environment: (!model.environment.is_empty()).then_some(model.environment),
        created_at: model.created_at,
        updated_at: model.updated_at,
    }
}

fn normalize_environment(raw: Option<&str>) -> Result<String, AppError> {
    let name = raw.unwrap_or("").trim();
    if name.is_empty() {
        return Ok(String::new());
    }
    if name.len() > MAX_ENVIRONMENT_NAME_BYTES || name.chars().any(char::is_control) {
        return Err(AppError::bad_request(
            "environment must contain 1-255 printable characters",
        ));
    }
    Ok(name.to_string())
}

fn validate_value(value: &str) -> Result<(), AppError> {
    if value.len() > MAX_VARIABLE_VALUE_BYTES {
        return Err(AppError::bad_request(format!(
            "variable value must be at most {MAX_VARIABLE_VALUE_BYTES} bytes"
        )));
    }
    if value.contains('\0') {
        return Err(AppError::bad_request(
            "variable value must not contain NUL bytes",
        ));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), AppError> {
    if valid_ci_name(name) {
        return Ok(());
    }
    Err(AppError::bad_request(format!(
        "variable names must match [A-Z_][A-Z0-9_]*, be at most 100 characters, \
         not start with {OUTPUT_ENV_PREFIX}, and not use reserved CI names ({})",
        RESERVED.join(", ")
    )))
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/actions/variables",
    tag = "CI/CD",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        VariableQuery,
    ),
    responses(
        (status = 200, body = [VariableResponse]),
        (status = 400, body = serde_json::Value),
        (status = 403, body = serde_json::Value),
        (status = 404, body = serde_json::Value),
    ),
)]
pub async fn list(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<VariableQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo = match require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    let filter = match query.environment.as_deref() {
        Some(raw) => match normalize_environment(Some(raw)) {
            Ok(environment) => Some(environment),
            Err(error) => return error.into_response(),
        },
        None => None,
    };
    let variables = match rg_db::ops::ci_variable_ops::list_by_repo(&state.db, repo.id).await {
        Ok(items) => items,
        Err(error) => return AppError::internal(error).into_response(),
    };
    let items: Vec<VariableResponse> = variables
        .into_iter()
        .filter(|variable| {
            filter
                .as_ref()
                .is_none_or(|env| variable.environment == *env)
        })
        .map(response)
        .collect();
    (StatusCode::OK, Json(items)).into_response()
}

#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/actions/variables/{variable_name}",
    tag = "CI/CD",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("variable_name" = String, Path),
        VariableQuery,
    ),
    responses(
        (status = 200, body = VariableResponse),
        (status = 400, body = serde_json::Value),
        (status = 403, body = serde_json::Value),
        (status = 404, body = serde_json::Value),
    ),
)]
pub async fn get(
    State(state): State<AppState>,
    Path((owner, name, variable_name)): Path<(String, String, String)>,
    Query(query): Query<VariableQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo = match require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(error) => return error.into_response(),
    };
    if validate_name(&variable_name).is_err() {
        return AppError::not_found("variable not found").into_response();
    }
    let environment = match normalize_environment(query.environment.as_deref()) {
        Ok(environment) => environment,
        Err(error) => return error.into_response(),
    };
    match rg_db::ops::ci_variable_ops::find(&state.db, repo.id, &variable_name, &environment).await
    {
        Ok(Some(variable)) => (StatusCode::OK, Json(response(variable))).into_response(),
        Ok(None) => AppError::not_found("variable not found").into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}

#[utoipa::path(
    put,
    path = "/repos/{owner}/{name}/actions/variables/{variable_name}",
    tag = "CI/CD",
    request_body = PutVariableRequest,
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("variable_name" = String, Path),
    ),
    responses(
        (status = 201, body = VariableResponse),
        (status = 400, body = serde_json::Value),
        (status = 403, body = serde_json::Value),
        (status = 404, body = serde_json::Value),
        (status = 409, body = serde_json::Value),
    ),
)]
pub async fn put(
    State(state): State<AppState>,
    Path((owner, name, variable_name)): Path<(String, String, String)>,
    headers: HeaderMap,
    Json(body): Json<PutVariableRequest>,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = validate_name(&variable_name) {
        return error.into_response();
    }
    if let Err(error) = validate_value(&body.value) {
        return error.into_response();
    }
    let environment = match normalize_environment(body.environment.as_deref()) {
        Ok(environment) => environment,
        Err(error) => return error.into_response(),
    };
    match rg_db::ops::ci_variable_ops::upsert(
        &state.db,
        repo.id,
        &variable_name,
        &environment,
        &body.value,
    )
    .await
    {
        Ok((variable, _created)) => (StatusCode::CREATED, Json(response(variable))).into_response(),
        Err(error) if error.to_string().to_ascii_lowercase().contains("unique") => {
            AppError::conflict("variable was modified concurrently; retry").into_response()
        }
        Err(error) => AppError::internal(error).into_response(),
    }
}

#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/actions/variables/{variable_name}",
    tag = "CI/CD",
    params(
        ("owner" = String, Path),
        ("name" = String, Path),
        ("variable_name" = String, Path),
        VariableQuery,
    ),
    responses(
        (status = 204),
        (status = 400, body = serde_json::Value),
        (status = 403, body = serde_json::Value),
        (status = 404, body = serde_json::Value),
    ),
)]
pub async fn delete(
    State(state): State<AppState>,
    Path((owner, name, variable_name)): Path<(String, String, String)>,
    Query(query): Query<VariableQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo, _) = match require_admin(&state, &headers, &owner, &name).await {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    let environment = match normalize_environment(query.environment.as_deref()) {
        Ok(environment) => environment,
        Err(error) => return error.into_response(),
    };
    match rg_db::ops::ci_variable_ops::delete(&state.db, repo.id, &variable_name, &environment)
        .await
    {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => AppError::not_found("variable not found").into_response(),
        Err(error) => AppError::internal(error).into_response(),
    }
}
