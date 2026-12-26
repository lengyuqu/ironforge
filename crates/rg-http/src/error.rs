//! Centralized error handling for IronForge HTTP API.
//!
//! All API handlers should return `AppError` variants instead of ad-hoc
//! `(StatusCode, Json)` tuples.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Structured error response body.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ErrorResponse {
    pub error: ErrorBody,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ErrorBody {
    /// Machine-readable error code, e.g. "NOT_FOUND", "BAD_REQUEST".
    pub code: &'static str,
    /// Human-readable error message.
    pub message: String,
    /// Request ID (injected by request-id middleware for error responses).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Structured, machine-readable context for coded errors (e.g.
    /// `{"current_version": 3}` on `VERSION_CONFLICT`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    /// Stable, finer-grained cause inside `code` (e.g. `REF_ADVANCED` under
    /// `CONFLICT`). Clients branch on this instead of parsing `message`. Present
    /// only on the errors that have one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// Whether repeating the request after re-reading state can succeed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    /// One sentence on what to do next, for a client that cannot guess.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Unified application error type for all HTTP handlers.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Gone(String),
    #[error("{0}")]
    InternalError(String),
    #[error("{0}")]
    TooManyRequests(String),
    /// An error with its own stable machine-readable `code` (clients branch on
    /// it instead of parsing `message`) and optional structured `details`.
    #[error("{message}")]
    Coded {
        status: StatusCode,
        code: &'static str,
        message: String,
        details: Option<serde_json::Value>,
        reason: Option<&'static str>,
        retryable: Option<bool>,
        hint: Option<String>,
    },
}

impl AppError {
    /// Machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "NOT_FOUND",
            Self::BadRequest(_) => "BAD_REQUEST",
            Self::Unauthorized(_) => "UNAUTHORIZED",
            Self::Forbidden(_) => "FORBIDDEN",
            Self::Conflict(_) => "CONFLICT",
            Self::Gone(_) => "GONE",
            Self::InternalError(_) => "INTERNAL_ERROR",
            Self::TooManyRequests(_) => "RATE_LIMITED",
            Self::Coded { code, .. } => code,
        }
    }

    /// HTTP status code.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Gone(_) => StatusCode::GONE,
            Self::InternalError(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Coded { status, .. } => *status,
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status();
        let code = self.code();

        // H-05: Never expose internal error details to clients.
        // Log the original error for operators, return a generic message.
        let sanitized_message = match &self {
            Self::InternalError(msg) => {
                tracing::error!(error = %msg, "Internal server error returned to client");
                "Internal server error".to_string()
            }
            other => other.to_string(),
        };

        let (details, reason, retryable, hint) = match &self {
            Self::Coded {
                details,
                reason,
                retryable,
                hint,
                ..
            } => (details.clone(), *reason, *retryable, hint.clone()),
            _ => (None, None, None, None),
        };
        let body = ErrorResponse {
            error: ErrorBody {
                code,
                message: sanitized_message,
                request_id: None,
                details,
                reason,
                retryable,
                hint,
            },
        };
        (status, axum::Json(body)).into_response()
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        // A domain error widened into anyhow keeps its HTTP category.
        let e = match e.downcast::<rg_core::error::CoreError>() {
            Ok(core) => return Self::from(core),
            Err(e) => e,
        };
        // H-05: Log the full error for operators, store a generic message internally.
        // The IntoResponse impl will also sanitize the client-facing message.
        let full_msg = e.to_string();
        tracing::error!(error = %full_msg, "anyhow error converted to AppError");
        Self::InternalError(full_msg)
    }
}

/// Map `CoreError` (rg-core domain error) to the appropriate HTTP-level `AppError`.
/// This preserves semantic error categories (NotFound → 404, Forbidden → 403, etc.)
/// instead of collapsing everything to 500.
impl From<rg_core::error::CoreError> for AppError {
    fn from(e: rg_core::error::CoreError) -> Self {
        match e {
            rg_core::error::CoreError::NotFound(msg) => Self::NotFound(msg),
            rg_core::error::CoreError::Forbidden(msg) => Self::Forbidden(msg),
            rg_core::error::CoreError::Conflict(msg) => Self::Conflict(msg),
            rg_core::error::CoreError::InvalidInput(msg) => Self::BadRequest(msg),
            // A policy rejection that carries its own status and stable code
            // (e.g. `SECRET_DETECTED` for content refused by secret scanning,
            // `CI_QUOTA_CONCURRENCY` for an agent over its CI quota).
            rg_core::error::CoreError::Coded {
                status,
                code,
                message,
            } => Self::Coded {
                status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
                code,
                message,
                details: None,
                reason: None,
                retryable: None,
                hint: None,
            },
            rg_core::error::CoreError::Internal(inner) => {
                // An `Internal` that merely wraps another domain error (built
                // before classification survived anyhow) is unwrapped, not 500.
                let inner = match inner.downcast::<rg_core::error::CoreError>() {
                    Ok(core) => return Self::from(core),
                    Err(inner) => inner,
                };
                let full_msg = format!("{:#}", inner);
                tracing::error!(error = %full_msg, "CoreError::Internal converted to AppError");
                Self::InternalError(full_msg)
            }
        }
    }
}

