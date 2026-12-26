//! Webhook service — register, trigger, and deliver webhooks.
//!
//! Webhooks allow external services to be notified when events occur in a
//! repository (push, issues, pull_request, etc.). This service handles:
//! - CRUD for webhook registrations
//! - Event dispatch (find matching webhooks and fire HTTP POST)
//! - Delivery recording (status, response, timing)

use anyhow::{Context, Result};
use chrono::Utc;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use rg_db::entities::webhook;
use rg_db::entities::webhook_delivery;
use rg_db::ops::webhook_ops;

use crate::agent::ActorRef;
use crate::error::{CoreError, CoreResult};

use super::channel::{self, Channel, Format};

// ── API types ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct CreateWebhookRequest {
    pub url: String,
    pub content_type: Option<String>, // legacy json/form or a channel encoder
    pub secret: Option<String>,
    pub active: Option<bool>,
    pub events: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UpdateWebhookRequest {
    pub url: Option<String>,
    pub content_type: Option<String>,
    pub secret: Option<String>,
    pub active: Option<bool>,
    pub events: Option<Vec<String>>,
}

// ── CRUD ──────────────────────────────────────────────────────────────────

fn normalize_events(events: &[String]) -> CoreResult<String> {
    let mut selected = Vec::new();
    for event in events {
        let event = event.trim().to_ascii_lowercase();
        if event != "*"
            && (event.is_empty()
                || event.len() > 64
                || !event
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c)))
        {
            return Err(CoreError::invalid_input("invalid webhook event name"));
        }
        if !selected.contains(&event) {
            selected.push(event);
        }
    }
    if selected.is_empty() {
        return Err(CoreError::invalid_input(
            "select at least one webhook event",
        ));
    }
    if selected.iter().any(|event| event == "*") {
        return Ok("*".to_string());
    }
    Ok(selected.join(","))
}

async fn validate_configuration(
    url: &str,
    format: Format,
    secret: Option<&str>,
    events: &str,
    check_destination: bool,
) -> CoreResult<()> {
    let endpoint = crate::net_guard::webhook_endpoint(url).map_err(CoreError::invalid_input)?;
    let source = channel::validate_options(format.channel, &endpoint, secret, events)?;
    if check_destination {
        crate::net_guard::validate_webhook_url(url)
            .await
            .map_err(|error| CoreError::invalid_input(format!("invalid webhook URL: {error}")))?;
    }
    if let Some(source) = source {
        crate::net_guard::validate_webhook_url(&source)
            .await
            .map_err(|error| {
                CoreError::invalid_input(format!("invalid Packagist repository URL: {error}"))
            })?;
    }
    Ok(())
}

pub(super) struct HookConfig {
    pub url: String,
    pub content_type: String,
    pub secret: Option<String>,
    pub active: bool,
    pub events: String,
}

pub(super) async fn new_configuration(req: &CreateWebhookRequest) -> CoreResult<HookConfig> {
    let events = normalize_events(&req.events)?;
    let stored_format = req.content_type.as_deref().unwrap_or("json");
    let format = Format::parse(stored_format)
        .ok_or_else(|| CoreError::invalid_input("unsupported webhook payload format"))?;
    let secret = req.secret.clone().filter(|secret| !secret.is_empty());
    validate_configuration(&req.url, format, secret.as_deref(), &events, true).await?;
    Ok(HookConfig {
        url: req.url.clone(),
        content_type: stored_format.into(),
        secret,
        active: req.active.unwrap_or(true),
        events,
    })
}

/// Register a new webhook for a repository.
pub async fn create_webhook(
    db: &DatabaseConnection,
    repo_id: i64,
    req: &CreateWebhookRequest,
) -> CoreResult<webhook::Model> {
    let config = new_configuration(req).await?;
    let now = Utc::now();
    let model = webhook::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: sea_orm::Set(repo_id),
        url: sea_orm::Set(config.url),
        content_type: sea_orm::Set(config.content_type),
        secret: sea_orm::Set(config.secret),
        active: sea_orm::Set(config.active),
        events: sea_orm::Set(config.events),
        created_at: sea_orm::Set(now),
        updated_at: sea_orm::Set(now),
    };
    Ok(webhook_ops::create_webhook(db, model).await?)
}

/// List all webhooks for a repository.
pub async fn list_webhooks(
    db: &DatabaseConnection,
    repo_id: i64,
) -> CoreResult<Vec<webhook::Model>> {
    Ok(webhook_ops::list_by_repo(db, repo_id).await?)
}

/// Get a webhook by id.
pub async fn get_webhook(db: &DatabaseConnection, id: i64) -> CoreResult<Option<webhook::Model>> {
    Ok(webhook_ops::find_by_id(db, id).await?)
}

