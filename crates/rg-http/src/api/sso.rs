//! SSO (Single Sign-On) API endpoints.
//!
//! Endpoints:
//!   GET  /auth/sso/providers                — List enabled SSO providers
//!   GET  /auth/sso/{slug}                    — Redirect to provider's auth page
//!   GET  /auth/sso/{slug}/callback           — OAuth2/OIDC callback
//!   POST /auth/sso/{slug}/refresh            — Refresh OAuth2 access token
//!   DELETE /auth/sso/{slug}/unlink           — Unlink OAuth account

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue},
    response::{IntoResponse, Redirect},
    Json,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, TransactionTrait};
use serde::{Deserialize, Serialize};
use tracing;
use utoipa::ToSchema;

use crate::error::AppError;
use crate::AppState;

// ── Cookie helpers ───────────────────────────────────────────────

/// Cookie names for secure OAuth2 flow.
const SSO_STATE_COOKIE: &str = "ironforge_sso_state";
const SSO_VERIFIER_COOKIE: &str = "ironforge_sso_code_verifier";

fn append_set_cookie(response: &mut axum::response::Response, cookie: String) {
    if let Ok(header_value) = HeaderValue::from_str(&cookie) {
        response
            .headers_mut()
            .append(header::SET_COOKIE, header_value);
    } else {
        tracing::warn!("Failed to parse Set-Cookie header value");
    }
}

/// Set a short-lived signed cookie for CSRF/PKCE state.
///
/// When `is_https` is true, the `Secure` flag is added so the cookie is only
/// transmitted over HTTPS — matching the behavior of `build_auth_cookie`.
fn set_state_cookie(
    response: &mut axum::response::Response,
    name: &str,
    value: &str,
    jwt_secret: &str,
    is_https: bool,
) {
    // Sign the value with HMAC for integrity
    let signature = sign_cookie_value(value, jwt_secret);
    let cookie_value = format!("{}:{}", value, signature);

    // Max-Age: 600 seconds (10 min) — matches typical OAuth2 code expiry
    let mut cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600",
        name, cookie_value
    );
    if is_https {
        cookie.push_str("; Secure");
    }
    append_set_cookie(response, cookie);
}

fn clear_state_cookie(response: &mut axum::response::Response, name: &str, is_https: bool) {
    let mut cookie = format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0", name);
    if is_https {
        cookie.push_str("; Secure");
    }
    append_set_cookie(response, cookie);
}

fn build_auth_cookie(token: &str, is_https: bool) -> String {
    let mut cookie = format!(
        "{}={}; HttpOnly; Path=/; SameSite=Strict; Max-Age=604800",
        crate::api::auth::AUTH_COOKIE_NAME,
        token
    );
    if is_https {
        cookie.push_str("; Secure");
    }
    cookie
}

fn build_clear_auth_cookie(is_https: bool) -> String {
    format!(
        "{}=; HttpOnly; Path=/; SameSite=Strict; Max-Age=0{}",
        crate::api::auth::AUTH_COOKIE_NAME,
        if is_https { "; Secure" } else { "" }
    )
}

fn is_https_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "https")
        .unwrap_or(false)
}