impl From<sea_orm::DbErr> for AppError {
    fn from(e: sea_orm::DbErr) -> Self {
        // H-05: Log the database error for operators, never expose to clients.
        let full_msg = e.to_string();
        tracing::error!(error = %full_msg, "database error converted to AppError");
        Self::InternalError(full_msg)
    }
}

/// Helper constructors for `AppError`.
impl AppError {
    pub fn not_found(msg: impl std::fmt::Display) -> Self {
        Self::NotFound(msg.to_string())
    }

    pub fn bad_request(msg: impl std::fmt::Display) -> Self {
        Self::BadRequest(msg.to_string())
    }

    pub fn unauthorized(msg: impl std::fmt::Display) -> Self {
        Self::Unauthorized(msg.to_string())
    }

    pub fn forbidden(msg: impl std::fmt::Display) -> Self {
        Self::Forbidden(msg.to_string())
    }

    pub fn conflict(msg: impl std::fmt::Display) -> Self {
        Self::Conflict(msg.to_string())
    }

    pub fn gone(msg: impl std::fmt::Display) -> Self {
        Self::Gone(msg.to_string())
    }

    pub fn internal(msg: impl std::fmt::Display) -> Self {
        Self::InternalError(msg.to_string())
    }

    pub fn rate_limited(msg: impl std::fmt::Display) -> Self {
        Self::TooManyRequests(msg.to_string())
    }

    /// An error carrying a stable machine-readable `code`.
    pub fn coded(status: StatusCode, code: &'static str, msg: impl std::fmt::Display) -> Self {
        Self::Coded {
            status,
            code,
            message: msg.to_string(),
            details: None,
            reason: None,
            retryable: None,
            hint: None,
        }
    }

    /// Attach a stable `reason`, whether a retry can help, and a hint to a
    /// [`AppError::Coded`] (no-op otherwise).
    pub fn with_reason(
        mut self,
        why: &'static str,
        can_retry: bool,
        advice: impl std::fmt::Display,
    ) -> Self {
        if let Self::Coded {
            reason,
            retryable,
            hint,
            ..
        } = &mut self
        {
            *reason = Some(why);
            *retryable = Some(can_retry);
            *hint = Some(advice.to_string());
        }
        self
    }

    /// A 409 whose `code` stays the coarse `CONFLICT` and whose `reason` says why.
    pub fn conflict_because(
        reason: &'static str,
        retryable: bool,
        msg: impl std::fmt::Display,
        details: serde_json::Value,
        hint: impl std::fmt::Display,
    ) -> Self {
        Self::coded(StatusCode::CONFLICT, "CONFLICT", msg)
            .with_details(details)
            .with_reason(reason, retryable, hint)
    }

    /// Attach structured `details` to a [`AppError::Coded`] (no-op otherwise).
    pub fn with_details(mut self, value: serde_json::Value) -> Self {
        if let Self::Coded { details, .. } = &mut self {
            *details = Some(value);
        }
        self
    }
}