pub(super) async fn updated_configuration(
    existing: &HookConfig,
    req: &UpdateWebhookRequest,
) -> CoreResult<HookConfig> {
    let old_format = Format::stored(&existing.content_type);
    let stored_format = req
        .content_type
        .as_deref()
        .unwrap_or(&existing.content_type);
    let format = match req.content_type {
        Some(_) => Format::parse(stored_format)
            .ok_or_else(|| CoreError::invalid_input("unsupported webhook payload format"))?,
        None => old_format,
    };
    let channel_changed = format.channel != old_format.channel;
    if channel_changed && req.url.is_none() {
        return Err(CoreError::invalid_input(
            "changing the webhook channel requires a target URL",
        ));
    }
    let url = req.url.as_deref().unwrap_or(&existing.url);
    let events = match &req.events {
        Some(events) => normalize_events(events)?,
        None => existing.events.clone(),
    };
    let secret = match &req.secret {
        Some(secret) => Some(secret.clone()).filter(|secret| !secret.is_empty()),
        None if channel_changed => None,
        None => existing.secret.clone(),
    };
    if format.channel == Channel::Matrix && req.url.is_some() && req.secret.is_none() {
        let previous = channel::destination_origin(&existing.url);
        let next = channel::destination_origin(url);
        if previous != next {
            return Err(CoreError::invalid_input(
                "changing the Matrix homeserver requires a new access token",
            ));
        }
    }
    if req.url.is_some()
        || req.content_type.is_some()
        || req.secret.is_some()
        || req.events.is_some()
    {
        validate_configuration(url, format, secret.as_deref(), &events, req.url.is_some()).await?;
    }

    Ok(HookConfig {
        url: url.into(),
        content_type: stored_format.into(),
        secret,
        active: req.active.unwrap_or(existing.active),
        events,
    })
}

/// Update a webhook.
pub async fn update_webhook(
    db: &DatabaseConnection,
    existing: &webhook::Model,
    req: &UpdateWebhookRequest,
) -> CoreResult<webhook::Model> {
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
    let model = webhook::ActiveModel {
        id: sea_orm::Set(existing.id),
        repo_id: sea_orm::Set(existing.repo_id),
        url: sea_orm::Set(config.url),
        content_type: sea_orm::Set(config.content_type),
        secret: sea_orm::Set(config.secret),
        active: sea_orm::Set(config.active),
        events: sea_orm::Set(config.events),
        created_at: sea_orm::Set(existing.created_at),
        updated_at: sea_orm::Set(Utc::now()),
    };
    Ok(webhook_ops::update_webhook(db, model).await?)
}

/// Delete a webhook.
pub async fn delete_webhook(db: &DatabaseConnection, id: i64) -> CoreResult<()> {
    Ok(webhook_ops::delete_webhook_by_id(db, id).await?)
}

// ── Event envelope ────────────────────────────────────────────────────────

/// Version of the [`EventEnvelope`] wrapper. A consumer that sees a higher
/// number must not assume it understands anything beyond `data`.
pub const EVENT_SCHEMA_VERSION: u32 = 1;

/// Header carrying the event kind (`push`, `pull_request.opened`, …).
pub const HEADER_EVENT: &str = "X-IronForge-Event";
/// Header carrying the delivery id, also recorded in `webhook_deliveries`.
pub const HEADER_DELIVERY: &str = "X-IronForge-Delivery";
/// Delivery history uses this event name for manual push samples.
pub const TEST_DELIVERY_EVENT: &str = "webhook.test";

/// The outer shape every repository event is published in: one envelope, the
/// business payload untouched under `data`.
///
/// The envelope is what a consumer subscribes to — it can dispatch on `kind`,
/// deduplicate on `id` (the same id is used for the event log and every webhook
/// delivery of that event), and tell an agent's action from a person's through
/// `actor`. `data` is byte-for-byte what the event carried before the envelope
/// existed, so an existing receiver that reads the fields it knows keeps
/// working: it only has to look one level deeper.
///
/// `actor` is `null` when the event names no account (for example a
/// collaboration declaration, or a payload written before actor ids were
/// carried).
#[derive(Debug, Clone, Serialize)]
pub struct EventEnvelope {
    pub schema: u32,
    pub id: uuid::Uuid,
    pub kind: String,
    pub at: chrono::DateTime<Utc>,
    pub repo_id: i64,
    pub actor: Option<ActorRef>,
    pub data: Value,
}

impl EventEnvelope {
    /// Wrap `data` as a new event of `kind`. The caller builds it once so the
    /// event log, the headers and every delivery share one id and timestamp.
    pub fn new(repo_id: i64, kind: &str, actor: Option<ActorRef>, data: Value) -> Self {
        Self {
            schema: EVENT_SCHEMA_VERSION,
            id: uuid::Uuid::new_v4(),
            kind: kind.to_string(),
            at: Utc::now(),
            repo_id,
            actor,
            data,
        }
    }

    pub fn to_value(self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Does this JSON value already carry an envelope? Readers use it to accept
/// rows written both before and after the envelope existed, and redelivery uses
/// it to avoid wrapping a stored payload twice.
///
/// Accepts any `schema >= 1`, so a future version is still unwrapped rather
/// than mistaken for a legacy payload.
pub fn looks_like_envelope(value: &Value) -> bool {
    value
        .get("schema")
        .and_then(Value::as_u64)
        .is_some_and(|v| v >= 1)
        && value.get("id").and_then(Value::as_str).is_some()
        && value.get("kind").and_then(Value::as_str).is_some()
        && value.get("data").is_some()
}

/// Payload keys that name the account that caused an event, in the order they
/// are tried. Event payloads are assembled by the calling service, so this is
/// the only actor information available without changing every call site.
const ACTOR_ID_KEYS: [&str; 3] = ["actor_id", "author_id", "pushed_by"];

/// Keys under which a payload nests the object it describes, so the account can
/// be read from the object itself (`pull_request.author_id`, `issue.author_id`,
/// …). Tried only when the top level names no account.
const ACTOR_CONTAINERS: [&str; 6] = [
    "actor",
    "pull_request",
    "issue",
    "release",
    "milestone",
    "comment",
];

fn id_in(value: &Value) -> Option<i64> {
    ACTOR_ID_KEYS
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_i64))
}