fn encode_query_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Verify and extract a signed cookie value. Returns None if missing or invalid.
fn verify_state_cookie(headers: &HeaderMap, name: &str, jwt_secret: &str) -> Option<String> {
    let cookie_header = headers.get("cookie")?.to_str().ok()?;
    let prefix = format!("{}=", name);

    for part in cookie_header.split(';') {
        let trimmed = part.trim();
        if let Some(value) = trimmed.strip_prefix(&prefix) {
            // Split value:signature
            if let Some((val, sig)) = value.rsplit_once(':') {
                if verify_cookie_signature(val, sig, jwt_secret) {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Sign a cookie value with HMAC-SHA256 keyed by the JWT secret.
///
/// HMAC — not a bare `SHA256(secret ‖ ":" ‖ value)`. A plain
/// Merkle–Damgård hash of `secret ‖ message` is the textbook
/// length-extension setup: anyone who observes one valid `(value, sig)` pair
/// can compute a valid signature for `value ‖ padding ‖ suffix` without
/// knowing the secret. HMAC is the construction that closes this.
fn sign_cookie_value(value: &str, secret: &str) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(value.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Verify a cookie signature in constant time.
///
/// `Mac::verify_slice` compares the full tag without short-circuiting on the
/// first differing byte, so repeated invalid attempts cannot be used as a
/// timing oracle to recover the expected signature prefix.
fn verify_cookie_signature(value: &str, sig: &str, secret: &str) -> bool {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

    let Ok(expected) = hex::decode(sig) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(value.as_bytes());
    mac.verify_slice(&expected).is_ok()
}

// ── Extract base URL ─────────────────────────────────────────────

fn get_base_url(headers: &HeaderMap) -> String {
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:8080");
    let scheme = if host.contains(":443") || host.contains(":8443") {
        "https"
    } else {
        "http"
    };
    format!("{}://{}", scheme, host)
}

fn get_api_base_url(state: &AppState, headers: &HeaderMap) -> String {
    let base = state
        .external_url
        .as_ref()
        .map(|url| url.trim_end_matches('/').to_string())
        .unwrap_or_else(|| get_base_url(headers));
    format!("{}/api/v1", base.trim_end_matches('/'))
}

// ── Types ────────────────────────────────────────────────────────

#[derive(Debug, Serialize, ToSchema)]
pub struct SsoProviderInfo {
    slug: String,
    name: String,
    provider_type: String,
    icon_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SsoCallbackQuery {
    code: String,
    state: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LoginResponse {
    token: String,
    user_id: i64,
    username: String,
    mfa_required: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RefreshRequest {
    refresh_token: Option<String>,
}

// ── List providers ───────────────────────────────────────────────

/// GET /auth/sso/providers
#[utoipa::path(
    get,
    path = "/auth/sso/providers",
    tag = "SSO",
    responses(
        (status = 200, description = "List of enabled SSO providers", body = Vec<SsoProviderInfo>),
        (status = 500, description = "Internal server error"),
    ),
)]
pub async fn list_providers(
    State(state): State<AppState>,
) -> Result<Json<Vec<SsoProviderInfo>>, AppError> {
    let providers = rg_db::ops::sso_provider_ops::list_enabled(&state.db)
        .await
        .map_err(|e| {
            tracing::error!("DB error: {}", e);
            AppError::internal("database error")
        })?;

    let infos: Vec<SsoProviderInfo> = providers
        .into_iter()
        .map(|p| SsoProviderInfo {
            slug: p.slug,
            name: p.name,
            provider_type: p.provider_type,
            icon_url: p.icon_url,
        })
        .collect();

    Ok(Json(infos))
}

// ── Authorize (redirect to provider) ─────────────────────────────

/// GET /auth/sso/{slug}
#[utoipa::path(
    get,
    path = "/auth/sso/{slug}",
    tag = "SSO",
    params(
        ("slug" = String, Path, description = "SSO provider slug"),
    ),
    responses(
        (status = 302, description = "Redirect to provider authorization page"),
        (status = 403, description = "SSO provider is disabled"),
        (status = 404, description = "SSO provider not found"),
    ),
)]
pub async fn authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let provider = rg_db::ops::sso_provider_ops::find_by_slug(&state.db, &slug)
        .await
        .map_err(|e| {
            tracing::error!("DB error: {}", e);
            AppError::internal("database error")
        })?
        .ok_or_else(|| AppError::not_found(format!("SSO provider '{}' not found", slug)))?;

    if !provider.enabled {
        return Err(AppError::forbidden("SSO provider is disabled"));
    }

    let base_url = get_api_base_url(&state, &headers);
    let redirect_url = format!("{}/auth/sso/{}/callback", base_url, slug);

    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let client_secret = provider
        .client_secret_enc
        .as_ref()
        .map(|s| rg_core::auth::encryption::decrypt(s, &enc_key))
        .transpose()
        .map_err(|e| {
            tracing::error!("Decryption error: {}", e);
            AppError::internal("decryption failed")
        })?
        .unwrap_or_default();

    let config = rg_core::auth::sso::SsoProviderConfig {
        slug: provider.slug.clone(),
        provider_type: provider.provider_type.clone(),
        client_id: provider.client_id.unwrap_or_default(),
        client_secret,
        redirect_url,
        scopes: provider
            .scopes
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_string)
            .collect(),
        discovery_url: provider.discovery_url.clone(),
    };

    let (auth_url, csrf_state, code_verifier) = rg_core::auth::sso::oauth2_authorize_url(&config)
        .await
        .map_err(|e| {
            tracing::error!("SSO authorize error: {}", e);
            AppError::internal("SSO authorization failed")
        })?;

    // Build a redirect response with CSRF & PKCE cookies
    let is_https = is_https_request(&headers);
    let mut redirect = Redirect::temporary(&auth_url).into_response();
    set_state_cookie(
        &mut redirect,
        SSO_STATE_COOKIE,
        &csrf_state,
        &state.jwt_secret,
        is_https,
    );
    set_state_cookie(
        &mut redirect,
        SSO_VERIFIER_COOKIE,
        &code_verifier,
        &state.jwt_secret,
        is_https,
    );

    Ok(redirect)
}

// ── Callback ─────────────────────────────────────────────────────

/// GET /auth/sso/{slug}/callback
#[utoipa::path(
    get,
    path = "/auth/sso/{slug}/callback",
    tag = "SSO",
    params(
        ("slug" = String, Path, description = "SSO provider slug"),
        ("code" = String, Query, description = "OAuth authorization code"),
        ("state" = Option<String>, Query, description = "OAuth state parameter"),
    ),
    responses(
        (status = 200, description = "Login successful", body = LoginResponse),
        (status = 400, description = "Token exchange failed"),
        (status = 403, description = "CSRF state mismatch"),
        (status = 404, description = "SSO provider not found"),
    ),
)]
pub async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(query): Query<SsoCallbackQuery>,
) -> Result<impl IntoResponse, AppError> {
    // ── CSRF state validation ────────────────────────────────────
    let expected_state = verify_state_cookie(&headers, SSO_STATE_COOKIE, &state.jwt_secret);
    let code_verifier = verify_state_cookie(&headers, SSO_VERIFIER_COOKIE, &state.jwt_secret);

    match (&query.state, &expected_state) {
        (Some(returned), Some(expected)) if returned == expected => {
            // Valid
        }
        (Some(returned), Some(expected)) => {
            tracing::warn!(
                "SSO CSRF state mismatch: expected={}, got={}",
                expected,
                returned
            );
            return Err(AppError::forbidden("CSRF state mismatch — possible attack"));
        }
        (Some(_), None) => {
            tracing::warn!("SSO CSRF: no expected state cookie found");
            return Err(AppError::forbidden("missing CSRF state cookie"));
        }
        (None, _) => {
            tracing::warn!("SSO callback without state parameter");
            return Err(AppError::forbidden("missing CSRF state parameter"));
        }
    }

    let code_verifier = code_verifier.ok_or_else(|| {
        tracing::warn!("SSO PKCE: no code verifier cookie found");
        AppError::forbidden("missing PKCE code verifier cookie")
    })?;

    // ── Get provider config ──────────────────────────────────────
    let provider = rg_db::ops::sso_provider_ops::find_by_slug(&state.db, &slug)
        .await
        .map_err(|e| {
            tracing::error!("DB error: {}", e);
            AppError::internal("database error")
        })?
        .ok_or_else(|| AppError::not_found(format!("SSO provider '{}' not found", slug)))?;

    if !provider.enabled {
        return Err(AppError::forbidden("SSO provider is disabled"));
    }

    let base_url = get_api_base_url(&state, &headers);
    let redirect_url = format!("{}/auth/sso/{}/callback", base_url, slug);

    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let client_secret = provider
        .client_secret_enc
        .as_ref()
        .map(|s| rg_core::auth::encryption::decrypt(s, &enc_key))
        .transpose()
        .map_err(|e| {
            tracing::error!("Decryption error: {}", e);
            AppError::internal("decryption failed")
        })?
        .unwrap_or_default();

    let config = rg_core::auth::sso::SsoProviderConfig {
        slug: provider.slug.clone(),
        provider_type: provider.provider_type.clone(),
        client_id: provider.client_id.unwrap_or_default(),
        client_secret,
        redirect_url,
        scopes: provider
            .scopes
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_string)
            .collect(),
        discovery_url: provider.discovery_url.clone(),
    };

    // ── Exchange code for tokens (with PKCE) ─────────────────────
    let token_response =
        rg_core::auth::sso::oauth2_exchange_code(&config, &query.code, &code_verifier)
            .await
            .map_err(|e| {
                tracing::error!("SSO token exchange error: {}", e);
                AppError::bad_request("failed to exchange authorization code")
            })?;

    // ── Fetch user info ──────────────────────────────────────────
    let user_info =
        rg_core::auth::sso::oauth2_fetch_user_info(&config, &token_response.access_token)
            .await
            .map_err(|e| {
                tracing::error!("SSO user info error: {}", e);
                AppError::bad_request("failed to fetch user info")
            })?;

    // ── Find or create user ──────────────────────────────────────
    let user_id =
        find_or_create_sso_user(&state, &provider.slug, &user_info, &token_response).await?;

    let user = rg_db::ops::user_ops::find_by_id(&state.db, user_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::internal("user not found after creation"))?;
    if !user.is_active {
        return Err(AppError::unauthorized("account is disabled"));
    }
    if user
        .locked_until
        .is_some_and(|locked_until| locked_until > chrono::Utc::now())
    {
        return Err(AppError::unauthorized("account is temporarily locked"));
    }

    // ── Log successful login ─────────────────────────────────────
    let _ = rg_db::ops::login_log_ops::log_attempt(
        &state.db,
        Some(user_id),
        &user.username,
        &provider.slug,
        None,
        None,
        true,
        None,
    )
    .await;

    // ── If MFA enabled, require second factor ────────────────────
    if user.mfa_enabled {
        let challenge = rg_core::auth::jwt::generate_mfa_challenge(
            user.id,
            &user.username,
            &provider.slug,
            &state.jwt_secret,
        )
        .map_err(AppError::from)?;
        let target = format!(
            "/login?sso_mfa_required=1&username={}",
            encode_query_component(&user.username)
        );
        let mut redirect = Redirect::temporary(&target).into_response();
        let is_https = is_https_request(&headers);
        append_set_cookie(
            &mut redirect,
            crate::api::mfa::build_mfa_challenge_cookie(&challenge, is_https),
        );
        append_set_cookie(&mut redirect, build_clear_auth_cookie(is_https));
        clear_state_cookie(&mut redirect, SSO_STATE_COOKIE, is_https);
        clear_state_cookie(&mut redirect, SSO_VERIFIER_COOKIE, is_https);
        return Ok(redirect);
    }

    if let Err(error) = rg_db::ops::user_ops::record_successful_login(&state.db, user.id).await {
        tracing::warn!(user_id = user.id, %error, "failed to record successful SSO login");
    }

    // ── Issue JWT ────────────────────────────────────────────────
    let token = rg_core::auth::jwt::generate_token(
        user.id,
        &user.username,
        &state.jwt_secret,
        7,
        user.token_version,
    )
    .map_err(AppError::from)?;

    let mut redirect = Redirect::temporary("/dashboard").into_response();
    let is_https = is_https_request(&headers);
    append_set_cookie(&mut redirect, build_auth_cookie(&token, is_https));
    clear_state_cookie(&mut redirect, SSO_STATE_COOKIE, is_https);
    clear_state_cookie(&mut redirect, SSO_VERIFIER_COOKIE, is_https);
    Ok(redirect)
}

