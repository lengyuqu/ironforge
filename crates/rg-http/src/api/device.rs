//! OAuth device authorization for the first-party ifg client (RFC 8628).
//! One bounded store per router. Restarting cancels pending grants. Only the
//! device can redeem a grant, and no PAT exists until a successful exchange.
use crate::{error::AppError, AppState};
use axum::{
    extract::{Form, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TTL: u64 = 600;
const INTERVAL: u64 = 5;
const MAX_GRANTS: usize = 4096;
const SCOPE: &str = "repo user";

#[derive(Default, Clone)]
pub struct Grants(Arc<Mutex<HashMap<String, Grant>>>);

struct Grant {
    code: String,
    expires: Instant,
    next: Instant,
    interval: u64,
    decision: Decision,
}

enum Decision {
    Pending,
    Denied,
    Approved(rg_core::auth::jwt::Claims),
}

fn reply(status: StatusCode, value: Value) -> Response {
    (
        status,
        [("cache-control", "no-store"), ("pragma", "no-cache")],
        Json(value),
    )
        .into_response()
}

fn error(code: &str) -> Response {
    reply(StatusCode::BAD_REQUEST, json!({"error":code}))
}

#[derive(Deserialize)]
pub struct Start {
    client_id: String,
    scope: Option<String>,
}

#[utoipa::path(post, path="/oauth/device/code", tag="Users",
    request_body(content = Value, content_type = "application/x-www-form-urlencoded"),
    responses((status = 200, description = "ifg device grant", body = Value)))]
pub async fn start(
    State(state): State<AppState>,
    Extension(store): Extension<Grants>,
    Form(req): Form<Start>,
) -> Response {
    if req.client_id != "ifg" {
        return error("invalid_client");
    }
    if req.scope.as_deref().is_some_and(|s| s != SCOPE) {
        return error("invalid_scope");
    }
    let mut grants = store.0.lock().unwrap();
    let now = Instant::now();
    grants.retain(|_, g| g.expires > now);
    if grants.len() >= MAX_GRANTS {
        return AppError::rate_limited("too many pending devices").into_response();
    }
    let mut secret = [0u8; 32];
    rand::rng().fill_bytes(&mut secret);
    let device = hex::encode(secret);
    // 40 bits, exclude ambiguous characters. Only the user code is displayed.
    let code = loop {
        let mut bytes = [0u8; 8];
        rand::rng().fill_bytes(&mut bytes);
        let code: String = bytes
            .iter()
            .map(|b| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"[(b & 31) as usize] as char)
            .collect();
        if !grants.values().any(|g| g.code == code) {
            break code;
        }
    };
    grants.insert(
        device.clone(),
        Grant {
            code: code.clone(),
            expires: now + Duration::from_secs(TTL),
            next: now + Duration::from_secs(INTERVAL),
            interval: INTERVAL,
            decision: Decision::Pending,
        },
    );
    let base = state
        .external_url
        .as_deref()
        .unwrap_or("")
        .trim_end_matches('/');
    reply(
        StatusCode::OK,
        json!({
            "device_code": device, "user_code": format!("{}-{}", &code[..4], &code[4..]),
            "verification_uri": format!("{base}/settings/device"),
            "interval": INTERVAL, "expires_in": TTL
        }),
    )
}

#[derive(Deserialize)]
pub struct Confirmation {
    user_code: String,
    approve: bool,
}

#[utoipa::path(post, path = "/oauth/device/confirm", tag = "Users",request_body(content = Value),
    responses((status = 200, description = "Device authorization decision recorded", body = Value)))]