/// The account id an event names, at the top level or one level down.
fn actor_id(payload: &Value) -> Option<i64> {
    id_in(payload).or_else(|| {
        ACTOR_CONTAINERS
            .iter()
            .find_map(|key| payload.get(*key).and_then(id_in))
    })
}

/// The actor of an event, when its payload names one. Best effort: a lookup
/// failure leaves `actor` null instead of failing the delivery.
async fn event_actor(db: &DatabaseConnection, payload: &Value) -> Option<ActorRef> {
    event_actor_on(db, payload).await
}

/// The actor of an event resolved through `conn` — a transaction included.
///
/// This carries the same rule as [`crate::agent::resolve_actors`] (the `users`
/// row, plus the owner of an agent), expressed over any connection because the
/// event row can be written inside a business transaction (#15, step 1).
/// `resolve_actors` is bound to `&DatabaseConnection` and widening it is outside
/// this task's owned paths; [`event_actor`] delegates here so the service has a
/// single rule.
async fn event_actor_on<C: ConnectionTrait>(conn: &C, payload: &Value) -> Option<ActorRef> {
    let id = actor_id(payload)?;
    match resolve_actor(conn, id).await {
        Ok(actor) => actor,
        Err(error) => {
            tracing::warn!(actor_id = id, %error, "could not resolve a webhook event actor");
            None
        }
    }
}

async fn resolve_actor<C: ConnectionTrait>(conn: &C, id: i64) -> Result<Option<ActorRef>> {
    let Some(user) = rg_db::entities::user::Entity::find_by_id(id)
        .one(conn)
        .await?
    else {
        return Ok(None);
    };
    if !crate::agent::is_agent(&user) {
        return Ok(Some(ActorRef {
            id: user.id,
            username: user.username,
            kind: crate::agent::KIND_HUMAN,
            owner_id: None,
            owner_username: None,
        }));
    }
    let owner_username = match user.owner_user_id {
        Some(owner_id) => rg_db::entities::user::Entity::find_by_id(owner_id)
            .one(conn)
            .await?
            .map(|owner| owner.username),
        None => None,
    };
    Ok(Some(ActorRef {
        id: user.id,
        username: user.username,
        kind: crate::agent::KIND_AGENT,
        owner_id: user.owner_user_id,
        owner_username,
    }))
}

// ── Event dispatch ────────────────────────────────────────────────────────

/// Trigger a webhook event: find matching webhooks and deliver payloads.
///
/// `payload` is the business payload; it is published untouched under the
/// envelope's `data`.
///
/// Two halves, one envelope: the log row and the delivered body keep the same
/// envelope id, exactly as before the split (#15, step 1). The log write stays
/// best effort — a log failure never failed the webhook and still does not.
pub async fn trigger_event(
    db: &DatabaseConnection,
    repo_id: i64,
    event: &str,
    payload: &Value,
) -> Result<()> {
    let actor = event_actor(db, payload).await;
    let envelope = EventEnvelope::new(repo_id, event, actor, payload.clone()).to_value();
    // The id is what lets the delivery half mark the row it is about to hand
    // off (#15, step 7). The legacy path swallows a log failure, so the id is
    // optional: without it the delivery happens but is not recorded as handed
    // off, and the sweep may send it again.
    let event_id = record_envelope(db, repo_id, event, &envelope, false).await;
    deliver_envelope(db, repo_id, event, envelope, event_id).await
}

/// Record an event in the repository's log **through any connection** — a
/// transaction included — and deliver nothing.
///
/// This is the half of [`trigger_event`] that has to happen inside the business
/// transaction (#15, step 1): the issue row and its `issue.opened` event then
/// commit or roll back together, instead of the event being written after the
/// commit where a crash loses it forever.
///
/// Unlike the legacy best-effort log write, an append failure is returned: the
/// caller's transaction must abort rather than commit a business change whose
/// event is missing. The delivery half is [`deliver_event`], called after the
/// commit.
pub async fn record_event_in_txn(
    conn: &DatabaseTransaction,
    repo_id: i64,
    event: &str,
    payload: &Value,
) -> Result<()> {
    rg_db::ops::repo_event_ops::lock_event_stream(conn, repo_id).await?;
    let actor = event_actor_on(conn, payload).await;
    let envelope = EventEnvelope::new(repo_id, event, actor, payload.clone()).to_value();
    append_envelope(conn, repo_id, event, &envelope, false)
        .await
        .map(|_| ())
}

/// Deliver an event whose log row was already written by
/// [`record_event_in_txn`]. Called after the commit.
///
/// Deliberately **does not** append to the log: writing it again would record
/// the event twice and move the subscribers' cursor two steps per event.
///
/// The log row is marked as handed off here too, so the fallback sweep does not
/// send a second copy of every transaction-path event (#15, step 7). The id the
/// transaction inserted is not returned to the caller, and this task must not
/// edit `pull_request` / `issue` / `release`, so the row is identified by the
/// payload it was written with — see [`find_delivery_row`].
pub async fn deliver_event(
    db: &DatabaseConnection,
    repo_id: i64,
    event: &str,
    payload: &Value,
) -> Result<()> {
    let event_id = find_delivery_row(db, repo_id, event, payload).await;
    let actor = event_actor(db, payload).await;
    let envelope = EventEnvelope::new(repo_id, event, actor, payload.clone()).to_value();
    deliver_envelope(db, repo_id, event, envelope, event_id).await
}

