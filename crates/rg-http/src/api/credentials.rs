//! `GET /api/v1/users/me/credential` — metadata of the credential that made
//! the request.
//!
//! This is a self-introspection route: it is reachable with any valid personal
//! access token, including a repository-scoped token that cannot reach
//! `/users/me`, and it only ever describes the credential the caller already
//! presented. It never lists tokens and never accepts a token id from the
//! caller. An expired token is answered with `state: "expired"` so clients can
//! tell "expired" from "rejected" without widening any existing route's
//! permissions.

use axum::{
    extract::State,
    http::{header, HeaderMap},
    response::IntoResponse,
    Json,
};
use serde::Serialize;
use utoipa::ToSchema;

use crate::error::AppError;
use crate::AppState;

#[derive(Debug, Serialize, ToSchema)]
pub struct CredentialInfo {
    /// `personal_access_token` or `session`
    pub kind: String,
    /// `active` or `expired` (only a personal access token can be `expired`)
    pub state: String,
    pub user_id: i64,
    pub username: String,
    /// Present for `personal_access_token`, absent for a login session.
    pub token: Option<CredentialTokenInfo>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CredentialTokenInfo {
    pub id: i64,
    pub name: String,
    pub scopes: Vec<String>,
    /// `null` means no repository limit.
    pub repos: Option<Vec<String>>,
    /// `null` means no branch limit.
    pub refs: Option<Vec<String>>,
    /// `null` means the token does not expire.
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn split_scopes(scopes: &str) -> Vec<String> {
    scopes
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(str::to_string)
        .collect()
}

fn token_info(token: &rg_db::entities::access_token::Model) -> CredentialTokenInfo {
    CredentialTokenInfo {
        id: token.id,
        name: token.name.clone(),
        scopes: split_scopes(&token.scopes),
        repos: token
            .repo_allowlist
            .as_deref()
            .map(rg_core::auth::pat_scope::parse_repo_allowlist),
        refs: token
            .ref_allowlist
            .as_deref()
            .map(rg_core::auth::pat_scope::parse_ref_allowlist),
        expires_at: token.expires_at,
        created_at: token.created_at,
        last_used_at: token.last_used_at,
    }
}

fn sha256_hex(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

fn raw_bearer(headers: &HeaderMap) -> Option<&str> {
    let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    auth.strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("token "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

async fn session_info(
    state: &AppState,
    claims: &rg_core::auth::jwt::Claims,
) -> Result<CredentialInfo, AppError> {
    let Some(user_id) = super::auth::validate_session(&state.db, claims).await else {
        return Err(AppError::unauthorized("session expired or revoked"));
    };
    let user = rg_db::ops::user_ops::find_by_id(&state.db, user_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::unauthorized("account not found"))?;
    Ok(CredentialInfo {
        kind: "session".into(),
        state: "active".into(),
        user_id: user.id,
        username: user.username,
        token: None,
    })
}

#[utoipa::path(
    get,
    path = "/users/me/credential",
    tag = "Users",
    responses(
        (status = 200, description = "Metadata of the presented credential", body = CredentialInfo),
        (status = 401, description = "Credential rejected", body = serde_json::Value),
    )
)]
pub async fn credential(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let now = chrono::Utc::now();

    // A live session (ordinary login or a PAT already swapped for a JWT by
    // the PAT middleware) is read from the validated claims.
    if let Some(claims) = super::auth::extract_claims(&headers, &state.jwt_secret) {
        if let Some(token_id) = claims.tid {
            let result = async {
                let token = rg_db::ops::token_ops::find_by_id(&state.db, token_id)
                    .await
                    .map_err(AppError::from)?
                    .filter(|token| token.user_id.to_string() == claims.sub)
                    .ok_or_else(|| AppError::unauthorized("access token is no longer valid"))?;
                let user = rg_db::ops::user_ops::find_by_id(&state.db, token.user_id)
                    .await
                    .map_err(AppError::from)?
                    .filter(|user| user.is_active)
                    .ok_or_else(|| AppError::unauthorized("account is not active"))?;
                let expired = token.expires_at.is_some_and(|expires| expires <= now);
                Ok::<_, AppError>(CredentialInfo {
                    kind: "personal_access_token".into(),
                    state: if expired { "expired" } else { "active" }.into(),
                    user_id: user.id,
                    username: user.username,
                    token: Some(token_info(&token)),
                })
            }
            .await;
            return match result {
                Ok(info) => Json(info).into_response(),
                Err(error) => error.into_response(),
            };
        }
        return match session_info(&state, &claims).await {
            Ok(info) => Json(info).into_response(),
            Err(error) => error.into_response(),
        };
    }

    // The PAT middleware does not translate an expired (or unknown) token, so
    // the raw bearer value is still present here. Look it up by hash to report
    // `expired` honestly; an unknown hash gets the usual 401.
    let Some(raw) = raw_bearer(&headers) else {
        return AppError::unauthorized("authentication required").into_response();
    };
    if raw.contains('.') {
        // A syntactically JWT-shaped token that did not validate.
        return AppError::unauthorized("missing or invalid token").into_response();
    }
    let hash = sha256_hex(raw);
    let token = match rg_db::ops::token_ops::find_by_hash(&state.db, &hash).await {
        Ok(Some(token)) => token,
        Ok(None) => {
            return AppError::unauthorized("missing or invalid token").into_response();
        }
        Err(error) => return AppError::from(error).into_response(),
    };
    let user = match rg_db::ops::user_ops::find_by_id(&state.db, token.user_id).await {
        Ok(Some(user)) if user.is_active => user,
        Ok(_) => {
            return AppError::unauthorized("account is not active").into_response();
        }
        Err(error) => return AppError::from(error).into_response(),
    };
    let expired = token.expires_at.is_some_and(|expires| expires <= now);
    if !expired {
        // A live token reaching this branch means no PAT translation happened
        // (for example a route wiring change): refusing is the safe answer.
        return AppError::unauthorized("credential was not accepted").into_response();
    }
    Json(CredentialInfo {
        kind: "personal_access_token".into(),
        state: "expired".into(),
        user_id: user.id,
        username: user.username,
        token: Some(token_info(&token)),
    })
    .into_response()
}