// ── Refresh token ────────────────────────────────────────────────

/// POST /auth/sso/{slug}/refresh
/// Refresh an OAuth2 access token using a stored refresh_token.
#[utoipa::path(
    post,
    path = "/auth/sso/{slug}/refresh",
    tag = "SSO",
    params(
        ("slug" = String, Path, description = "SSO provider slug"),
    ),
    request_body = RefreshRequest,
    responses(
        (status = 200, description = "Token refreshed"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "SSO provider is disabled"),
        (status = 404, description = "Provider or linked account not found"),
        (status = 409, description = "The linked account changed while refreshing"),
    ),
)]
pub async fn refresh_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Json(body): Json<RefreshRequest>,
) -> Result<impl IntoResponse, AppError> {
    use crate::api::auth::extract_user_id;

    // Require authenticated user
    let user_id = extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;

    let provider = rg_db::ops::sso_provider_ops::find_by_slug(&state.db, &slug)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| AppError::not_found("SSO provider not found"))?;

    if !provider.enabled {
        return Err(AppError::forbidden("SSO provider is disabled"));
    }
    let account = rg_db::ops::oauth_account_ops::find_by_user_id(&state.db, user_id)
        .await?
        .into_iter()
        .find(|account| account.provider == slug)
        .ok_or_else(|| AppError::not_found("no OAuth account linked"))?;

    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let client_secret = provider
        .client_secret_enc
        .as_ref()
        .map(|s| rg_core::auth::encryption::decrypt(s, &enc_key))
        .transpose()
        .unwrap_or_default()
        .unwrap_or_default();

    let config = rg_core::auth::sso::SsoProviderConfig {
        slug: provider.slug.clone(),
        provider_type: provider.provider_type.clone(),
        client_id: provider.client_id.unwrap_or_default(),
        client_secret,
        redirect_url: String::new(), // not needed for refresh
        scopes: provider
            .scopes
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_string)
            .collect(),
        discovery_url: provider.discovery_url.clone(),
    };

    let refresh_token = if let Some(token) = body.refresh_token {
        token
    } else {
        let stored = account
            .refresh_token
            .as_deref()
            .ok_or_else(|| AppError::not_found("no refresh token available"))?;
        rg_core::auth::encryption::decrypt(stored, &enc_key)?
    };

    let token_response = rg_core::auth::sso::oauth2_refresh_token(&config, &refresh_token)
        .await
        .map_err(|e| {
            tracing::error!("SSO token refresh error: {}", e);
            AppError::bad_request("failed to refresh token")
        })?;

    let enc_access = rg_core::auth::encryption::encrypt(&token_response.access_token, &enc_key)?;
    let enc_refresh = token_response
        .refresh_token
        .as_deref()
        .map(|token| rg_core::auth::encryption::encrypt(token, &enc_key))
        .transpose()?;
    let expires_at = token_response
        .expires_in
        .and_then(|seconds| i64::try_from(seconds).ok())
        .and_then(chrono::Duration::try_seconds)
        .and_then(|duration| chrono::Utc::now().checked_add_signed(duration));

    let updated = rg_db::ops::oauth_account_ops::store_refreshed_tokens(
        &state.db,
        &account,
        &enc_access,
        enc_refresh.as_deref(),
        expires_at,
    )
    .await?;
    if !updated {
        return Err(AppError::conflict(
            "OAuth account changed while refreshing its tokens",
        ));
    }

    Ok(Json(serde_json::json!({
        "access_token": token_response.access_token,
        "expires_in": token_response.expires_in,
        "refresh_token": token_response.refresh_token,
    })))
}