/// How far back [`find_delivery_row`] looks for the row a transaction wrote.
///
/// The row is microseconds old when this runs; the bound only keeps the lookup
/// from touching events the sweep has already given up on. It matches the
/// sweep's own look-back so "in the sweep's window" and "findable here" are the
/// same set.
const CLAIM_LOOKBACK: chrono::Duration = chrono::Duration::minutes(15);

/// How many candidate rows [`find_delivery_row`] inspects before giving up.
/// A transaction writes one row per event, so more than a handful of
/// undispatched rows of one type in one repository means something is already
/// wrong and the sweep is the safer owner.
const CLAIM_CANDIDATES: u64 = 20;

/// Identify the log row a transaction wrote for this event.
///
/// The transaction path builds its envelope inside `record_event_in_txn`, which
/// returns only `()`, and its callers are business modules this task must not
/// touch. The row is therefore found by content: same repository, same kind, not
/// yet dispatched, and a stored envelope whose `data` is exactly `payload` — the
/// same value both calls were given. Two *identical* events in flight at once are
/// the only way to pick the wrong one, and picking either is an equivalent
/// delivery: the other stays `NULL`, so the sweep re-sends it rather than losing
/// it.
async fn find_delivery_row(
    db: &DatabaseConnection,
    repo_id: i64,
    event: &str,
    payload: &Value,
) -> Option<i64> {
    let since = Utc::now() - CLAIM_LOOKBACK;
    let rows = match rg_db::ops::repo_event_ops::list_undispatched_of_type(
        db,
        repo_id,
        event,
        since,
        CLAIM_CANDIDATES,
    )
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                repo_id,
                %event,
                %error,
                "could not find the event row to mark as dispatched"
            );
            return None;
        }
    };
    rows.into_iter()
        .find(|row| {
            row.payload
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .is_some_and(|stored| stored.get("data") == Some(payload))
        })
        .map(|row| row.id)
}

/// Append an event to the repository's log **only** — no webhook, no retry job.
///
/// This is the log half of [`trigger_event`], split out (T11) because the agent
/// draft area has to be silent towards people while still being observable to
/// the agent: `wait_repo_events` must see the push, no receiver may be woken by
/// it. Callers that mean "a webhook event the log also records" keep using
/// [`trigger_event`]; callers that mean "record this, deliver nothing" use this
/// or [`trigger_event_quietly`].
///
/// The envelope is the same one the delivered event would carry, so a reader
/// cannot tell a quiet event from a delivered one by shape — only by the absence
/// of `webhook_deliveries` rows.
///
/// The row is written **already marked as handled** (#15, step 7): silence here
/// is a decision, not a missed delivery, so the fallback sweep must never pick
/// it up. That is also why this is not simply "append with `NULL`".
pub async fn record_event(
    db: &DatabaseConnection,
    repo_id: i64,
    event: &str,
    payload: &Value,
) -> Result<()> {
    let actor = event_actor(db, payload).await;
    let envelope = EventEnvelope::new(repo_id, event, actor, payload.clone()).to_value();
    record_envelope(db, repo_id, event, &envelope, true).await;
    Ok(())
}

/// Trigger an event that is deliberately **not** delivered to any webhook.
///
/// Identical to [`record_event`] in effect; the separate name is the point. A
/// delivery channel added to [`trigger_event`] later must be considered here
/// explicitly, where a `deliver: false` flag threaded through one function would
/// make it easy to switch off a channel that the quiet path never chose to
/// suppress (and, worse, to leave a new channel on for events that were meant to
/// be silent). Read this as "this event *would* have been delivered, and the
/// suppression is intentional".
pub async fn trigger_event_quietly(
    db: &DatabaseConnection,
    repo_id: i64,
    event: &str,
    payload: &Value,
) -> Result<()> {
    tracing::debug!(
        repo_id,
        event,
        "webhook event recorded without delivery (draft namespace)"
    );
    record_event(db, repo_id, event, payload).await
}

/// Record one already-built envelope in the repository's event log, best
/// effort: it never blocks or fails the caller, as it never did before.
///
/// Returns the new event id when the row was written. `dispatched` says whether
/// the row is already settled — see [`append_envelope`].
async fn record_envelope(
    conn: &DatabaseConnection,
    repo_id: i64,
    event: &str,
    envelope: &Value,
    dispatched: bool,
) -> Option<i64> {
    let result: Result<i64> = async {
        let txn = conn.begin().await?;
        rg_db::ops::repo_event_ops::lock_event_stream(&txn, repo_id).await?;
        let id = append_envelope(&txn, repo_id, event, envelope, dispatched).await?;
        txn.commit().await?;
        Ok(id)
    }
    .await;
    match result {
        Ok(id) => Some(id),
        Err(error) => {
            tracing::warn!(repo_id, %event, %error, "failed to record a repository event");
            None
        }
    }
}

/// Append one already-built envelope to the log through `conn`, replacing an
/// oversized body with a stub that says so. Errors are returned: a caller inside
/// a transaction wants them, the legacy best-effort path swallows them.
///
/// `dispatched` writes the row as already handled instead of `NULL`: set it when
/// nobody owes the event a delivery (the quiet path), leave it `false` when the
/// caller is about to call [`deliver_envelope`] with the returned id. A row left
/// `NULL` by a caller that never delivers is exactly what the sweep picks up.
async fn append_envelope<C: ConnectionTrait>(
    conn: &C,
    repo_id: i64,
    event: &str,
    envelope: &Value,
    dispatched: bool,
) -> Result<i64> {
    let text = serde_json::to_string(envelope).unwrap_or_default();
    let stored = if text.len() <= MAX_EVENT_PAYLOAD_BYTES {
        text
    } else {
        serde_json::json!({ "truncated": true, "original_bytes": text.len() }).to_string()
    };
    let event: String = event.chars().take(64).collect();
    let dispatched_at = dispatched.then(Utc::now);
    rg_db::ops::repo_event_ops::append_handled(conn, repo_id, &event, Some(&stored), dispatched_at)
        .await
        .map_err(Into::into)
}

