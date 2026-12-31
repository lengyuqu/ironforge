//! MFA (Multi-Factor Authentication) API endpoints.
//!
//! Endpoints:
//!   POST   /users/mfa/setup    — Generate TOTP secret + QR code
//!   POST   /users/mfa/enable   — Verify TOTP code and enable MFA
//!   POST   /users/mfa/disable  — Disable MFA with a password or second factor
//!   POST   /users/mfa/verify   — Verify TOTP code (during login)
//!   GET    /users/mfa/backup   — Get backup codes
//!   POST   /users/mfa/backup   — Verify and use a backup code

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use sea_orm::{DatabaseTransaction, TransactionTrait};
use serde::{Deserialize, Serialize};
use tracing;
use utoipa::ToSchema;

use crate::api::auth::{extract_claims, extract_user_id, AUTH_COOKIE_NAME};
use crate::api::users::{build_clear_cookie, is_https_request};
use crate::error::AppError;
use crate::AppState;

use rg_db::entities::user::Model as User;
use rg_db::ops::{identity_ops, mfa_backup_code_ops, user_ops};

pub(crate) const MFA_CHALLENGE_COOKIE: &str = "ironforge_mfa_challenge";

pub(crate) fn build_mfa_challenge_cookie(token: &str, is_https: bool) -> String {
    format!(
        "{}={}; HttpOnly; Path=/; SameSite=Strict; Max-Age=300{}",
        MFA_CHALLENGE_COOKIE,
        token,
        if is_https { "; Secure" } else { "" }
    )
}

fn clear_mfa_challenge_cookie(is_https: bool) -> String {
    format!(
        "{}=; HttpOnly; Path=/; SameSite=Strict; Max-Age=0{}",
        MFA_CHALLENGE_COOKIE,
        if is_https { "; Secure" } else { "" }
    )
}

fn extract_mfa_challenge(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|cookie| cookie.strip_prefix(&format!("{}=", MFA_CHALLENGE_COOKIE)))
        .filter(|token| !token.is_empty())
}

async fn record_mfa_attempt(
    state: &AppState,
    headers: &HeaderMap,
    user: &rg_db::entities::user::Model,
    auth_provider: &str,
    success: bool,
) -> bool {
    let locked = if success {
        if let Err(error) = rg_db::ops::user_ops::record_successful_login(&state.db, user.id).await
        {
            tracing::warn!(user_id = user.id, %error, "failed to record completed MFA login");
        }
        false
    } else {
        rg_db::ops::user_ops::record_failed_login(&state.db, user.id, 5)
            .await
            .unwrap_or(false)
    };
    let (ip_address, user_agent) = crate::api::audit::extract_ip_and_ua(headers);
    if let Err(error) = rg_db::ops::login_log_ops::log_attempt(
        &state.db,
        Some(user.id),
        &user.username,
        auth_provider,
        ip_address.as_deref(),
        user_agent.as_deref(),
        success,
        (!success).then_some(if locked {
            "mfa_account_locked"
        } else {
            "invalid_mfa_code"
        }),
    )
    .await
    {
        tracing::warn!(user_id = user.id, %error, "failed to record MFA login attempt");
    }
    locked
}

