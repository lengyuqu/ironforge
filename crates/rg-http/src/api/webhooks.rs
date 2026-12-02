//! Webhook REST API endpoints.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rg_core::webhook::{
    channel::{destination_origin, Channel, Format},
    service::{CreateWebhookRequest, UpdateWebhookRequest},
};
use sea_orm::DatabaseConnection;
use serde::Deserialize;

use crate::api::repo_access::{require_read, require_write};
use crate::error::AppError;
use crate::AppState;

#[derive(Deserialize)]
pub struct ChannelRequest<T> {
    #[serde(flatten)]
    webhook: T,
    channel: Option<Channel>,
}

impl ChannelRequest<CreateWebhookRequest> {
    pub(crate) fn into_create(mut self) -> Result<CreateWebhookRequest, AppError> {
        super::validation::validate_webhook_url(&self.webhook.url)?;
        if let Some(channel) = self.channel {
            self.webhook.content_type =
                Some(channel.format(self.webhook.content_type.as_deref().unwrap_or("json"))?);
        }
        Ok(self.webhook)
    }
}

impl ChannelRequest<UpdateWebhookRequest> {
    pub(crate) fn into_update(
        mut self,
        stored_format: &str,
    ) -> Result<UpdateWebhookRequest, AppError> {
        if let Some(url) = &self.webhook.url {
            super::validation::validate_webhook_url(url)?;
        }
        let current = Format::stored(stored_format);
        if self.channel.is_some()
            || matches!(self.webhook.content_type.as_deref(), Some("json" | "form"))
        {
            let channel = self.channel.unwrap_or(current.channel);
            let encoding = if channel == current.channel {
                current.content_type()
            } else {
                "json"
            };
            self.webhook.content_type =
                Some(channel.format(self.webhook.content_type.as_deref().unwrap_or(encoding))?);
        }
        Ok(self.webhook)
    }
}

// An incoming webhook URL is often a credential. Only its origin is returned,
// including on writes, so the channel can be identified without revealing the
// endpoint's path, query, or embedded credentials.
fn webhook_response(hook: rg_db::entities::webhook::Model) -> serde_json::Value {
    let format = Format::stored(&hook.content_type);
    let origin = destination_origin(&hook.url);
    serde_json::json!({
        "id": hook.id, "repo_id": hook.repo_id, "url": origin.unwrap_or_default(),
        "channel": format.channel, "content_type": format.content_type(),
        "secret": null, "has_secret": hook.secret.is_some_and(|secret| !secret.is_empty()),
        "active": hook.active, "events": hook.events,
        "created_at": hook.created_at, "updated_at": hook.updated_at,
    })
}

// -- Handlers ---------------------------------------------------------------

