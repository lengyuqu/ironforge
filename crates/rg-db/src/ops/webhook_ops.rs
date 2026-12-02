//! Database operations for webhooks and webhook deliveries.

use anyhow::{Context, Result};
use sea_orm::*;

use crate::entities::webhook_delivery_payload as payload;

use crate::entities::webhook::{
    self, ActiveModel as WebhookActiveModel, Entity as WebhookEntity, Model as Webhook,
};
use crate::entities::webhook_delivery::{
    ActiveModel as DeliveryActiveModel, Entity as DeliveryEntity, Model as WebhookDelivery,
};

// ── Webhook CRUD ──────────────────────────────────────────────────────────

/// Find a webhook by id.
pub async fn find_by_id(db: &DatabaseConnection, id: i64) -> Result<Option<Webhook>> {
    WebhookEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find webhook by id")
}

/// List webhooks for a repo.
pub async fn list_by_repo(db: &DatabaseConnection, repo_id: i64) -> Result<Vec<Webhook>> {
    WebhookEntity::find()
        .filter(webhook::Column::RepoId.eq(repo_id))
        .order_by_desc(webhook::Column::CreatedAt)
        .order_by_desc(webhook::Column::Id)
        .all(db)
        .await
        .context("db: list webhooks by repo")
}

/// List active webhooks for a repo that listen to a given event.
pub async fn list_active_by_repo_and_event(
    db: &DatabaseConnection,
    repo_id: i64,
    event: &str,
) -> Result<Vec<Webhook>> {
    let mut hooks = WebhookEntity::find()
        .filter(webhook::Column::RepoId.eq(repo_id))
        .filter(webhook::Column::Active.eq(true))
        .all(db)
        .await
        .context("db: list active webhooks by repo and event")?;
    hooks.retain(|hook| subscribes_to(&hook.events, event));
    Ok(hooks)
}

pub(super) fn subscribes_to(events: &str, event: &str) -> bool {
    events.split(',').any(|subscribed| {
        let subscribed = subscribed.trim().to_ascii_lowercase();
        subscribed == event
            || match subscribed.as_str() {
                "*" => true,
                "issues" => event.starts_with("issue."),
                "issue_comment" => event == "issue.comment",
                "pull_request" => event.starts_with("pull_request."),
                "release" => event.starts_with("release."),
                "create" => matches!(event, "tag.created" | "branch.created"),
                "delete" => matches!(event, "tag.deleted" | "branch.deleted"),
                _ => false,
            }
    })
}

/// Create a new webhook.
pub async fn create_webhook(db: &DatabaseConnection, model: WebhookActiveModel) -> Result<Webhook> {
    model.insert(db).await.context("db: create webhook")
}

/// Update a webhook.
pub async fn update_webhook(db: &DatabaseConnection, model: WebhookActiveModel) -> Result<Webhook> {
    model.update(db).await.context("db: update webhook")
}

/// Delete a webhook by id.
pub async fn delete_webhook_by_id(db: &DatabaseConnection, id: i64) -> Result<()> {
    WebhookEntity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete webhook")?;
    Ok(())
}

// ── Webhook Delivery ──────────────────────────────────────────────────────

/// Create a new webhook delivery record.
pub async fn create_delivery(
    db: &DatabaseConnection,
    mut model: DeliveryActiveModel,
) -> Result<WebhookDelivery> {
    let overflow = db.get_database_backend() == DbBackend::MySql
        && [&model.request_payload, &model.response_body].into_iter().any(|field| {
            matches!(field, ActiveValue::Set(Some(text)) | ActiveValue::Unchanged(Some(text)) if text.chars().nth(255).is_some())
        });
    if !overflow {
        return model
            .insert(db)
            .await
            .context("db: create webhook delivery");
    }

    let request_payload = model.request_payload.take().flatten();
    let response_body = model.response_body.take().flatten();
    model.request_payload = Set(None);
    model.response_body = Set(None);
    let tx = db
        .begin()
        .await
        .context("db: begin webhook delivery record")?;
    let mut row = model
        .insert(&tx)
        .await
        .context("db: create webhook delivery")?;
    let stored = payload::ActiveModel {
        delivery_id: Set(row.id),
        request_payload: Set(request_payload),
        response_body: Set(response_body),
    }
    .insert(&tx)
    .await
    .context("db: retain webhook delivery payload")?;
    tx.commit().await.context("db: commit webhook delivery")?;
    row.request_payload = stored.request_payload;
    row.response_body = stored.response_body;
    Ok(row)
}

async fn restore_payloads(db: &DatabaseConnection, rows: &mut [WebhookDelivery]) -> Result<()> {
    if db.get_database_backend() != DbBackend::MySql || rows.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = rows
        .iter()
        .filter(|row| row.request_payload.is_none())
        .map(|row| row.id)
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let stored = payload::Entity::find()
        .filter(payload::Column::DeliveryId.is_in(ids))
        .all(db)
        .await
        .context("db: restore webhook delivery payloads")?;
    let mut by_id: std::collections::HashMap<_, _> = stored
        .into_iter()
        .map(|row| (row.delivery_id, row))
        .collect();
    for row in rows {
        if let Some(stored) = by_id.remove(&row.id) {
            row.request_payload = stored.request_payload;
            row.response_body = stored.response_body;
        }
    }
    Ok(())
}

/// List deliveries for a webhook.
pub async fn list_deliveries_by_webhook(
    db: &DatabaseConnection,
    webhook_id: i64,
) -> Result<Vec<WebhookDelivery>> {
    let mut rows = DeliveryEntity::find()
        .filter(crate::entities::webhook_delivery::Column::WebhookId.eq(webhook_id))
        .order_by_desc(crate::entities::webhook_delivery::Column::CreatedAt)
        .order_by_desc(crate::entities::webhook_delivery::Column::Id)
        .limit(50)
        .all(db)
        .await
        .context("db: list webhook deliveries")?;
    restore_payloads(db, &mut rows).await?;
    Ok(rows)
}

/// Find a delivery by id.
pub async fn find_delivery_by_id(
    db: &DatabaseConnection,
    id: i64,
) -> Result<Option<WebhookDelivery>> {
    let mut row = DeliveryEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find webhook delivery by id")?;
    if let Some(row) = row.as_mut() {
        restore_payloads(db, std::slice::from_mut(row)).await?;
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::subscribes_to;

    #[test]
    fn webhook_subscriptions_support_event_families_without_partial_matches() {
        assert!(subscribes_to("issues,push", "issue.opened"));
        assert!(subscribes_to("pull_request", "pull_request.merged"));
        assert!(subscribes_to("create", "branch.created"));
        assert!(subscribes_to("*", "release.deleted"));
        assert!(!subscribes_to("otherpush,push.partial", "push"));
        assert!(!subscribes_to("pull_request.opened", "pull_request.closed"));
    }
}