/// Recheck the session under the account write lock. A concurrent disable
/// may have revoked a request already admitted by the session middleware.
async fn lock_session(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(DatabaseTransaction, User), AppError> {
    let claims = extract_claims(headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("unauthorized"))?;
    let user_id = claims
        .sub
        .parse::<i64>()
        .map_err(|_| AppError::unauthorized("unauthorized"))?;
    let tx = state.db.begin().await.map_err(AppError::from)?;
    identity_ops::lock_user(&tx, user_id).await?;
    let user = user_ops::find_by_id(&tx, user_id)
        .await?
        .filter(|user| user.is_active && user.token_version == claims.ver)
        .ok_or_else(|| AppError::unauthorized("unauthorized"))?;
    Ok((tx, user))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SetupMfaResponse {
    secret: String,
    otpauth_url: String,
    qr_svg: String,
}

/// POST /users/mfa/setup
/// Generate a new TOTP secret and return an otpauth URL + QR code SVG.
#[utoipa::path(
    post,
    path = "/users/mfa/setup",
    tag = "MFA",
    responses(
        (status = 200, description = "TOTP secret and QR code generated", body = SetupMfaResponse),
        (status = 401, description = "Unauthorized"),
        (status = 409, description = "MFA is already enabled"),
        (status = 500, description = "Internal server error"),
    ),
)]
pub async fn setup_mfa(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SetupMfaResponse>, AppError> {
    let (tx, user) = lock_session(&state, &headers).await?;
    if user.mfa_enabled {
        return Err(AppError::conflict("MFA is already enabled"));
    }

    let (secret, otpauth_url, _qr_text) =
        rg_core::auth::totp::generate_secret(&user.username, "IronForge").map_err(|e| {
            tracing::error!("TOTP error: {}", e);
            AppError::internal("TOTP generation failed")
        })?;

    let qr_svg = rg_core::auth::totp::generate_qr_svg(&otpauth_url);

    // Store the secret temporarily (encrypted) but don't enable MFA yet
    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let enc_secret = rg_core::auth::encryption::encrypt(&secret, &enc_key).map_err(|e| {
        tracing::error!("Encryption error: {}", e);
        AppError::internal("encryption failed")
    })?;

    user_ops::update_totp_secret(&tx, user.id, &enc_secret).await?;
    tx.commit().await?;

    Ok(Json(SetupMfaResponse {
        secret,
        otpauth_url,
        qr_svg,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EnableMfaRequest {
    code: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EnableMfaResponse {
    enabled: bool,
    backup_codes: Vec<String>,
}

/// POST /users/mfa/enable
/// Verify the setup TOTP code and enable MFA, generating backup codes.
#[utoipa::path(
    post,
    path = "/users/mfa/enable",
    tag = "MFA",
    request_body = EnableMfaRequest,
    responses(
        (status = 200, description = "MFA enabled successfully with backup codes", body = EnableMfaResponse),
        (status = 400, description = "Invalid TOTP code or MFA not set up"),
        (status = 401, description = "Unauthorized"),
        (status = 409, description = "MFA is already enabled"),
        (status = 500, description = "Internal server error"),
    ),
)]
pub async fn enable_mfa(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EnableMfaRequest>,
) -> Result<Json<EnableMfaResponse>, AppError> {
    let (tx, user) = lock_session(&state, &headers).await?;
    if user.mfa_enabled {
        return Err(AppError::conflict("MFA is already enabled"));
    }

    // Decrypt the TOTP secret
    let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let totp_secret = match &user.totp_secret {
        Some(s) => rg_core::auth::encryption::decrypt(s, &enc_key).map_err(|e| {
            tracing::error!("Decryption error: {}", e);
            AppError::internal("decryption failed")
        })?,
        None => return Err(AppError::bad_request("MFA not set up yet")),
    };

    // Verify the TOTP code
    let valid =
        rg_core::auth::totp::verify_code(&totp_secret, &req.code).map_err(AppError::from)?;

    if !valid {
        return Err(AppError::bad_request("invalid TOTP code"));
    }

    user_ops::enable_mfa(&tx, user.id, "totp").await?;
    let backup_codes = mfa_backup_code_ops::generate_codes(8);
    mfa_backup_code_ops::set_codes(&tx, user.id, &backup_codes).await?;
    tx.commit().await?;

    Ok(Json(EnableMfaResponse {
        enabled: true,
        backup_codes,
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct VerifyMfaRequest {
    username: String,
    code: String,
    /// If true, verify using a backup code instead of TOTP
    #[serde(default)]
    backup: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VerifyMfaResponse {
    token: String,
    user_id: i64,
    username: String,
}

/// POST /users/mfa/verify
/// Second step of login: verify MFA code and issue JWT.
#[utoipa::path(
    post,
    path = "/users/mfa/verify",
    tag = "MFA",
    request_body = VerifyMfaRequest,
    responses(
        (status = 200, description = "MFA verified and JWT issued", body = VerifyMfaResponse),
        (status = 400, description = "MFA not enabled"),
        (status = 401, description = "Invalid credentials or MFA code"),
        (status = 500, description = "Internal server error"),
    ),
)]
pub async fn verify_mfa(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<VerifyMfaRequest>,
) -> Result<impl IntoResponse, AppError> {
    let challenge = extract_mfa_challenge(&headers)
        .and_then(|token| rg_core::auth::jwt::validate_mfa_challenge(token, &state.jwt_secret))
        .ok_or_else(|| AppError::unauthorized("MFA login challenge is missing or expired"))?;
    if challenge.username != req.username {
        return Err(AppError::unauthorized("invalid MFA login challenge"));
    }
    let user_id = challenge
        .sub
        .parse::<i64>()
        .map_err(|_| AppError::unauthorized("invalid MFA login challenge"))?;
    let user = rg_db::ops::user_ops::find_by_id(&state.db, user_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(|| {
            tracing::warn!(user_id, "MFA verify: user not found");
            AppError::unauthorized("invalid credentials")
        })?;
    if user.username != challenge.username || !user.is_active {
        return Err(AppError::unauthorized("invalid credentials"));
    }
    if user
        .locked_until
        .is_some_and(|locked_until| locked_until > chrono::Utc::now())
    {
        return Err(AppError::unauthorized("account is temporarily locked"));
    }

    if !user.mfa_enabled {
        return Err(AppError::bad_request("MFA not enabled"));
    }

    if req.backup {
        // Verify backup code
        let valid =
            rg_db::ops::mfa_backup_code_ops::verify_and_consume(&state.db, user.id, &req.code)
                .await
                .map_err(AppError::from)?;

        if !valid {
            let locked =
                record_mfa_attempt(&state, &headers, &user, &challenge.auth_provider, false).await;
            return Err(AppError::unauthorized(if locked {
                "account is temporarily locked"
            } else {
                "invalid backup code"
            }));
        }
    } else {
        // Verify TOTP code
        let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
        let totp_secret = user
            .totp_secret
            .as_ref()
            .ok_or_else(|| AppError::internal("MFA secret missing"))?;

        let secret =
            rg_core::auth::encryption::decrypt(totp_secret, &enc_key).map_err(AppError::from)?;

        let valid = rg_core::auth::totp::verify_code(&secret, &req.code).map_err(AppError::from)?;

        if !valid {
            let locked =
                record_mfa_attempt(&state, &headers, &user, &challenge.auth_provider, false).await;
            return Err(AppError::unauthorized(if locked {
                "account is temporarily locked"
            } else {
                "invalid TOTP code"
            }));
        }
    }

    record_mfa_attempt(&state, &headers, &user, &challenge.auth_provider, true).await;

    // Issue JWT
    let token = rg_core::auth::jwt::generate_token(
        user.id,
        &user.username,
        &state.jwt_secret,
        7,
        user.token_version,
    )
    .map_err(AppError::from)?;

    // M-4: Set HttpOnly cookie for browser-based auth
    let is_https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "https")
        .unwrap_or(false);
    let cookie_value = format!(
        "{}={}; HttpOnly; Path=/; SameSite=Strict; Max-Age=604800{}",
        AUTH_COOKIE_NAME,
        token,
        if is_https { "; Secure" } else { "" }
    );

    let mut response = (
        StatusCode::OK,
        [(axum::http::header::SET_COOKIE, cookie_value)],
        Json(VerifyMfaResponse {
            token,
            user_id: user.id,
            username: user.username,
        }),
    )
        .into_response();
    if let Ok(value) = axum::http::HeaderValue::from_str(&clear_mfa_challenge_cookie(is_https)) {
        response
            .headers_mut()
            .append(axum::http::header::SET_COOKIE, value);
    }
    Ok(response)
}

/// GET /users/mfa/backup
/// Get existing backup codes status (does not reveal unused codes).
#[utoipa::path(
    get,
    path = "/users/mfa/backup",
    tag = "MFA",
    responses(
        (status = 200, description = "Backup codes status summary", body = serde_json::Value),
        (status = 401, description = "Unauthorized"),
        (status = 500, description = "Internal server error"),
    ),
)]
pub async fn get_backup_codes(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let user_id = extract_user_id(&headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("unauthorized"))?;

    let user = user_ops::find_by_id(&state.db, user_id)
        .await?
        .ok_or_else(|| AppError::not_found("user not found"))?;
    let codes = if user.mfa_enabled {
        mfa_backup_code_ops::list_codes(&state.db, user_id).await?
    } else {
        Vec::new()
    };

    let summary: Vec<serde_json::Value> = codes
        .iter()
        .map(|c| {
            serde_json::json!({
                "used": c.used,
                "used_at": c.used_at,
                "created_at": c.created_at,
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "enabled": user.mfa_enabled,
        "total": codes.len(),
        "unused": codes.iter().filter(|c| !c.used).count(),
        "codes": summary,
    })))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DisableMfaRequest {
    /// Local password for an account that can sign in with one.
    password: Option<String>,
    /// Authenticator or backup code for an account without a local password.
    code: Option<String>,
    #[serde(default)]
    backup: bool,
}

/// POST /users/mfa/disable
/// Disable MFA and revoke the account's active sessions.
#[utoipa::path(
    post,
    path = "/users/mfa/disable",
    tag = "MFA",
    request_body = DisableMfaRequest,
    responses(
        (status = 200, description = "MFA disabled successfully"),
        (status = 400, description = "MFA is disabled or a required code is missing"),
        (status = 401, description = "Unauthorized or invalid proof"),
        (status = 500, description = "Internal server error"),
    ),
)]
pub async fn disable_mfa(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DisableMfaRequest>,
) -> Result<impl IntoResponse, AppError> {
    let (tx, user) = lock_session(&state, &headers).await?;
    if !user.mfa_enabled {
        return Err(AppError::bad_request("MFA not enabled"));
    }
    if user
        .locked_until
        .is_some_and(|until| until > chrono::Utc::now())
    {
        return Err(AppError::unauthorized("account is temporarily locked"));
    }

    let (valid, failure) = if identity_ops::has_local_password(&user) {
        let password = req
            .password
            .as_deref()
            .filter(|password| !password.is_empty());
        let valid = password.is_some_and(|password| {
            rg_core::auth::password::verify_password(password, &user.password_hash).unwrap_or(false)
        });
        (valid, "invalid password")
    } else {
        let code = req
            .code
            .as_deref()
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .ok_or_else(|| AppError::bad_request("send an authenticator code or a backup code"))?;
        if req.backup {
            (
                mfa_backup_code_ops::verify_and_consume(&tx, user.id, code).await?,
                "invalid backup code",
            )
        } else {
            let enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
            let stored = user
                .totp_secret
                .as_deref()
                .ok_or_else(|| AppError::internal("MFA secret missing"))?;
            let secret = rg_core::auth::encryption::decrypt(stored, &enc_key)?;
            (
                rg_core::auth::totp::verify_code(&secret, code)?,
                "invalid TOTP code",
            )
        }
    };

    if !valid {
        let locked = user_ops::record_failed_login(&tx, user.id, 5).await?;
        tx.commit().await?;
        return Err(AppError::unauthorized(if locked {
            "account is temporarily locked"
        } else {
            failure
        }));
    }

    user_ops::disable_mfa(&tx, user.id).await?;
    mfa_backup_code_ops::delete_codes(&tx, user.id).await?;
    user_ops::reset_login_failures(&tx, user.id).await?;
    user_ops::bump_token_version(&tx, user.id).await?;
    tx.commit().await?;

    Ok((
        [(
            axum::http::header::SET_COOKIE,
            build_clear_cookie(is_https_request(&headers)),
        )],
        Json(serde_json::json!({"disabled": true})),
    ))
}