/// List webhooks for a repo.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/hooks",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn list_webhooks(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match require_read(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    match rg_core::webhook::service::list_webhooks(&state.db, repo_model.id).await {
        Ok(hooks) => {
            Json(hooks.into_iter().map(webhook_response).collect::<Vec<_>>()).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Create a webhook.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/hooks",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
    ),
    request_body(content = serde_json::Value, description = "Provide a target URL, subscribed events and an optional channel (ironforge, gitea, gogs, slack, discord, dingtalk, telegram, msteams, feishu, matrix, wechatwork or packagist). The response includes the destination origin only."),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn create_webhook(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<ChannelRequest<CreateWebhookRequest>>,
) -> impl IntoResponse {
    let (repo_model, _user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let webhook = match body.into_create() {
        Ok(webhook) => webhook,
        Err(error) => return error.into_response(),
    };
    match rg_core::webhook::service::create_webhook(&state.db, repo_model.id, &webhook).await {
        Ok(hook) => (StatusCode::CREATED, Json(webhook_response(hook))).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Get a webhook by id.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/hooks/{id}",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn get_webhook(
    State(state): State<AppState>,
    Path((owner, repo, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match require_read(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    match resolve_webhook_in_repo(&state.db, repo_model.id, id).await {
        Ok(hook) => Json(webhook_response(hook)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// Update a webhook.
#[utoipa::path(
    patch,
    path = "/repos/{owner}/{name}/hooks/{id}",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    request_body(content = serde_json::Value, description = "Omit the URL and secret to keep them. An empty secret clears it. Changing channels requires a new target URL."),
    responses(
        (status = 200, description = "Updated", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn update_webhook(
    State(state): State<AppState>,
    Path((owner, repo, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(body): Json<ChannelRequest<UpdateWebhookRequest>>,
) -> impl IntoResponse {
    let (repo_model, _user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let existing = match resolve_webhook_in_repo(&state.db, repo_model.id, id).await {
        Ok(hook) => hook,
        Err(e) => return e.into_response(),
    };

    let webhook = match body.into_update(&existing.content_type) {
        Ok(webhook) => webhook,
        Err(error) => return error.into_response(),
    };
    match rg_core::webhook::service::update_webhook(&state.db, &existing, &webhook).await {
        Ok(hook) => Json(webhook_response(hook)).into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Delete a webhook.
#[utoipa::path(
    delete,
    path = "/repos/{owner}/{name}/hooks/{id}",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 204, description = "No content"),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn delete_webhook(
    State(state): State<AppState>,
    Path((owner, repo, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo_model, _user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    if let Err(e) = resolve_webhook_in_repo(&state.db, repo_model.id, id).await {
        return e.into_response();
    }

    match rg_core::webhook::service::delete_webhook(&state.db, id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// List recent deliveries for a webhook.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/hooks/{id}/deliveries",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 200, description = "Success", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn list_deliveries(
    State(state): State<AppState>,
    Path((owner, repo, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let repo_model = match require_read(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    if let Err(e) = resolve_webhook_in_repo(&state.db, repo_model.id, id).await {
        return e.into_response();
    }

    match rg_core::webhook::service::list_deliveries(&state.db, id).await {
        Ok(mut deliveries) => {
            for delivery in &mut deliveries {
                // Older transport errors included the full endpoint in the
                // error chain. URLs in those records may contain credentials.
                if delivery
                    .response_body
                    .as_deref()
                    .is_some_and(|body| body.starts_with("delivery error:") && body.contains("://"))
                {
                    delivery.response_body = Some("delivery error: webhook request failed".into());
                }
            }
            Json(deliveries).into_response()
        }
        Err(e) => AppError::from(e).into_response(),
    }
}

/// Send a synthetic push to a configured webhook and return its delivery record.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/hooks/{id}/test",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
    ),
    responses(
        (status = 201, description = "Completed test attempt, including the receiver outcome", body = serde_json::Value),
        (status = 400, description = "Webhook is inactive"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Repository write access required"),
        (status = 404, description = "Webhook not found in this repository"),
    ),
)]
pub async fn test_delivery(
    State(state): State<AppState>,
    Path((owner, repo, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<rg_db::entities::webhook_delivery::Model>), AppError> {
    let (repo, _) = require_write(&state, &headers, &owner, &repo).await?;
    let hook = resolve_webhook_in_repo(&state.db, repo.id, id).await?;
    let delivery =
        rg_core::webhook::service::test_delivery(&state.db, &hook, &repo.default_branch).await?;
    Ok((StatusCode::CREATED, Json(delivery)))
}

/// Redeliver to the selected hook using its current configuration.
#[utoipa::path(
    post,
    path = "/repos/{owner}/{name}/hooks/{id}/deliveries/{delivery_id}/redeliver",
    tag = "Webhooks",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "name"),
        ("id" = i64, Path, description = "id"),
        ("delivery_id" = i64, Path, description = "delivery_id"),
    ),
    responses(
        (status = 200, description = "Single-hook redelivery requested", body = serde_json::Value),
        (status = 400, description = "Bad request", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
    ),
)]
pub async fn redeliver(
    State(state): State<AppState>,
    Path((owner, repo, id, delivery_id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let (repo_model, _user_id) = match require_write(&state, &headers, &owner, &repo).await {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };

    let hook = match resolve_webhook_in_repo(&state.db, repo_model.id, id).await {
        Ok(hook) => hook,
        Err(e) => return e.into_response(),
    };

    match rg_core::webhook::service::get_delivery(&state.db, delivery_id).await {
        Ok(Some(delivery)) if delivery.webhook_id == hook.id => {}
        Ok(Some(_)) | Ok(None) => return AppError::not_found("delivery not found").into_response(),
        Err(e) => return AppError::from(e).into_response(),
    }

    match rg_core::webhook::service::redeliver(&state.db, delivery_id).await {
        Ok(()) => {
            crate::metrics::recorder::webhook_delivery(true);
            (
                StatusCode::OK,
                Json(serde_json::json!({"message": "redelivery triggered"})),
            )
                .into_response()
        }
        Err(e) => {
            crate::metrics::recorder::webhook_delivery(false);
            AppError::from(e).into_response()
        }
    }
}

// -- Helpers ----------------------------------------------------------------

async fn resolve_webhook_in_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    webhook_id: i64,
) -> Result<rg_db::entities::webhook::Model, AppError> {
    match rg_core::webhook::service::get_webhook(db, webhook_id).await {
        Ok(Some(hook)) if hook.repo_id == repo_id => Ok(hook),
        Ok(Some(_)) | Ok(None) => Err(AppError::not_found("webhook not found")),
        Err(e) => Err(AppError::from(e)),
    }
}
