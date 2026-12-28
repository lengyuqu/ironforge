//! The receipt lookup uses the same repository authorization as other reads.
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap},
    response::IntoResponse,
    Json,
};
use rg_core::write_receipt::{self, Key, Operation};
use serde::Serialize;

use super::repo_access::require_authenticated_read;
use crate::{error::AppError, AppState};

pub(super) const HEADER: &str = "x-ironforge-write-recovery";

pub fn key(
    headers: &HeaderMap,
    repo_id: i64,
    actor_id: i64,
    operation: Operation,
    input: &impl Serialize,
) -> Result<Option<Key>, AppError> {
    let Some(value) = headers.get(HEADER) else {
        return Ok(None);
    };
    let parts = value
        .to_str()
        .ok()
        .and_then(|value| value.split_once(':'))
        .and_then(|(id, scope)| scope.split_once(':').map(|(repo, actor)| (id, repo, actor)));
    let Some((id, repo, actor)) = parts.filter(|(id, _, _)| write_receipt::valid_id(id)) else {
        return Err(AppError::bad_request("invalid write recovery header"));
    };
    if repo.parse() != Ok(repo_id) || actor.parse() != Ok(actor_id) {
        return Err(AppError::conflict(
            "write recovery scope does not match the current repository and account",
        ));
    }
    if headers.contains_key("idempotency-key") {
        return Err(AppError::bad_request(
            "write recovery cannot share an idempotency key",
        ));
    }
    let bytes = serde_json::to_vec(input).map_err(AppError::internal)?;
    Ok(Some(Key::new(
        repo_id,
        actor_id,
        operation,
        id.into(),
        &bytes,
    )))
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/write-receipts/{operation}/{operation_id}", tag = "Repositories", responses((status = 200, body = serde_json::Value)))]
pub async fn receipt(
    State(state): State<AppState>,
    Path((owner, repo, operation, id)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    let (repo, actor) = require_authenticated_read(&state, &headers, &owner, &repo).await?;
    let operation = Operation::parse(&operation)
        .filter(|_| write_receipt::valid_id(&id))
        .ok_or_else(|| AppError::bad_request("invalid operation or recovery ID"))?;
    if matches!(operation, Operation::IssueCreate) {
        use rg_core::repo::features::{self, Feature};
        features::require(&state.db, repo.id, Feature::Issues).await?;
    }
    let receipt = write_receipt::lookup(&state.db, repo.id, actor, operation, &id)
        .await?
        .map(|row| serde_json::json!({"id": row.object_id, "number": row.object_number}));
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(serde_json::json!({
            "repo_id": repo.id,
            "actor_id": actor,
            "receipt": receipt
        })),
    ))
}

#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct ReopenRequest {
    pub expected_object_id: i64,
    pub expected_updated_at: chrono::DateTime<chrono::Utc>,
    #[schema(value_type = Object)]
    pub expected_snapshot: serde_json::Value,
    pub comment: String,
}

#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct LockRequest {
    #[schema(value_type = Option<String>)]
    pub reason: Option<rg_core::discussion::LockReason>,
}

#[derive(serde::Deserialize)]
pub struct ExpectedParent {
    pub expected_object_id: Option<i64>,
}

impl ExpectedParent {
    pub fn key(
        &self,
        headers: &HeaderMap,
        repo: i64,
        actor: i64,
        parent: i64,
        operation: Operation,
        request: &impl Serialize,
    ) -> Result<Option<Key>, AppError> {
        if self.expected_object_id.is_some_and(|id| id != parent)
            || (headers.contains_key(HEADER) && self.expected_object_id != Some(parent))
        {
            return Err(AppError::conflict("discussion parent identity changed"));
        }
        key(headers, repo, actor, operation, &(parent, request))
    }
}