// ── Linked SSO accounts ──────────────────────────────────────────

/// One provider the signed-in user has linked.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct LinkedAccountInfo {
    /// The provider's slug, the value the unlink route takes.
    pub slug: String,
    /// The provider's display name when it is still configured; the slug otherwise.
    pub name: String,
    pub provider_username: String,
    pub email: String,
    /// Whether the stored token has already expired.
    pub expired: bool,
    pub linked_at: chrono::DateTime<chrono::Utc>,
}

/// GET /auth/sso/accounts
///
/// The SSO providers this account has linked. The settings page needs this to
/// offer unlinking at all: without it a user cannot see which identities are
/// attached to the account, and the unlink route stays unreachable from the UI.
#[utoipa::path(
    get,
    path = "/auth/sso/accounts",
    tag = "SSO",
    responses(
        (status = 200, description = "Linked providers", body = Vec<LinkedAccountInfo>),
        (status = 401, description = "Authentication required"),
    ),
)]
pub async fn list_linked_accounts(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<LinkedAccountInfo>>, AppError> {
    use crate::api::auth::extract_user_id;

    let user_id = extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;

    let accounts = rg_db::ops::oauth_account_ops::find_by_user_id(&state.db, user_id)
        .await
        .map_err(AppError::from)?;
    let providers = rg_db::ops::sso_provider_ops::list_enabled(&state.db)
        .await
        .map_err(AppError::from)?;

    let now = chrono::Utc::now();
    let linked = accounts
        .into_iter()
        .map(|account| {
            let name = providers
                .iter()
                .find(|provider| provider.slug == account.provider)
                .map(|provider| provider.name.clone())
                .unwrap_or_else(|| account.provider.clone());
            LinkedAccountInfo {
                slug: account.provider.clone(),
                name,
                provider_username: account.provider_username,
                email: account.email,
                expired: account.token_expires_at.is_some_and(|at| at < now),
                linked_at: account.created_at,
            }
        })
        .collect();
    Ok(Json(linked))
}
// ── Unlink OAuth account ─────────────────────────────────────────

/// DELETE /auth/sso/{slug}/unlink
#[utoipa::path(
    delete,
    path = "/auth/sso/{slug}/unlink",
    tag = "SSO",
    params(
        ("slug" = String, Path, description = "SSO provider slug"),
    ),
    responses(
        (status = 200, description = "Account unlinked"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "No OAuth account linked"),
        (status = 409, description = "This is the only available sign-in method"),
    ),
)]
pub async fn unlink_oauth_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    use rg_db::entities::sso_provider;
    use rg_db::ops::{identity_ops, oauth_account_ops, user_ops};

    let claims = crate::api::auth::extract_claims(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let user_id = claims
        .sub
        .parse::<i64>()
        .map_err(|_| AppError::unauthorized("authentication required"))?;

    // Both requests must lock the same row even when they unlink different
    // providers. Under this lock, read the available methods and remove one.
    let tx = state.db.begin().await?;
    identity_ops::lock_user(&tx, user_id).await?;
    let user = user_ops::find_by_id(&tx, user_id)
        .await?
        .filter(|user| user.is_active && user.token_version == claims.ver)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let accounts = oauth_account_ops::find_by_user_id(&tx, user_id).await?;
    let account = accounts
        .iter()
        .find(|account| account.provider == slug)
        .ok_or_else(|| AppError::not_found("no OAuth account linked"))?;

    if !identity_ops::has_local_password(&user) {
        let providers = sso_provider::Entity::find()
            .filter(sso_provider::Column::Enabled.eq(true))
            .all(&tx)
            .await?;
        let has_other_oauth = accounts
            .iter()
            .filter(|other| other.id != account.id)
            .any(|other| {
                providers.iter().any(|provider| {
                    provider.slug == other.provider && oauth_sign_in_configured(provider)
                })
            });
        let mut ldap_providers = providers
            .iter()
            .filter(|provider| provider.provider_type == "ldap");
        let ldap_provider = match user.ldap_provider_id {
            Some(id) => ldap_providers.find(|provider| provider.id == id),
            None => ldap_providers
                .next()
                .filter(|_| ldap_providers.next().is_none()),
        };
        let has_ldap =
            user.auth_provider == "ldap" && ldap_provider.is_some_and(ldap_sign_in_configured);
        if !has_other_oauth && !has_ldap {
            return Err(AppError::conflict(
                "cannot unlink the only available sign-in method of this account",
            ));
        }
    }

    oauth_account_ops::delete_by_id(&tx, account.id, user_id).await?;
    tx.commit().await?;

    Ok(Json(serde_json::json!({"unlinked": true})))
}