pub async fn confirm(
    State(state): State<AppState>,
    Extension(store): Extension<Grants>,
    headers: HeaderMap,
    Json(req): Json<Confirmation>,
) -> Result<Json<Value>, AppError> {
    let claims = super::auth::extract_claims(&headers, &state.jwt_secret)
        .filter(|c| c.tid.is_none())
        .ok_or_else(|| AppError::unauthorized("sign in to authorize a device"))?;
    let uid = super::auth::validate_session(&state.db, &claims)
        .await
        .ok_or_else(|| AppError::unauthorized("session expired"))?;
    rg_core::agent::ensure_human(&state.db, uid).await?;
    let code = req.user_code.trim().replace('-', "").to_ascii_uppercase();
    let mut grants = store.0.lock().unwrap();
    let grant = grants
        .values_mut()
        .find(|g| {
            g.code == code && g.expires > Instant::now() && matches!(g.decision, Decision::Pending)
        })
        .ok_or_else(|| AppError::bad_request("invalid, expired or already used device code"))?;
    grant.decision = if req.approve {
        Decision::Approved(claims)
    } else {
        Decision::Denied
    };
    Ok(Json(json!({"approved": req.approve})))
}

#[derive(Deserialize)]
pub struct Exchange {
    client_id: String,
    device_code: String,
    grant_type: String,
}

impl Grants {
    fn redeem(
        &self,
        device: &str,
        now: Instant,
    ) -> Result<rg_core::auth::jwt::Claims, &'static str> {
        let mut grants = self.0.lock().unwrap();
        let grant = grants.get_mut(device).ok_or("expired_token")?;
        if grant.expires <= now {
            grants.remove(device);
            return Err("expired_token");
        }
        let early = now < grant.next;
        if early {
            grant.interval += 5;
        }
        grant.next = now + Duration::from_secs(grant.interval);
        if early {
            return Err("slow_down");
        }
        if matches!(grant.decision, Decision::Pending) {
            return Err("authorization_pending");
        }
        match grants.remove(device).unwrap().decision {
            Decision::Approved(claims) => Ok(claims),
            _ => Err("access_denied"),
        }
    }
}

#[utoipa::path(post, path = "/oauth/token", tag = "Users",
    request_body(content = Value, content_type = "application/x-www-form-urlencoded"),
    responses((status = 200, description = "One-time exchange for a revocable ifg token", body = Value)))]
pub async fn exchange(
    State(state): State<AppState>,
    Extension(store): Extension<Grants>,
    Form(req): Form<Exchange>,
) -> Response {
    if req.client_id != "ifg" {
        return error("invalid_client");
    }
    if req.grant_type != "urn:ietf:params:oauth:grant-type:device_code" {
        return error("unsupported_grant_type");
    }
    let claims = match store.redeem(&req.device_code, Instant::now()) {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let Some(uid) = super::auth::validate_session(&state.db, &claims).await else {
        return error("access_denied");
    };
    if claims.exp <= chrono::Utc::now().timestamp()
        || rg_core::agent::ensure_human(&state.db, uid).await.is_err()
    {
        return error("access_denied");
    }
    let life = chrono::Duration::days(90);
    let body = super::users::CreateTokenRequest {
        name: format!("ifg ({})", chrono::Utc::now().to_rfc3339()),
        scopes: Some(SCOPE.into()),
        expires_at: Some((chrono::Utc::now() + life).to_rfc3339()),
        repos: None,
        refs: None,
    };
    match super::users::mint_token(&state, uid, body, false).await {
        Ok((_, raw)) => reply(
            StatusCode::OK,
            json!({
                "access_token": raw, "token_type": "Bearer",
                "scope": SCOPE, "expires_in": life.num_seconds()
            }),
        ),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn polling_backoff_and_expiry() {
        let store = Grants::default();
        let now = Instant::now();
        store.0.lock().unwrap().insert(
            "test".into(),
            Grant {
                code: String::new(),
                expires: now + Duration::from_secs(TTL),
                next: now,
                interval: INTERVAL,
                decision: Decision::Pending,
            },
        );
        assert_eq!(
            store.redeem("test", now).unwrap_err(),
            "authorization_pending"
        );
        assert_eq!(store.redeem("test", now).unwrap_err(), "slow_down");
        assert_eq!(
            store
                .redeem("test", now + Duration::from_secs(10))
                .unwrap_err(),
            "authorization_pending"
        );
        assert_eq!(
            store
                .redeem("test", now + Duration::from_secs(TTL))
                .unwrap_err(),
            "expired_token"
        );
    }
}