/// Deliver one already-built envelope to every active hook of the repository.
///
/// Never touches the event log content: the row was written by the caller (the
/// log half of [`trigger_event`], or [`record_event_in_txn`] before the commit).
/// Keeping the two apart is what lets the log write happen inside a transaction
/// while the delivery stays outside it — and what keeps the log row and the
/// delivered body sharing one envelope.
///
/// `event_id` is that row, marked as handed off **before** the first `spawn`
/// (#15, step 7). Spawn is fire-and-forget, so there is no callback to mark on
/// completion; marking first means a crash in the microseconds between the mark
/// and the spawn is a missed delivery the sweep cannot see, while marking after
/// would re-send every event whose delivery succeeded but whose mark did not.
/// The narrower window wins, and "handed off" is what the mark means — success
/// and failure stay in `webhook_deliveries`.
pub(crate) async fn deliver_envelope(
    db: &DatabaseConnection,
    repo_id: i64,
    event: &str,
    envelope: Value,
    event_id: Option<i64>,
) -> Result<()> {
    let body = serde_json::to_string(&envelope).unwrap_or_default();

    let hooks = webhook_ops::list_active_by_repo_and_event(db, repo_id, event).await?;
    let scoped = match rg_db::ops::repo_ops::find_by_id(db, repo_id).await? {
        Some(repo) => rg_db::ops::scoped_webhook_ops::matching(db, &repo, event).await?,
        None => Vec::new(),
    };

    if let Some(event_id) = event_id {
        // Best effort: a failure here leaves the row `NULL`, so the sweep may
        // send a second copy. Delivering is the more important half, so this
        // must not abort it.
        if let Err(error) = rg_db::ops::repo_event_ops::mark_dispatched(db, event_id).await {
            tracing::warn!(event_id, %error, "could not mark an event as dispatched");
        }
    }

    for hook in hooks {
        spawn_delivery(db.clone(), hook, event.to_string(), body.clone());
    }
    for hook in scoped {
        super::scopes::spawn_delivery(db.clone(), hook, repo_id, event.to_string(), body.clone());
    }
    Ok(())
}

fn spawn_delivery(db: DatabaseConnection, hook: webhook::Model, event: String, body: String) {
    tokio::spawn(async move {
        if let Err(error) = record_attempt(&db, &hook, &event, &body, true).await {
            tracing::error!(webhook_id = hook.id, %error, "failed to record webhook delivery");
        }
    });
}

/// Queue a durable retry (QUEUE-001): the background worker redelivers with
/// backoff and records every attempt. Used for transport failures and for
/// receiver statuses that ask for another attempt.
async fn enqueue_retry(db: &DatabaseConnection, hook_id: i64, event: &str, body: &str) {
    enqueue_retry_payload(
        db,
        serde_json::json!({
            "webhook_id": hook_id,
            "event": event,
            "payload": body,
        }),
    )
    .await;
}

pub(super) async fn enqueue_retry_payload(db: &DatabaseConnection, retry_payload: Value) {
    let queue = crate::background_jobs::BackgroundJobQueue::new(db.clone());
    if let Err(retry_err) = queue
        .enqueue(crate::background_jobs::TASK_WEBHOOK_DELIVER, &retry_payload)
        .await
    {
        tracing::error!(
            error = %retry_err,
            "failed to enqueue webhook delivery retry"
        );
    }
}

/// Does a receiver status ask for another attempt?
///
/// 429 and 5xx are transient by definition. 2xx–4xx are a final answer: a 4xx
/// means the receiver rejected this payload, and sending it again unchanged
/// cannot change that.
fn retryable_status(status: i32) -> bool {
    status == 429 || (500..=599).contains(&status)
}

/// Largest payload kept in the event log. A bigger one is replaced by a stub
/// saying so, so the log stays small and a reader knows to fetch the object.
const MAX_EVENT_PAYLOAD_BYTES: usize = 16 * 1024;

/// Shared HTTP client for webhook deliveries.
///
/// - Redirects are **not** followed: a validated public endpoint must not be
///   able to bounce the POST to an internal target via 3xx (which would
///   bypass the SSRF guard). Receivers that answer 3xx are recorded as such.
/// - The DNS resolver gives the connector the same vetted addresses.
/// - System HTTP proxies cannot bypass the destination policy.
static HTTP_CLIENT: std::sync::LazyLock<Option<reqwest::Client>> = std::sync::LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .connect_timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(std::sync::Arc::new(crate::net_guard::WebhookResolver))
        .no_proxy()
        .build()
        .ok()
});

pub(super) struct DeliveryTarget<'a> {
    pub source_repo_id: i64,
    pub url: &'a str,
    pub content_type: &'a str,
    pub secret: Option<&'a str>,
}

