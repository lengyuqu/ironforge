//! Organization and site webhooks and the templates copied into new repositories.

use anyhow::{Context, Result};
use chrono::Utc;
use rg_db::{
    entities::{repository, scoped_webhook as hook, scoped_webhook_delivery as delivery},
    ops::{repo_ops, scoped_webhook_ops as db_hooks},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    QueryFilter, QueryOrder, Set,
};
use serde_json::{json, Value};

use crate::error::{CoreError, CoreResult};

use super::service::{
    enqueue_retry_payload, new_configuration, send_attempt, updated_configuration,
    CreateWebhookRequest, DeliveryTarget, EventEnvelope, HookConfig, UpdateWebhookRequest,
    TEST_DELIVERY_EVENT,
};

pub use db_hooks::Scope;

fn validate_default_copy(
    db: &DatabaseConnection,
    scope: Scope,
    config: &HookConfig,
) -> CoreResult<()> {
    if scope == Scope::Default && db.get_database_backend() == DbBackend::MySql {
        // A template has to fit the legacy repository hook columns when copied.
        for (field, value) in [
            ("URL", config.url.as_str()),
            ("secret", config.secret.as_deref().unwrap_or_default()),
            ("event list", config.events.as_str()),
        ] {
            if value.chars().nth(255).is_some() {
                return Err(CoreError::invalid_input(format!(
                    "default webhook {field} must fit within 255 characters on MySQL"
                )));
            }
        }
    }
    Ok(())
}