// Check the minimum configuration required by the sign-in handlers without
// depending on a network probe to complete an unlink.
fn oauth_sign_in_configured(provider: &rg_db::entities::sso_provider::Model) -> bool {
    provider
        .client_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
        && match provider.provider_type.as_str() {
            "oauth2" => matches!(provider.slug.as_str(), "github" | "gitlab"),
            "oidc" => {
                provider.slug == "google"
                    || provider
                        .discovery_url
                        .as_deref()
                        .is_some_and(|url| !url.trim().is_empty())
            }
            _ => false,
        }
}

fn ldap_sign_in_configured(provider: &rg_db::entities::sso_provider::Model) -> bool {
    [
        provider.ldap_host.as_deref(),
        provider.ldap_base_dn.as_deref(),
        provider.ldap_bind_dn.as_deref(),
        provider.ldap_bind_password_enc.as_deref(),
    ]
    .into_iter()
    .all(|value| value.is_some_and(|value| !value.trim().is_empty()))
}

// ── User helpers ─────────────────────────────────────────────────

async fn find_or_create_sso_user(
    state: &AppState,
    provider_slug: &str,
    user_info: &rg_core::auth::sso::SsoUserInfo,
    token_response: &rg_core::auth::sso::OAuth2TokenResponse,
) -> Result<i64, AppError> {
    let db = &state.db;

    // Check if OAuth account already exists
    if let Some(oauth) = rg_db::ops::oauth_account_ops::find_by_provider_and_uid(
        db,
        provider_slug,
        &user_info.provider_user_id,
    )
    .await
    .map_err(|_| AppError::internal("database error"))?
    {
        // Update stored tokens
        let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
        let enc_access = rg_core::auth::encryption::encrypt(&token_response.access_token, &enc_key)
            .unwrap_or_default();
        let enc_refresh = token_response
            .refresh_token
            .as_ref()
            .and_then(|rt| rg_core::auth::encryption::encrypt(rt, &enc_key).ok());
        let expires_at = token_response
            .expires_in
            .map(|secs| chrono::Utc::now() + chrono::Duration::seconds(secs as i64));

        let _ = rg_db::ops::oauth_account_ops::upsert(
            db,
            oauth.user_id,
            provider_slug,
            &user_info.provider_user_id,
            &user_info.provider_username,
            &user_info.email,
            Some(&enc_access),
            enc_refresh.as_deref(),
            expires_at,
        )
        .await;

        return Ok(oauth.user_id);
    }

    // Check if user with this email already exists
    let user_id = if let Some(existing) = rg_db::ops::user_ops::find_by_email(db, &user_info.email)
        .await
        .map_err(|_| AppError::internal("database error"))?
    {
        // An identity provider can never sign in as an agent, whatever e-mail
        // it asserts.
        if rg_core::agent::is_agent(&existing) {
            return Err(AppError::forbidden("this account cannot sign in"));
        }
        existing.id
    } else {
        // Create new user. `-agent-` is the agent namespace: a person must not
        // land in it because of what their provider calls them.
        let base = user_info.provider_username.replace("-agent-", "_agent_");
        let username = generate_unique_username(db, &base).await.map_err(|e| {
            tracing::error!("Failed to generate username: {}", e);
            AppError::internal("failed to generate username")
        })?;

        rg_db::ops::user_ops::create_user(
            db,
            &username,
            &user_info.email,
            "", // no password for SSO users
            user_info.display_name.as_deref().unwrap_or(&username),
        )
        .await
        .map_err(|e| {
            tracing::error!("Failed to create SSO user: {}", e);
            AppError::internal("user creation failed")
        })?
        .id
    };

    // Encrypt and store tokens
    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let enc_access = rg_core::auth::encryption::encrypt(&token_response.access_token, &enc_key)
        .unwrap_or_default();
    let enc_refresh = token_response
        .refresh_token
        .as_ref()
        .and_then(|rt| rg_core::auth::encryption::encrypt(rt, &enc_key).ok());
    let expires_at = token_response
        .expires_in
        .map(|secs| chrono::Utc::now() + chrono::Duration::seconds(secs as i64));

    // Upsert OAuth account with encrypted tokens
    rg_db::ops::oauth_account_ops::upsert(
        db,
        user_id,
        provider_slug,
        &user_info.provider_user_id,
        &user_info.provider_username,
        &user_info.email,
        Some(&enc_access),
        enc_refresh.as_deref(),
        expires_at,
    )
    .await
    .map_err(|_| AppError::internal("failed to link OAuth account"))?;

    Ok(user_id)
}