async fn deliver(
    db: &DatabaseConnection,
    target: DeliveryTarget<'_>,
    payload: &str,
    event: &str,
    delivery_id: &str,
) -> Result<(i32, Option<String>)> {
    let test = event == TEST_DELIVERY_EVENT;
    let event = if test { "push" } else { event };
    let format = Format::stored(target.content_type);
    let endpoint = crate::net_guard::webhook_endpoint(target.url).map_err(anyhow::Error::msg)?;
    let repository = if format.channel == Channel::Ironforge {
        None
    } else {
        crate::repo::service::repo_owner_and_name_by_id(db, target.source_repo_id)
            .await
            .context("could not resolve webhook repository")?
            .map(|(owner, repo)| format!("{owner}/{repo}"))
    };
    let request = channel::prepare_delivery(
        format,
        endpoint,
        target.secret,
        payload,
        event,
        delivery_id,
        repository.as_deref(),
    )?;
    let client = HTTP_CLIENT
        .as_ref()
        .context("failed to initialise webhook HTTP client")?;
    let mut builder = client
        .request(request.method, request.url)
        .header(HEADER_EVENT, event)
        .header(HEADER_DELIVERY, delivery_id)
        .header("Content-Type", format.mime());
    if test {
        builder = builder.header("X-IronForge-Test", "true");
    }

    let compatibility = match format.channel {
        Channel::Gitea => Some(("X-Gitea-Event", "X-Gitea-Delivery", "X-Gitea-Signature")),
        Channel::Gogs => Some(("X-Gogs-Event", "X-Gogs-Delivery", "X-Gogs-Signature")),
        _ => None,
    };
    if let (Some((event_header, delivery_header, _)), Some(kind)) =
        (compatibility, &request.compatibility_event)
    {
        builder = builder
            .header(event_header, kind)
            .header(delivery_header, delivery_id);
        if format.channel == Channel::Gitea {
            builder = builder.header("X-Gitea-Event-Type", kind);
        }
    }
    if let Some(token) = request.bearer {
        builder = builder.bearer_auth(token);
    }
    if matches!(
        format.channel,
        Channel::Ironforge | Channel::Gitea | Channel::Gogs
    ) {
        if let Some(secret) = target.secret {
            use hmac::{Hmac, KeyInit, Mac};
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())
                .context("HMAC init failed")?;
            mac.update(request.body.as_bytes());
            let digest = hex::encode(mac.finalize().into_bytes());
            builder = builder.header("X-Hub-Signature-256", format!("sha256={digest}"));
            if let Some((_, _, signature_header)) = compatibility {
                builder = builder.header(signature_header, digest);
            }
        }
    }
    let response = builder
        .body(request.body)
        .send()
        .await
        // Provider credentials commonly appear in the URL. Delivery details
        // and logs must never repeat them, even on a transport failure.
        .map_err(reqwest::Error::without_url)
        .context("webhook request failed")?;
    let status = i32::from(response.status().as_u16());
    let problem = if (200..300).contains(&status) {
        channel::receipt_error(format.channel, response).await
    } else if retryable_status(status) {
        Some(format!("retryable receiver status {status}"))
    } else {
        Some(format!("receiver returned HTTP {status}"))
    };
    Ok((status, problem))
}

/// Record one attempt. The retained payload is the source event so retries can
/// rebuild provider messages with fresh signatures and the same event identity.
async fn record_attempt(
    db: &DatabaseConnection,
    hook: &webhook::Model,
    event: &str,
    body: &str,
    queue_retry: bool,
) -> Result<(webhook_delivery::Model, bool)> {
    let attempt = send_attempt(
        db,
        DeliveryTarget {
            source_repo_id: hook.repo_id,
            url: &hook.url,
            content_type: &hook.content_type,
            secret: hook.secret.as_deref(),
        },
        event,
        body,
    )
    .await;
    let should_retry = attempt.should_retry;
    if queue_retry && should_retry {
        enqueue_retry(db, hook.id, event, body).await;
    }
    let delivery = webhook_delivery::ActiveModel {
        id: sea_orm::NotSet,
        webhook_id: sea_orm::Set(hook.id),
        event: sea_orm::Set(event.to_string()),
        delivery_id: sea_orm::Set(attempt.id),
        response_status: sea_orm::Set(attempt.status),
        request_payload: sea_orm::Set(Some(body.to_string())),
        response_body: sea_orm::Set(attempt.response),
        duration_ms: sea_orm::Set(Some(attempt.duration_ms)),
        created_at: sea_orm::Set(Utc::now()),
    };
    let delivery = webhook_ops::create_delivery(db, delivery).await?;
    Ok((delivery, should_retry))
}

pub(super) struct Attempt {
    pub id: String,
    pub status: Option<i32>,
    pub response: Option<String>,
    pub duration_ms: i64,
    pub should_retry: bool,
}

pub(super) async fn send_attempt(
    db: &DatabaseConnection,
    target: DeliveryTarget<'_>,
    event: &str,
    body: &str,
) -> Attempt {
    let delivery_id = uuid::Uuid::new_v4().to_string();
    let start = std::time::Instant::now();
    let (status, response, should_retry) =
        match deliver(db, target, body, event, &delivery_id).await {
            Ok((status, problem)) => (Some(status), problem, retryable_status(status)),
            Err(error) => {
                tracing::warn!(event, %error, "webhook delivery failed");
                (None, Some(format!("delivery error: {error}")), true)
            }
        };
    Attempt {
        id: delivery_id,
        status,
        response,
        duration_ms: start.elapsed().as_millis() as i64,
        should_retry,
    }
}

