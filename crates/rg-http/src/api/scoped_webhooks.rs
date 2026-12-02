use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use rg_core::webhook::{
    channel::{destination_origin, Format},
    scopes::{self, Scope},
    service::{CreateWebhookRequest, UpdateWebhookRequest},
};
use rg_db::{
    entities::{scoped_webhook as hook, scoped_webhook_delivery as delivery},
    ops::scoped_webhook_ops,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::webhooks::ChannelRequest;
use crate::{error::AppError, AppState};

#[derive(Deserialize)]
pub struct HookPath {
    org: Option<String>,
    kind: Option<String>,
    id: Option<i64>,
    delivery_id: Option<i64>,
}

async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    path: &HookPath,
) -> Result<Scope, AppError> {
    let actor = super::auth::extract_user_id(headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    match (path.org.as_deref(), path.kind.as_deref()) {
        (Some(org), None) => {
            let org = rg_core::org::require_org_admin(&state.db, org, actor).await?;
            Ok(Scope::Organization(org.id))
        }
        (None, Some(kind)) => {
            super::admin::require_admin(state, headers)
                .await
                .ok_or_else(|| AppError::forbidden("site administrator access required"))?;
            match kind {
                "system" => Ok(Scope::System),
                "default" => Ok(Scope::Default),
                _ => Err(AppError::not_found("webhook scope not found")),
            }
        }
        _ => Err(AppError::not_found("webhook scope not found")),
    }
}

async fn load_hook(
    state: &AppState,
    scope: Scope,
    path: &HookPath,
) -> Result<hook::Model, AppError> {
    let id = path
        .id
        .ok_or_else(|| AppError::not_found("webhook not found"))?;
    scoped_webhook_ops::get(&state.db, scope, id)
        .await?
        .ok_or_else(|| AppError::not_found("webhook not found"))
}

async fn delivery_hook(
    state: &AppState,
    headers: &HeaderMap,
    path: &HookPath,
) -> Result<(Scope, hook::Model), AppError> {
    let scope = authorize(state, headers, path).await?;
    if scope == Scope::Default {
        return Err(AppError::not_found(
            "default webhook templates do not receive deliveries",
        ));
    }
    Ok((scope, load_hook(state, scope, path).await?))
}

fn response(hook: hook::Model) -> Value {
    let format = Format::stored(&hook.content_type);
    json!({
        "id": hook.id, "scope": hook.scope, "organization_id": hook.organization_id,
        "url": destination_origin(&hook.url).unwrap_or_default(),
        "channel": format.channel, "content_type": format.content_type(), "secret": null,
        "has_secret": hook.secret.is_some_and(|secret| !secret.is_empty()),
        "active": hook.active, "events": hook.events,
        "created_at": hook.created_at, "updated_at": hook.updated_at,
    })
}

pub async fn list(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
) -> Result<Json<Vec<Value>>, AppError> {
    let scope = authorize(&state, &headers, &path).await?;
    let rows = scoped_webhook_ops::list(&state.db, scope).await?;
    Ok(Json(rows.into_iter().map(response).collect()))
}

pub async fn create(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
    Json(body): Json<ChannelRequest<CreateWebhookRequest>>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let scope = authorize(&state, &headers, &path).await?;
    let hook = scopes::create(&state.db, scope, &body.into_create()?).await?;
    Ok((StatusCode::CREATED, Json(response(hook))))
}

pub async fn get(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let scope = authorize(&state, &headers, &path).await?;
    Ok(Json(response(load_hook(&state, scope, &path).await?)))
}

pub async fn update(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
    Json(body): Json<ChannelRequest<UpdateWebhookRequest>>,
) -> Result<Json<Value>, AppError> {
    let scope = authorize(&state, &headers, &path).await?;
    let existing = load_hook(&state, scope, &path).await?;
    let update = body.into_update(&existing.content_type)?;
    Ok(Json(response(
        scopes::update(&state.db, scope, existing, &update).await?,
    )))
}

pub async fn remove(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let scope = authorize(&state, &headers, &path).await?;
    let existing = load_hook(&state, scope, &path).await?;
    scopes::remove(&state.db, existing).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn deliveries(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
) -> Result<Json<Vec<delivery::Model>>, AppError> {
    let (_, hook) = delivery_hook(&state, &headers, &path).await?;
    Ok(Json(
        scoped_webhook_ops::deliveries(&state.db, hook.id).await?,
    ))
}

pub async fn test_delivery(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<delivery::Model>), AppError> {
    let (scope, hook) = delivery_hook(&state, &headers, &path).await?;
    Ok((
        StatusCode::CREATED,
        Json(scopes::test_delivery(&state.db, scope, &hook).await?),
    ))
}

pub async fn redeliver(
    State(state): State<AppState>,
    Path(path): Path<HookPath>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    let (scope, hook) = delivery_hook(&state, &headers, &path).await?;
    let id = path
        .delivery_id
        .ok_or_else(|| AppError::not_found("delivery not found"))?;
    scopes::redeliver(&state.db, scope, hook, id).await?;
    Ok(Json(json!({ "message": "redelivery triggered" })))
}