/// Map project domain errors onto the REST contract.
impl From<rg_core::project::ProjectError> for AppError {
    fn from(e: rg_core::project::ProjectError) -> Self {
        use rg_core::project::ProjectError as E;
        match e {
            E::NotFound(msg) => Self::NotFound(msg),
            E::Forbidden(msg) => Self::coded(StatusCode::FORBIDDEN, "FORBIDDEN", msg).with_reason(
                "project_access_denied",
                false,
                "only the project owner can access this project",
            ),
            E::InvalidInput(msg) => Self::BadRequest(msg),
            E::Conflict(msg) => Self::Conflict(msg),
            E::IssueNumberAmbiguous(msg) => Self::coded(StatusCode::CONFLICT, "ISSUE_NUMBER_AMBIGUOUS", msg)
                .with_reason("issue_number_ambiguous", false, "resolve the historical issue-number conflict before retrying"),
            E::ProjectClosed => Self::coded(
                StatusCode::CONFLICT,
                "PROJECT_CLOSED",
                "the project is closed; reopen it before changing items",
            )
            .with_reason(
                "project_closed",
                false,
                "reopen the project with `ifg projects reopen` before changing items",
            ),
            E::ItemAlreadyExists => Self::coded(
                StatusCode::CONFLICT,
                "ITEM_ALREADY_EXISTS",
                "this object is already in the project",
            )
            .with_reason(
                "item_already_exists",
                false,
                "the same issue/PR is already linked to this project",
            ),
            E::VersionConflict { current_version } => Self::coded(
                StatusCode::CONFLICT,
                "VERSION_CONFLICT",
                format!(
                    "the object was modified; re-read it and retry (current version: {current_version})"
                ),
            )
            .with_details(serde_json::json!({ "current_version": current_version }))
            .with_reason(
                "version_conflict",
                true,
                "re-read the project or item and retry with the current version",
            ),
            E::Internal(inner) => Self::from(inner),
        }
    }
}

/// Map collaboration domain errors onto the REST contract: stable codes for the
/// conditions clients must branch on, sanitised 500 for everything else.
impl From<rg_core::collaboration::CollabError> for AppError {
    fn from(e: rg_core::collaboration::CollabError) -> Self {
        use rg_core::collaboration::CollabError as E;
        match e {
            E::NotFound(msg) => Self::NotFound(msg),
            E::BadRequest(msg) => Self::BadRequest(msg),
            E::Conflict(msg) => Self::Conflict(msg),
            E::Forbidden(msg) => Self::Forbidden(msg),
            E::SessionCredentials => Self::coded(
                StatusCode::FORBIDDEN,
                "SESSION_CREDENTIALS_INVALID",
                "invalid session credentials",
            ),
            E::SessionExpired => Self::coded(
                StatusCode::CONFLICT,
                "SESSION_EXPIRED",
                "session has ended or expired",
            ),
            E::VersionConflict { current_version } => Self::coded(
                StatusCode::CONFLICT,
                "VERSION_CONFLICT",
                "the object was modified; re-read it and retry",
            )
            .with_details(serde_json::json!({ "current_version": current_version })),
            E::IdempotencyKeyReused => Self::coded(
                StatusCode::CONFLICT,
                "IDEMPOTENCY_KEY_REUSED",
                "the client id was already used with a different payload",
            ),
            E::CodedConflict {
                code,
                message,
                details,
            } => {
                let err = Self::coded(StatusCode::CONFLICT, code, message);
                match details {
                    Some(details) => err.with_details(details),
                    None => err,
                }
            }
            E::Internal(inner) => Self::from(inner),
        }
    }
}

#[cfg(test)]
mod classification_tests {
    use super::*;
    use anyhow::Context as _;
    use rg_core::error::CoreError;

    #[test]
    fn domain_errors_keep_their_status_through_anyhow() {
        let widened: anyhow::Result<()> = Err(anyhow::Error::from(CoreError::not_found("x")));
        let err = AppError::from(widened.context("while loading").unwrap_err());
        assert_eq!(err.status(), StatusCode::NOT_FOUND);

        let err = AppError::from(anyhow::Error::from(CoreError::forbidden("no")));
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        let err = AppError::from(anyhow::Error::from(CoreError::conflict("dup")));
        assert_eq!(err.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn wrapped_internal_unwraps_to_the_inner_category() {
        let nested = CoreError::Internal(anyhow::Error::from(CoreError::invalid_input("bad")));
        assert_eq!(AppError::from(nested).status(), StatusCode::BAD_REQUEST);
    }

    /// A service-chosen code is what the client branches on, so it must survive
    /// the anyhow wrapper with its status unchanged — including when the engine
    /// (`api/ci.rs::engine_error`) re-raises it.
    #[test]
    fn coded_domain_errors_keep_their_code_and_status() {
        let err = AppError::from(anyhow::Error::from(CoreError::coded(
            409,
            "CI_QUOTA_CONCURRENCY",
            "agent has too many active pipelines",
        )));
        assert_eq!(err.status(), StatusCode::CONFLICT);
        assert_eq!(err.code(), "CI_QUOTA_CONCURRENCY");
    }

    #[test]
    fn unrelated_anyhow_errors_are_still_sanitised_500s() {
        let err = AppError::from(anyhow::anyhow!("open /srv/secret/path failed"));
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