/// Run a durable retry for the selected hook. Disabling or deleting the hook
/// stops queued attempts. Transport errors, HTTP 429 and 5xx remain retryable.
pub async fn deliver_retry_job(db: &DatabaseConnection, payload: &Value) -> Result<()> {
    if let Some(id) = payload["scoped_webhook_id"].as_i64() {
        return super::scopes::deliver_retry(db, id, payload).await;
    }
    let webhook_id = payload["webhook_id"]
        .as_i64()
        .context("webhook retry payload is missing webhook_id")?;
    let event = payload["event"]
        .as_str()
        .context("webhook retry payload is missing event")?;
    let body = payload["payload"]
        .as_str()
        .context("webhook retry payload is missing payload")?;
    let Some(hook) = webhook_ops::find_by_id(db, webhook_id)
        .await?
        .filter(|hook| hook.active)
    else {
        tracing::info!(
            webhook_id,
            "webhook inactive or deleted; dropping queued retry"
        );
        return Ok(());
    };
    let (_, should_retry) = record_attempt(db, &hook, event, body, false).await?;
    if should_retry {
        anyhow::bail!("webhook delivery needs another attempt");
    }
    Ok(())
}

/// Deliver one synthetic push to the selected hook. The sample is stored in
/// delivery history and never added to the repository event stream.
pub async fn test_delivery(
    db: &DatabaseConnection,
    hook: &webhook::Model,
    default_branch: &str,
) -> CoreResult<webhook_delivery::Model> {
    if !hook.active {
        return Err(CoreError::invalid_input(
            "enable this webhook before sending a test",
        ));
    }
    const EMPTY_OID: &str = "0000000000000000000000000000000000000000";
    let payload = EventEnvelope::new(
        hook.repo_id,
        "push",
        None,
        serde_json::json!({
            "test": true,
            "title": "Webhook test",
            "ref": format!("refs/heads/{default_branch}"),
            "before": EMPTY_OID,
            "after": EMPTY_OID,
            "commits": [],
            "total_commits": 0
        }),
    )
    .to_value()
    .to_string();
    let (delivery, _) = record_attempt(db, hook, TEST_DELIVERY_EVENT, &payload, false).await?;
    Ok(delivery)
}

/// List recent deliveries for a webhook.
pub async fn list_deliveries(
    db: &DatabaseConnection,
    webhook_id: i64,
) -> CoreResult<Vec<webhook_delivery::Model>> {
    Ok(webhook_ops::list_deliveries_by_webhook(db, webhook_id).await?)
}

/// Get a delivery by id.
pub async fn get_delivery(
    db: &DatabaseConnection,
    id: i64,
) -> CoreResult<Option<webhook_delivery::Model>> {
    Ok(webhook_ops::find_delivery_by_id(db, id).await?)
}

/// Redeliver to the original hook using its current configuration. This
/// retains the original event ID without appending a new repository event or
/// triggering other subscribers.
pub async fn redeliver(db: &DatabaseConnection, delivery_id: i64) -> CoreResult<()> {
    let delivery = webhook_ops::find_delivery_by_id(db, delivery_id)
        .await?
        .ok_or_else(|| CoreError::not_found("delivery not found"))?;
    if delivery.event == TEST_DELIVERY_EVENT {
        return Err(CoreError::invalid_input(
            "use the test delivery action to send a new sample",
        ));
    }
    let hook = webhook_ops::find_by_id(db, delivery.webhook_id)
        .await?
        .ok_or_else(|| CoreError::not_found("webhook not found"))?;
    if !hook.active {
        return Err(CoreError::invalid_input(
            "enable this webhook before resending",
        ));
    }
    let payload = delivery
        .request_payload
        .as_deref()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .ok_or_else(|| CoreError::invalid_input("delivery has no retained event payload"))?;
    let envelope = if looks_like_envelope(&payload) {
        payload
    } else {
        let actor = event_actor(db, &payload).await;
        EventEnvelope::new(hook.repo_id, &delivery.event, actor, payload).to_value()
    };
    spawn_delivery(db.clone(), hook, delivery.event, envelope.to_string());
    Ok(())
}

// ── Convenience event helpers ───────────────────────────────────────────

// `trigger_release_created` used to live here and recorded the event *after* the
// release insert, which is exactly the crash window #15 is about. The creation
// path now writes the event inside its transaction
// (`release::service::create_release`); the helper had no other caller and was
// removed so the old shape cannot be reintroduced by accident. A caller that
// really needs "record and deliver after the fact" should use `trigger_event`
// explicitly and say why in a comment.

/// Trigger a release.deleted webhook event.
pub async fn trigger_release_deleted(
    db: &DatabaseConnection,
    repo_id: i64,
    release: &Value,
) -> Result<()> {
    let payload = serde_json::json!({
        "event": "release.deleted",
        "release": release,
    });
    trigger_event(db, repo_id, "release.deleted", &payload).await
}

/// Trigger a branch.created webhook event.
pub async fn trigger_branch_created(
    db: &DatabaseConnection,
    repo_id: i64,
    branch: &str,
) -> Result<()> {
    let payload = serde_json::json!({
        "event": "branch.created",
        "ref": branch,
        "ref_type": "branch",
    });
    trigger_event(db, repo_id, "branch.created", &payload).await
}

/// Trigger a branch.deleted webhook event.
pub async fn trigger_branch_deleted(
    db: &DatabaseConnection,
    repo_id: i64,
    branch: &str,
) -> Result<()> {
    let payload = serde_json::json!({
        "event": "branch.deleted",
        "ref": branch,
        "ref_type": "branch",
    });
    trigger_event(db, repo_id, "branch.deleted", &payload).await
}

