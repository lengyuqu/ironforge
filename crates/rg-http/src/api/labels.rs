//! Label REST API.
//!
//! GET    /api/v1/repos/:owner/:name/labels      — list labels
//! POST   /api/v1/repos/:owner/:name/labels      — create label
//! GET    /api/v1/repos/:owner/:name/labels/:id  — get label
//! PATCH  /api/v1/repos/:owner/:name/labels/:id  — update label
//! DELETE /api/v1/repos/:owner/:name/labels/:id  — delete label

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::api::repo_access::{require_read, require_write};
use crate::error::AppError;
use crate::AppState;

/// Request body for creating a label.
#[derive(Deserialize, ToSchema)]
pub struct CreateLabelRequest {
    pub name: String,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Request body for updating a label.
#[derive(Deserialize, ToSchema)]
pub struct UpdateLabelRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Tri-state: absent leaves the stored description alone, JSON `null`
    /// clears it, a string replaces it.
    ///
    /// The custom deserializer is required: serde's own `Option<Option<T>>`
    /// maps both an absent field and an explicit `null` to `None`, so "leave it
    /// alone" and "clear it" became the same request and the description could
    /// never be cleared. `de_clearable_str` wraps the value, so absent stays
    /// `None` and `null` becomes `Some(None)`.
    #[serde(default, deserialize_with = "crate::api::issues::de_clearable_str")]
    pub description: Option<Option<String>>,
}

#[derive(Deserialize)]
pub struct ListLabelsQuery {
    #[serde(default)]
    include_counts: bool,
}

#[derive(Serialize)]
pub struct ListedLabel {
    #[serde(flatten)]
    label: rg_db::entities::label::Model,
    #[serde(skip_serializing_if = "Option::is_none")]
    open_issues: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_issues: Option<i64>,
}

/// GET /api/v1/repos/:owner/:name/labels
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/labels",
    tag = "Labels",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("include_counts" = Option<bool>, Query, description = "Include open and closed issue counts"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn list_labels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListLabelsQuery>,
) -> Result<Json<Vec<ListedLabel>>, AppError> {
    use rg_db::ops::label_ops;

    let repo = require_read(&state, &headers, &owner, &name).await?;
    let labels = label_ops::list_by_repo(&state.db, repo.id).await?;
    let counts = if query.include_counts && !labels.is_empty() {
        label_ops::issue_counts_by_label(&state.db, repo.id).await?
    } else {
        Default::default()
    };
    Ok(Json(
        labels
            .into_iter()
            .map(|label| {
                let (open, closed) = counts.get(&label.id).copied().unwrap_or_default();
                ListedLabel {
                    label,
                    open_issues: query.include_counts.then_some(open),
                    closed_issues: query.include_counts.then_some(closed),
                }
            })
            .collect(),
    ))
}

/// GET /api/v1/repos/:owner/:name/labels/:id
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/labels/{id}",
    tag = "Labels",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
    ),
)]
pub async fn get_label(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let _repo = match require_read(&state, &headers, &owner, &name).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    match rg_core::label::service::get_label(&state.db, &owner, &name, id).await {
        Ok(label) => (StatusCode::OK, Json(serde_json::json!(label))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// POST /api/v1/repos/:owner/:name/labels
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/labels",
    tag = "Labels",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 409, description = "A label with this name already exists", body = serde_json::Value),
    ),
)]
pub async fn create_label(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<CreateLabelRequest>,
) -> impl IntoResponse {
    let (_repo, _user_id) = match require_write(&state, &headers, &owner, &name).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    // Input validation
    let label_name = match super::validation::require_valid_text(
        &body.name,
        super::validation::MAX_LABEL_NAME_LEN,
        "label name",
    ) {
        Ok(n) => n,
        Err(e) => return e.into_response(),
    };
    let color = match super::validation::validate_color(&body.color) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = super::validation::validate_optional_text(
        &body.description,
        super::validation::MAX_LABEL_DESC_LEN,
        "label description",
    ) {
        return e.into_response();
    }

    match rg_core::label::service::create_label(
        &state.db,
        &owner,
        &name,
        label_name,
        color,
        body.description,
    )
    .await
    {
        Ok(label) => (StatusCode::CREATED, Json(serde_json::json!(label))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// PATCH /api/v1/repos/:owner/:name/labels/:id
#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/labels/{id}",
    tag = "Labels",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    request_body(content = serde_json::Value),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Label not found in this repository", body = serde_json::Value),
        (status = 409, description = "A label with this name already exists", body = serde_json::Value),
    ),
)]
pub async fn update_label(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
    Json(body): Json<UpdateLabelRequest>,
) -> impl IntoResponse {
    let (repo, _user_id) = match require_write(&state, &headers, &owner, &name).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    // A PATCH must not be a way to write a name, colour or description the
    // create endpoint rejects.
    let label_name = match body.name.as_deref() {
        Some(name) => match super::validation::require_valid_text(
            name,
            super::validation::MAX_LABEL_NAME_LEN,
            "label name",
        ) {
            Ok(n) => Some(n),
            Err(e) => return e.into_response(),
        },
        None => None,
    };
    let color = match body.color.as_deref() {
        Some(color) => match super::validation::validate_color(color) {
            Ok(c) => Some(c),
            Err(e) => return e.into_response(),
        },
        None => None,
    };
    if let Some(Some(description)) = body.description.as_ref() {
        if let Err(e) = super::validation::validate_optional_text(
            &Some(description.clone()),
            super::validation::MAX_LABEL_DESC_LEN,
            "label description",
        ) {
            return e.into_response();
        }
    }
    match rg_core::label::service::update_label(
        &state.db,
        repo.id,
        id,
        label_name,
        color,
        // An absent `description` used to arrive as `Some(None)` and erased the
        // stored text of every label whose PATCH only touched the name or
        // colour. Absent now leaves it alone; JSON `null` still clears it.
        body.description,
    )
    .await
    {
        Ok(label) => (StatusCode::OK, Json(serde_json::json!(label))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// DELETE /api/v1/repos/:owner/:name/labels/:id
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/labels/{id}",
    tag = "Labels",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Deleted", body = serde_json::Value),
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Label not found in this repository", body = serde_json::Value),
    ),
)]
pub async fn delete_label(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> impl IntoResponse {
    let (repo, _user_id) = match require_write(&state, &headers, &owner, &name).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    match rg_core::label::service::delete_label(&state.db, repo.id, id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}