/// Generate a unique username based on the provider username.
async fn generate_unique_username(
    db: &sea_orm::DatabaseConnection,
    base: &str,
) -> Result<String, anyhow::Error> {
    if rg_db::ops::user_ops::find_by_username(db, base)
        .await?
        .is_none()
    {
        return Ok(base.to_string());
    }
    for i in 1..100 {
        let candidate = format!("{}_{}", base, i);
        if rg_db::ops::user_ops::find_by_username(db, &candidate)
            .await?
            .is_none()
        {
            return Ok(candidate);
        }
    }
    let suffix: String = std::iter::repeat_n((), 6)
        .map(|_| rand::random::<u8>() % 26 + b'a')
        .map(|c| c as char)
        .collect();
    Ok(format!("{}_{}", base, suffix))
}

#[cfg(test)]
mod tests {
    use super::{
        build_auth_cookie, encode_query_component, set_state_cookie, sign_cookie_value,
        verify_cookie_signature, verify_state_cookie, SSO_STATE_COOKIE, SSO_VERIFIER_COOKIE,
    };
    use axum::http::{header, HeaderMap};
    use axum::response::IntoResponse;

    #[test]
    fn sso_state_and_pkce_cookies_are_both_set() {
        let mut response = axum::response::Response::new(axum::body::Body::empty());

        set_state_cookie(&mut response, SSO_STATE_COOKIE, "state-1", "secret", false);
        set_state_cookie(
            &mut response,
            SSO_VERIFIER_COOKIE,
            "verifier-1",
            "secret",
            false,
        );

        let cookies: Vec<_> = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .collect();
        assert_eq!(cookies.len(), 2);
        assert!(cookies[0]
            .to_str()
            .unwrap()
            .starts_with("ironforge_sso_state="));
        assert!(cookies[1]
            .to_str()
            .unwrap()
            .starts_with("ironforge_sso_code_verifier="));
    }