/// Trigger a tag.created webhook event.
pub async fn trigger_tag_created(db: &DatabaseConnection, repo_id: i64, tag: &str) -> Result<()> {
    let payload = serde_json::json!({
        "event": "tag.created",
        "ref": tag,
        "ref_type": "tag",
    });
    trigger_event(db, repo_id, "tag.created", &payload).await
}

/// Trigger a tag.deleted webhook event.
pub async fn trigger_tag_deleted(db: &DatabaseConnection, repo_id: i64, tag: &str) -> Result<()> {
    let payload = serde_json::json!({
        "event": "tag.deleted",
        "ref": tag,
        "ref_type": "tag",
    });
    trigger_event(db, repo_id, "tag.deleted", &payload).await
}

/// Trigger an issue.opened webhook event.
pub async fn trigger_issue_opened(
    db: &DatabaseConnection,
    repo_id: i64,
    issue: &Value,
) -> Result<()> {
    let payload = serde_json::json!({
        "event": "issue.opened",
        "issue": issue,
    });
    trigger_event(db, repo_id, "issue.opened", &payload).await
}

/// Trigger an issue.closed webhook event.
pub async fn trigger_issue_closed(
    db: &DatabaseConnection,
    repo_id: i64,
    issue: &Value,
) -> Result<()> {
    let payload = serde_json::json!({
        "event": "issue.closed",
        "issue": issue,
    });
    trigger_event(db, repo_id, "issue.closed", &payload).await
}

/// Trigger an issue.comment webhook event.
pub async fn trigger_issue_comment(
    db: &DatabaseConnection,
    repo_id: i64,
    issue: &Value,
    comment: &Value,
) -> Result<()> {
    let payload = serde_json::json!({
        "event": "issue.comment",
        "issue": issue,
        "comment": comment,
    });
    trigger_event(db, repo_id, "issue.comment", &payload).await
}

// `trigger_pr_opened` and `trigger_pr_closed` used to live here. Both wrote the
// event *after* the pull request write, and the closed one was worse: it was
// called *before* `update_pr` wrote the state change, so a failed update still
// announced a close that never happened (#15, step 6). Creation and update now
// write their log rows inside the business transaction
// (`pull_request::service::{create_pr, update_pr}`) and only deliver after the
// commit. The helpers had no other caller and were removed so the old shape
// cannot be reintroduced by accident. A caller that really needs "record and
// deliver after the fact" should use `trigger_event` explicitly and say why in a
// comment.

// `trigger_pr_merged` used to live here and recorded the event *after* the merge
// transaction committed, which is exactly the crash window #15 is about. The
// merge path now writes the event inside that transaction
// (`pull_request::service::update_pr_merged`); the helper had no other caller and
// was removed so the old shape cannot be reintroduced by accident. A caller that
// really needs "record and deliver after the fact" should use `trigger_event`
// explicitly and say why in a comment.

/// Trigger a milestone.closed webhook event.
pub async fn trigger_milestone_closed(
    db: &DatabaseConnection,
    repo_id: i64,
    milestone: &Value,
) -> Result<()> {
    let payload = serde_json::json!({
        "event": "milestone.closed",
        "milestone": milestone,
    });
    trigger_event(db, repo_id, "milestone.closed", &payload).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A payload is only treated as an envelope when every marker is present, so
    /// a business payload is never silently replaced by its `data`.
    #[test]
    fn a_legacy_payload_is_not_mistaken_for_an_envelope() {
        assert!(!looks_like_envelope(&serde_json::json!({
            "ref": "refs/heads/main",
            "after": "abc",
        })));
        // A business payload that happens to use one of the key names is still
        // not an envelope.
        assert!(!looks_like_envelope(&serde_json::json!({ "kind": "push" })));
        // Every marker is required: a payload missing `data` is not an envelope.
        assert!(!looks_like_envelope(&serde_json::json!({
            "schema": 1,
            "id": "x",
            "kind": "push",
        })));

        let envelope =
            EventEnvelope::new(7, "push", None, serde_json::json!({ "after": "abc" })).to_value();
        assert!(looks_like_envelope(&envelope));
        assert_eq!(envelope["schema"], EVENT_SCHEMA_VERSION);

        // A future schema version is still recognised, so a reader unwraps it
        // instead of treating it as a legacy payload.
        let mut future = envelope;
        future["schema"] = serde_json::json!(99);
        assert!(looks_like_envelope(&future));
    }

    #[test]
    fn only_a_receiver_asking_for_another_attempt_is_retried() {
        for transient in [429, 500, 502, 503, 599] {
            assert!(retryable_status(transient), "{transient}");
        }
        for final_answer in [200, 201, 204, 301, 400, 401, 403, 404, 409, 422] {
            assert!(!retryable_status(final_answer), "{final_answer}");
        }
    }

    #[test]
    fn an_actor_is_found_at_the_top_level_and_one_level_down() {
        // push: the pushing account sits at the top level.
        assert_eq!(
            actor_id(&serde_json::json!({ "pushed_by": 4, "after": "abc" })),
            Some(4)
        );
        // pull_request / issue / release nest the object they describe.
        assert_eq!(
            actor_id(&serde_json::json!({
                "event": "pull_request.opened",
                "pull_request": { "number": 1, "author_id": 5 },
            })),
            Some(5)
        );
        // No account named: null rather than a fabricated actor.
        assert_eq!(
            actor_id(&serde_json::json!({ "event": "tag.created", "ref": "v1" })),
            None
        );
    }
}