pub async fn create(
    db: &DatabaseConnection,
    scope: Scope,
    req: &CreateWebhookRequest,
) -> CoreResult<hook::Model> {
    let config = new_configuration(req).await?;
    validate_default_copy(db, scope, &config)?;
    let (kind, organization_id) = scope.storage();
    let now = Utc::now();
    let row = hook::ActiveModel {
        scope: Set(kind.into()),
        organization_id: Set(organization_id),
        url: Set(config.url),
        content_type: Set(config.content_type),
        secret: Set(config.secret),
        active: Set(config.active),
        events: Set(config.events),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    Ok(row.insert(db).await.context("db: create scoped webhook")?)
}

pub async fn update(
    db: &DatabaseConnection,
    scope: Scope,
    existing: hook::Model,
    req: &UpdateWebhookRequest,
) -> CoreResult<hook::Model> {
    let config = updated_configuration(
        &HookConfig {
            url: existing.url.clone(),
            content_type: existing.content_type.clone(),
            secret: existing.secret.clone(),
            active: existing.active,
            events: existing.events.clone(),
        },
        req,
    )
    .await?;
    validate_default_copy(db, scope, &config)?;
    let mut row: hook::ActiveModel = existing.into();
    row.url = Set(config.url);
    row.content_type = Set(config.content_type);
    row.secret = Set(config.secret);
    row.active = Set(config.active);
    row.events = Set(config.events);
    row.updated_at = Set(Utc::now());
    Ok(row.update(db).await.context("db: update scoped webhook")?)
}

pub async fn remove(db: &DatabaseConnection, existing: hook::Model) -> CoreResult<()> {
    let row: hook::ActiveModel = existing.into();
    row.delete(db).await.context("db: delete scoped webhook")?;
    Ok(())
}

async fn allowed_source(
    db: &DatabaseConnection,
    scope: Scope,
    repo_id: i64,
) -> CoreResult<repository::Model> {
    let repo = repo_ops::find_by_id(db, repo_id)
        .await?
        .filter(|repo| scope.allows_delivery_from(repo))
        .ok_or_else(|| CoreError::not_found("webhook source repository is outside this scope"))?;
    if let Scope::Organization(id) = scope {
        if rg_db::ops::org_ops::get_org(db, id).await?.is_none() {
            return Err(CoreError::not_found("webhook organization not found"));
        }
    }
    Ok(repo)
}

async fn record(
    db: &DatabaseConnection,
    hook: &hook::Model,
    repo: repository::Model,
    event: &str,
    body: &str,
) -> Result<(delivery::Model, bool)> {
    let source_repository = crate::repo::service::repo_owner_and_name_by_id(db, repo.id)
        .await?
        .map(|(owner, name)| format!("{owner}/{name}"))
        .unwrap_or_else(|| repo.name.clone());
    let result = send_attempt(
        db,
        DeliveryTarget {
            source_repo_id: repo.id,
            url: &hook.url,
            content_type: &hook.content_type,
            secret: hook.secret.as_deref(),
        },
        event,
        body,
    )
    .await;
    let row = delivery::ActiveModel {
        webhook_id: Set(hook.id),
        source_repo_id: Set(repo.id),
        source_repository: Set(source_repository),
        event: Set(event.into()),
        delivery_id: Set(result.id),
        response_status: Set(result.status),
        request_payload: Set(Some(body.into())),
        response_body: Set(result.response),
        duration_ms: Set(Some(result.duration_ms)),
        created_at: Set(Utc::now()),
        ..Default::default()
    };
    Ok((
        row.insert(db).await.context("db: record scoped delivery")?,
        result.should_retry,
    ))
}

pub(super) fn spawn_delivery(
    db: DatabaseConnection,
    hook: hook::Model,
    repo_id: i64,
    event: String,
    body: String,
) {
    tokio::spawn(async move {
        if let Err(error) = dispatch(&db, &hook, repo_id, &event, &body).await {
            tracing::warn!(webhook_id = hook.id, source_repo_id = repo_id, %error, "scoped webhook delivery stopped");
        }
    });
}

async fn dispatch(
    db: &DatabaseConnection,
    selected: &hook::Model,
    repo_id: i64,
    event: &str,
    body: &str,
) -> Result<()> {
    let scope = Scope::from_hook(selected).context("invalid stored webhook scope")?;
    let Some(current) = db_hooks::get(db, scope, selected.id)
        .await?
        .filter(|hook| hook.active)
    else {
        return Ok(());
    };
    let repo = allowed_source(db, scope, repo_id).await?;
    let (_, retry) = record(db, &current, repo, event, body).await?;
    if retry {
        enqueue_retry_payload(db, json!({
            "scoped_webhook_id": current.id, "source_repo_id": repo_id, "event": event, "payload": body,
        })).await;
    }
    Ok(())
}

pub(super) async fn deliver_retry(db: &DatabaseConnection, id: i64, payload: &Value) -> Result<()> {
    let repo_id = payload["source_repo_id"]
        .as_i64()
        .context("retry has no source repository")?;
    let event = payload["event"].as_str().context("retry has no event")?;
    let body = payload["payload"]
        .as_str()
        .context("retry has no payload")?;
    let Some(current) = hook::Entity::find_by_id(id)
        .one(db)
        .await?
        .filter(|hook| hook.active)
    else {
        return Ok(());
    };
    let scope = Scope::from_hook(&current).context("invalid stored webhook scope")?;
    let repo = match allowed_source(db, scope, repo_id).await {
        Ok(repo) => repo,
        Err(CoreError::NotFound(_)) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if record(db, &current, repo, event, body).await?.1 {
        anyhow::bail!("webhook delivery needs another attempt");
    }
    Ok(())
}

pub async fn test_delivery(
    db: &DatabaseConnection,
    scope: Scope,
    hook: &hook::Model,
) -> CoreResult<delivery::Model> {
    if !hook.active {
        return Err(CoreError::invalid_input(
            "enable this webhook before sending a test",
        ));
    }
    let live = repository::Entity::find().filter(repository::Column::DeletedAt.is_null());
    let candidates = match scope {
        Scope::Default => {
            return Err(CoreError::not_found(
                "default webhook templates do not receive deliveries",
            ))
        }
        Scope::Organization(org_id) => live.filter(repository::Column::OrgId.eq(org_id)),
        Scope::System => live,
    };
    let repo = candidates
        .order_by_asc(repository::Column::IsPrivate)
        .order_by_asc(repository::Column::Id)
        .one(db)
        .await
        .context("db: choose webhook test source")?
        .ok_or_else(|| {
            CoreError::invalid_input("there is no repository in this webhook's scope")
        })?;
    let body = EventEnvelope::new(
        repo.id,
        "push",
        None,
        json!({
            "test": true,
            "title": "Webhook test",
            "ref": format!("refs/heads/{}", repo.default_branch),
            "before": "0000000000000000000000000000000000000000",
            "after": "0000000000000000000000000000000000000000",
            "commits": [],
            "total_commits": 0
        }),
    )
    .to_value()
    .to_string();
    Ok(record(db, hook, repo, TEST_DELIVERY_EVENT, &body).await?.0)
}

pub async fn redeliver(
    db: &DatabaseConnection,
    scope: Scope,
    hook: hook::Model,
    delivery_id: i64,
) -> CoreResult<()> {
    if !hook.active {
        return Err(CoreError::invalid_input(
            "enable this webhook before resending",
        ));
    }
    let row = delivery::Entity::find_by_id(delivery_id)
        .filter(delivery::Column::WebhookId.eq(hook.id))
        .one(db)
        .await
        .context("db: read scoped webhook delivery")?
        .ok_or_else(|| CoreError::not_found("delivery not found"))?;
    if row.event == TEST_DELIVERY_EVENT {
        return Err(CoreError::invalid_input(
            "use the test delivery action to send a new sample",
        ));
    }
    allowed_source(db, scope, row.source_repo_id).await?;
    let body = row
        .request_payload
        .ok_or_else(|| CoreError::invalid_input("delivery has no retained event payload"))?;
    spawn_delivery(db.clone(), hook, row.source_repo_id, row.event, body);
    Ok(())
}