    #[test]
    fn sso_state_cookie_round_trips_with_signature() {
        let mut response = axum::response::Response::new(axum::body::Body::empty());
        set_state_cookie(&mut response, SSO_STATE_COOKIE, "state-1", "secret", false);

        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());

        assert_eq!(
            verify_state_cookie(&headers, SSO_STATE_COOKIE, "secret"),
            Some("state-1".to_string())
        );
        assert_eq!(
            verify_state_cookie(&headers, SSO_STATE_COOKIE, "wrong"),
            None
        );
    }

    #[test]
    fn sso_auth_cookie_uses_secure_flag_only_for_https() {
        assert!(!build_auth_cookie("token", false).contains("; Secure"));
        assert!(build_auth_cookie("token", true).contains("; Secure"));
    }

    #[test]
    fn sso_mfa_redirect_username_is_query_encoded() {
        assert_eq!(encode_query_component("alice"), "alice");
        assert_eq!(
            encode_query_component("alice bob+root"),
            "alice%20bob%2Broot"
        );
    }

    #[test]
    fn redirect_response_can_carry_multiple_set_cookie_headers() {
        let mut response = axum::response::Redirect::temporary("/dashboard").into_response();
        set_state_cookie(&mut response, SSO_STATE_COOKIE, "state-1", "secret", false);
        set_state_cookie(
            &mut response,
            SSO_VERIFIER_COOKIE,
            "verifier-1",
            "secret",
            false,
        );

        assert_eq!(
            response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .count(),
            2
        );
    }

    #[test]
    fn sso_cookie_signature_rejects_tampering_and_wrong_secret() {
        let sig = sign_cookie_value("state-1", "secret");
        assert!(verify_cookie_signature("state-1", &sig, "secret"));

        // Different secret must not validate.
        assert!(!verify_cookie_signature("state-1", &sig, "other-secret"));
        // Modified value must not validate against the original tag.
        assert!(!verify_cookie_signature("state-2", &sig, "secret"));
        // Malformed hex is rejected rather than panicking.
        assert!(!verify_cookie_signature("state-1", "not-hex", "secret"));
        // Truncated tag must not verify.
        assert!(!verify_cookie_signature(
            "state-1",
            &sig[..sig.len() - 2],
            "secret"
        ));
    }

    #[test]
    fn sso_cookie_signature_is_length_extension_resistant() {
        // The signature is HMAC-SHA256, not SHA256(secret ‖ ":" ‖ value).
        // With a bare Merkle–Damgård hash an attacker could append a suffix and
        // reuse the tag; with HMAC the extended message must not verify.
        let sig = sign_cookie_value("state-1", "secret");
        let extended = "state-1\u{80}appended".to_string();
        assert!(!verify_cookie_signature(&extended, &sig, "secret"));
    }
}
