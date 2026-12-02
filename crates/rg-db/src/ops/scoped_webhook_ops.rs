use anyhow::{Context, Result};
use sea_orm::*;

use crate::entities::{
    repository, scoped_webhook as hook, scoped_webhook_delivery as delivery, webhook,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Organization(i64),
    System,
    Default,
}

impl Scope {
    pub fn storage(self) -> (&'static str, Option<i64>) {
        match self {
            Self::Organization(id) => ("organization", Some(id)),
            Self::System => ("system", None),
            Self::Default => ("default", None),
        }
    }

    pub fn from_hook(hook: &hook::Model) -> Option<Self> {
        match (hook.scope.as_str(), hook.organization_id) {
            ("organization", Some(id)) => Some(Self::Organization(id)),
            ("system", None) => Some(Self::System),
            ("default", None) => Some(Self::Default),
            _ => None,
        }
    }

    pub fn allows_delivery_from(self, repo: &repository::Model) -> bool {
        repo.deleted_at.is_none()
            && match self {
                Self::Organization(id) => repo.org_id == Some(id),
                Self::System => true,
                Self::Default => false,
            }
    }
}

fn scope_condition(scope: Scope) -> Condition {
    let (kind, org) = scope.storage();
    Condition::all()
        .add(hook::Column::Scope.eq(kind))
        .add(match org {
            Some(id) => hook::Column::OrganizationId.eq(id),
            None => hook::Column::OrganizationId.is_null(),
        })
}

pub async fn list<C: ConnectionTrait>(db: &C, scope: Scope) -> Result<Vec<hook::Model>> {
    hook::Entity::find()
        .filter(scope_condition(scope))
        .order_by_desc(hook::Column::Id)
        .all(db)
        .await
        .context("db: list scoped webhooks")
}

pub async fn get<C: ConnectionTrait>(db: &C, scope: Scope, id: i64) -> Result<Option<hook::Model>> {
    hook::Entity::find_by_id(id)
        .filter(scope_condition(scope))
        .one(db)
        .await
        .context("db: find scoped webhook")
}

pub async fn matching(
    db: &DatabaseConnection,
    repo: &repository::Model,
    event: &str,
) -> Result<Vec<hook::Model>> {
    if repo.deleted_at.is_some() {
        return Ok(Vec::new());
    }
    let mut scopes = Condition::any().add(scope_condition(Scope::System));
    if let Some(org_id) = repo.org_id {
        scopes = scopes.add(scope_condition(Scope::Organization(org_id)));
    }
    let mut hooks = hook::Entity::find()
        .filter(scopes)
        .filter(hook::Column::Active.eq(true))
        .all(db)
        .await
        .context("db: read matching scoped webhooks")?;
    hooks.retain(|hook| super::webhook_ops::subscribes_to(&hook.events, event));
    Ok(hooks)
}

pub async fn copy_defaults<C: ConnectionTrait>(db: &C, repo_id: i64) -> Result<()> {
    let now = chrono::Utc::now();
    let defaults = list(db, Scope::Default).await?;
    if !defaults.is_empty() {
        let rows = defaults.into_iter().map(|hook| webhook::ActiveModel {
            repo_id: Set(repo_id),
            url: Set(hook.url),
            content_type: Set(hook.content_type),
            secret: Set(hook.secret),
            active: Set(hook.active),
            events: Set(hook.events),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        });
        webhook::Entity::insert_many(rows)
            .exec(db)
            .await
            .context("db: copy default webhooks")?;
    }
    Ok(())
}

pub async fn deliveries(db: &DatabaseConnection, hook_id: i64) -> Result<Vec<delivery::Model>> {
    delivery::Entity::find()
        .filter(delivery::Column::WebhookId.eq(hook_id))
        .order_by_desc(delivery::Column::Id)
        .limit(50)
        .all(db)
        .await
        .context("db: list scoped webhook deliveries")
}
