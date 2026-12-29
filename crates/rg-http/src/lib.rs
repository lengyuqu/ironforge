//! IronForge HTTP server implementation using Axum.
//!
//! Provides:
//!  - Git Smart HTTP protocol endpoints (`/git/...`)
//!  - REST API (`/api/v1/...`)
//!  - Health check (`/health`)
//!  - TLS/HTTPS support (rustls)
//!  - API pagination

pub mod api;
pub mod body_reader;
pub mod error;
pub mod git_v2;
pub mod idempotency;
pub mod instance;
pub mod metrics;
pub mod middleware;
pub mod oci;
pub mod openapi;
pub mod pagination;
pub mod rate_limit;
pub mod redact;
pub mod security;
pub mod ws;

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{Extension, Query, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use rg_core::package_registry::oci::OciStorage;
use rg_git::{protocol::receive_pack::RefUpdate, ref_updates::RefUpdateGuard};
use sea_orm::DatabaseConnection;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower_http::cors::CorsLayer;
use tower_http::limit::RequestBodyLimitLayer;

// gix is used via `gix::open()` etc. — crate available at crate root
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;

/// Maximum size of a git push/fetch request body.
///
/// This bounds the streamed pack; it is not a per-object limit.
const MAX_GIT_BODY_BYTES: usize = 4 * 1024 * 1024 * 1024;

/// Build a restrictive CORS layer.
///
/// If `IRONFORGE_CORS_ORIGINS` is set (comma-separated URLs), only those
/// origins are allowed. Otherwise, all origins are reflected (for development
/// convenience) with a warning logged.
///
/// Replaces `CorsLayer::permissive()` — restricts allowed methods and headers
/// to only what IronForge needs.
/// Test-only access to the default CORS policy.
#[doc(hidden)]
pub fn test_cors_layer() -> CorsLayer {
    build_cors_layer()
}

fn build_cors_layer() -> CorsLayer {
    use std::time::Duration;

    let methods = [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::DELETE,
        Method::PATCH,
        Method::OPTIONS,
    ];

    let headers_list = [header::AUTHORIZATION, header::CONTENT_TYPE, header::ACCEPT];

    match std::env::var("IRONFORGE_CORS_ORIGINS") {
        Ok(origins_str) if !origins_str.is_empty() => {
            let origins: Vec<HeaderValue> = origins_str
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .filter_map(|s| HeaderValue::from_str(s).ok())
                .collect();

            if origins.is_empty() {
                tracing::warn!(
                    "IRONFORGE_CORS_ORIGINS set but no valid origins parsed — CORS disabled"
                );
                CorsLayer::new()
                    .allow_methods(methods)
                    .allow_headers(headers_list)
            } else {
                tracing::info!(origins = ?origins, "CORS: allowing configured origins");
                CorsLayer::new()
                    .allow_origin(origins)
                    .allow_methods(methods)
                    .allow_headers(headers_list)
                    .allow_credentials(true)
                    .max_age(Duration::from_secs(3600))
            }
        }
        _ => {
            // SECURITY: never reflect an arbitrary `Origin` while also allowing
            // credentials. Doing so lets any website issue authenticated
            // cross-origin requests with the victim's session cookie
            // (a CSRF/credential-leak primitive).
            //
            // The SPA is served from this same origin, so it needs no CORS at
            // all. Deployments with a separately hosted frontend must set
            // `IRONFORGE_CORS_ORIGINS` to the browser origin.
            tracing::warn!(
                "IRONFORGE_CORS_ORIGINS not set — cross-origin browser requests are refused. \
                 Set it to your frontend origin if it is hosted separately."
            );
            CorsLayer::new()
                .allow_methods(methods)
                .allow_headers(headers_list)
                .max_age(Duration::from_secs(3600))
        }
    }
}

/// Shared application state injected into every Axum handler via `State<AppState>`.
#[derive(Clone)]
pub struct AppState {
    pub repo_root: Arc<PathBuf>,
    pub db: DatabaseConnection,
    pub jwt_secret: Arc<String>,
    pub docker_enabled: bool,
    pub external_runners: bool,
    /// Whether CI jobs without an `image` may run directly on the host.
    /// Refused by default; see `rg_core::ci::TriggerPipelineParams`.
    pub allow_host_execution: bool,
    pub rate_limiter: rate_limit::RateLimiter,
    pub notification_hub: ws::NotificationHub,
    pub smtp_config: Option<rg_core::email::SmtpConfig>,
    /// Backend-neutral durable object storage.
    pub blob_storage: Arc<dyn rg_core::blob_storage::BlobStorage>,
    pub oci_storage: Arc<OciStorage>,
    pub log_write_queue: rg_core::ci::log_write_queue::LogWriteQueue,
    /// External-facing base URL for SSO callbacks (None = detect from request).
    pub external_url: Option<String>,
    /// CI job timeout in seconds.
    pub job_timeout_secs: u64,
    /// CI engine (M-14: trait object decouples rg-http from rg-ci).
    pub ci_engine: Arc<dyn rg_core::ci::CiTrigger + Send + Sync>,
}

/// HTTP server configuration.
pub struct HttpServerConfig {
    /// Address to listen on (e.g., "0.0.0.0:8080").
    pub listen_addr: String,
    /// Root directory for git repositories.
    pub repo_root: PathBuf,
    /// Database connection.
    pub db: DatabaseConnection,
    /// JWT secret key.
    pub jwt_secret: String,
    /// Whether Docker runner is enabled for CI jobs.
    pub docker_enabled: bool,
    /// Whether to use external runners instead of embedded runner for CI.
    pub external_runners: bool,
    /// Whether CI jobs without an `image` may run directly on the host.
    pub allow_host_execution: bool,
    /// Rate limit: max requests per window (0 = disabled).
    pub rate_limit_max: u32,
    /// Rate limit: window duration in seconds.
    pub rate_limit_window_secs: u64,
    /// Proxy source IPs whose forwarding headers are trusted for rate limiting.
    pub rate_limit_trusted_proxies: Vec<IpAddr>,
    /// SMTP configuration for email notifications (None = disabled).
    pub smtp_config: Option<rg_core::email::SmtpConfig>,
    /// OCI container registry storage path. None = use {repo_root}/oci.
    pub oci_storage_path: Option<PathBuf>,
    /// S3-compatible object storage for LFS/packages/artifacts/attachments.
    /// `None` keeps the local directory backend under `repo_root`.
    pub s3_storage: Option<rg_core::blob_storage::S3Config>,
    /// TLS configuration: (cert_path, key_path). None = HTTP only.
    pub tls_config: Option<(PathBuf, PathBuf)>,
    /// External-facing base URL (e.g., "https://git.example.com").
    /// Used for SSO callbacks. Defaults to http://localhost:{port}.
    pub external_url: Option<String>,
    /// CI job timeout in seconds (default: 3600).
    pub job_timeout_secs: u64,
    /// CI engine implementation (M-14: injected from rg-cli, decouples rg-http from rg-ci).
    pub ci_engine: Arc<dyn rg_core::ci::CiTrigger + Send + Sync>,
}

/// Start the HTTP server and run forever.
pub async fn run(config: HttpServerConfig) -> Result<()> {
    run_with_state(config, |_| {}).await
}

/// Start the HTTP server and pass the initialized state to a companion transport.
pub async fn run_with_state(
    config: HttpServerConfig,
    on_state: impl FnOnce(AppState) + Send,
) -> Result<()> {
    let rate_limiter = rate_limit::RateLimiter::with_trusted_proxies(
        config.rate_limit_max,
        config.rate_limit_window_secs,
        config.rate_limit_trusted_proxies,
    );
    rate_limiter.spawn_cleanup_task();

    let notification_hub = ws::NotificationHub::new();

    // ── Initialize Prometheus metrics registry ──────────────────
    if let Err(e) = metrics::init_registry() {
        tracing::warn!("metrics init failed: {e}");
    }

    // Object storage: S3 when configured, a directory otherwise. Failing to
    // construct the S3 backend is fatal rather than a silent fallback — writing
    // half the blobs to a local disk nobody will back up is worse than not
    // starting.
    let blob_storage: Arc<dyn rg_core::blob_storage::BlobStorage> = match config.s3_storage.as_ref()
    {
        Some(s3) => {
            let storage = rg_core::blob_storage::S3BlobStorage::new(s3)
                .map_err(|e| anyhow::anyhow!("S3 blob storage is misconfigured: {e}"))?;
            tracing::info!(
                endpoint = %s3.endpoint,
                bucket = %s3.bucket,
                "blob storage: s3"
            );
            Arc::new(storage)
        }
        None => {
            tracing::info!(root = %config.repo_root.display(), "blob storage: local");
            Arc::new(rg_core::blob_storage::LocalBlobStorage::new(
                config.repo_root.clone(),
            ))
        }
    };
    let oci_storage = if let Some(path) = config.oci_storage_path.as_ref() {
        tracing::warn!(
            path = %path.display(),
            "dedicated OCI storage path uses the local compatibility backend"
        );
        Arc::new(OciStorage::new(path))
    } else {
        Arc::new(OciStorage::from_backend(
            blob_storage.clone(),
            config.repo_root.join("_oci_uploads"),
        ))
    };

    // Clone DB before it moves into state
    let watchdog_db = config.db.clone();
    let log_queue_db = config.db.clone();

    // Secret scans run inside `rg-git`, which has no database: install the
    // process-wide sink once at startup so their audit events can be persisted
    // by the receive-pack path (see `SecretScanAudit`). Tests that build an
    // `AppState` directly get it lazily from `SecretScanAudit::begin` instead.
    install_secret_scan_sink();

    let state = AppState {
        repo_root: Arc::new(config.repo_root),
        db: config.db,
        jwt_secret: Arc::new(config.jwt_secret),
        docker_enabled: config.docker_enabled,
        external_runners: config.external_runners,
        allow_host_execution: config.allow_host_execution,
        rate_limiter: rate_limiter.clone(),
        notification_hub: notification_hub.clone(),
        smtp_config: config.smtp_config,
        blob_storage,
        oci_storage,
        log_write_queue: rg_core::ci::log_write_queue::LogWriteQueue::spawn(log_queue_db),
        external_url: config.external_url,
        job_timeout_secs: config.job_timeout_secs,
        ci_engine: config.ci_engine,
    };

    let app = create_router(state.clone(), rate_limiter.clone());
    on_state(state.clone());

    tokio::spawn(rg_core::task_supervisor::supervise(
        "repo_events.cleanup",
        {
            let state = state.clone();
            move || {
                let state = state.clone();
                async move { api::repo_events::run_cleanup_loop(state).await }
            }
        },
    ));
    tokio::spawn(rg_core::task_supervisor::supervise(
        "idempotency.cleanup",
        {
            let state = state.clone();
            move || {
                let state = state.clone();
                async move { idempotency::run_cleanup_loop(state).await }
            }
        },
    ));
    tokio::spawn(rg_core::task_supervisor::supervise(
        "ci.retention_cleanup",
        {
            let state = state.clone();
            move || {
                let state = state.clone();
                async move { api::ci_retention::run_cleanup_loop(state).await }
            }
        },
    ));
    // Agent draft area (#18): close expired namespaces' gates, then delete the
    // branches whose grace period is over.
    tokio::spawn(rg_core::task_supervisor::supervise(
        "agent_drafts.cleanup",
        {
            let state = state.clone();
            move || {
                let state = state.clone();
                async move { api::drafts::run_cleanup_loop(state).await }
            }
        },
    ));
    // Webhook outbox sweep (#15, step 7): re-deliver events that were committed
    // but never handed to the delivery system. Every
    // `IRONFORGE_WEBHOOK_OUTBOX_SWEEP_SECS` (default 60, `0` disables).
    tokio::spawn(rg_core::task_supervisor::supervise(
        "webhook.outbox_sweep",
        {
            let db = state.db.clone();
            move || {
                let db = db.clone();
                async move { rg_core::webhook::outbox::run_sweep_loop(db).await }
            }
        },
    ));

    // QUEUE-001: durable background job worker (webhook/email retries,
    // periodic mirror sync).
    spawn_background_job_worker(state.clone());

    tokio::spawn(rg_core::task_supervisor::supervise(
        "repo.git_size_observation",
        {
            let db = state.db.clone();
            let root = state.repo_root.as_ref().clone();
            move || rg_core::search::git_sizes::run(db.clone(), root.clone())
        },
    ));

    // Spawn runner watchdog background task
    tokio::spawn(rg_core::task_supervisor::supervise(
        "runners.watchdog",
        move || {
            let db = watchdog_db.clone();
            async move { run_runner_watchdog(db).await }
        },
    ));

    tracing::info!("CORS permissive mode active — tighten in production");

    // ── HTTPS mode (axum-server + rustls) ──────────────────
    //
    //
    // To use TLS, you MUST use `axum_server::bind_rustls()` instead.
    //
    // Correct pattern (used below):
    //   let rustls_config = RustlsConfig::from_config(tls_config);
    //   axum_server::bind_rustls(addr, rustls_config).serve(app).await?;
    //
    // Wrong pattern (no TLS support):
    //   let listener = TcpListener::bind(addr).await?;
    //   axum::serve(listener, app).await?;  // ERROR: no TLS!
    // ── HTTPS mode (axum-server + rustls) ──────────────────
    //
    // CRITICAL: Axum TLS requires `axum-server`, NOT `axum::serve()` (踩坑经验 #2)
    //
    // `axum::serve()` only supports plain TCP (no TLS).
    // To use TLS, you MUST use `axum_server::bind_rustls()` instead.
    //
    // Correct pattern (used below):
    //   let rustls_config = RustlsConfig::from_config(tls_config);
    //   axum_server::bind_rustls(addr, rustls_config).serve(app).await?;
    //
    // Wrong pattern (no TLS support):
    //   let listener = TcpListener::bind(addr).await?;
    //   axum::serve(listener, app).await?;  // ERROR: no TLS!
    if let Some((cert_path, key_path)) = &config.tls_config {
        // ── HTTPS mode (axum-server + rustls) ──────────────────────────
        let tls_config = load_tls_config(cert_path, key_path).await?;
        let config_clone = config.listen_addr.clone();

        tracing::info!(addr = %config.listen_addr, "HTTPS server listening (TLS)");

        let app = app;
        let rustls_config = axum_server::tls_rustls::RustlsConfig::from_config(tls_config);
        // axum-server 0.8 is generic over the address type (it also serves unix
        // sockets), so the TCP address has to be named for `parse` to infer it.
        let tls_addr: std::net::SocketAddr = config_clone
            .parse()
            .with_context(|| format!("invalid TLS listen address: {}", config_clone))?;
        axum_server::bind_rustls(tls_addr, rustls_config)
            .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .context("HTTPS server error")?;
    } else {
        // ── HTTP mode ───────────────────────────────────────────────────
        let listener = tokio::net::TcpListener::bind(&config.listen_addr)
            .await
            .with_context(|| format!("failed to bind to {}", config.listen_addr))?;

        tracing::info!(addr = %config.listen_addr, "HTTP server listening");

        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .context("HTTP server error")?;
    }

    Ok(())
}

/// Load TLS certificate and private key, return a rustls ServerConfig.
async fn load_tls_config(
    cert_path: &std::path::Path,
    key_path: &std::path::Path,
) -> Result<Arc<tokio_rustls::rustls::ServerConfig>> {
    use std::io::BufReader;
    use tokio_rustls::rustls::pki_types::pem::{self, PemObject};
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use tokio_rustls::rustls::ServerConfig;

    let cert_file = std::fs::File::open(cert_path)
        .with_context(|| format!("failed to open TLS cert: {}", cert_path.display()))?;
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_reader_iter(BufReader::new(cert_file))
            .collect::<Result<Vec<_>, _>>()
            .context("failed to parse TLS certificates")?;

    let key_file = std::fs::File::open(key_path)
        .with_context(|| format!("failed to open TLS key: {}", key_path.display()))?;
    // Accepts PKCS#8, PKCS#1 (RSA) and SEC1 (EC) keys, like the first private
    // key section in the file.
    let key =
        PrivateKeyDer::from_pem_reader(BufReader::new(key_file)).map_err(|error| match error {
            pem::Error::NoItemsFound => {
                anyhow::anyhow!("no private key found in {}", key_path.display())
            }
            other => anyhow::Error::new(other).context("failed to parse TLS private key"),
        })?;

    // Name the crypto provider instead of relying on a process-wide default:
    // `ring` and `aws-lc-rs` are both compiled in (the SSH stack brings the
    // latter), so rustls cannot choose one itself and `ServerConfig::builder()`
    // panics on the first call. `ring::default_provider` is deprecated because
    // it has no post-quantum key exchange; the HTTPS listener uses aws-lc-rs.
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let server_config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("failed to select TLS protocol versions")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("failed to build TLS server config")?;

    Ok(Arc::new(server_config))
}

/// Create the Axum router for testing (no rate limiter, no static file serving).
pub fn create_router_for_test(state: AppState) -> Router {
    // The real server initializes the registry at startup; tests exercise the
    // same handlers, so they need it too (a second call is a no-op).
    let _ = metrics::init_registry();
    build_test_router(state)
}

/// Create the Axum router (Git + REST API + health).
fn create_router(state: AppState, rate_limiter: rate_limit::RateLimiter) -> Router {
    build_router(state, rate_limiter)
}

/// Shared router builder used by both production and test routers.
///
/// CRITICAL: Axum `nest()` State requirement (踩坑经验 #2)
///
/// All nested routers MUST share the same `State<AppState>` type.
/// If `git_routes` or `api_v1` use a different State type,
/// Axum will reject the route with a compile-time error.
///
/// Correct pattern (used here):
///   let git_routes = Router::new()...with_state(state.clone());
///   let api_v1 = Router::new()...with_state(state.clone());
///   Router::new().nest("/git", git_routes).nest("/api/v1", api_v1)
///
/// Wrong pattern (will not compile):
///   let git_routes = Router::new()...with_state(git_state);  // different type
///   let api_v1 = Router::new()...with_state(api_state);     // different type
///   Router::new().nest("/git", git_routes).nest("/api/v1", api_v1)  // ERROR
/// Tell the error-response scrubber which server paths must never be echoed.
fn register_sensitive_paths(state: &AppState) {
    redact::register_server_path(&state.repo_root);
    if let Ok(cwd) = std::env::current_dir() {
        redact::register_server_path(&cwd);
    }
    if let Some(home) = std::env::var_os("HOME") {
        redact::register_server_path(std::path::Path::new(&home));
    }
    redact::register_server_path(&std::env::temp_dir());
}

fn build_router(state: AppState, rate_limiter: rate_limit::RateLimiter) -> Router {
    register_sensitive_paths(&state);
    let (api_v1, git_routes) =
        build_routes(&state, Some(rate_limit::AuthLimiters::default_budget()));
    let v2_routes = build_v2_routes(&state);
    let docs_routes = build_docs_routes(&state);

    // Git push/fetch bodies are streamed now, but they still need an upper
    // bound: without one a client can stream an unbounded pack. Git clients
    // negotiate in small pkt-line requests, so this only limits the pack.
    let git_body_limit = RequestBodyLimitLayer::new(MAX_GIT_BODY_BYTES);

    Router::new()
        .nest("/git", git_routes)
        // ── Root-level Git Smart HTTP routes (standard git client format) ───
        // Git clients request /{owner}/{repo}.git/info/refs etc.
        // These must be at root level (no /git prefix) for compatibility.
        .route("/{owner}/{repo}/info/refs", get(handle_info_refs))
        .route(
            "/{owner}/{repo}/git-upload-pack",
            post(handle_git_upload_pack),
        )
        .route(
            "/{owner}/{repo}/git-receive-pack",
            post(handle_git_receive_pack),
        )
        .layer(git_body_limit)
        .nest("/api/v1", api_v1)
        .nest("/v2", v2_routes)
        // `nest("/v2", ..)` does not answer the trailing-slash form, which is
        // exactly what a Docker client probes first (`GET /v2/`). Without this
        // route the request falls through to the docs-auth layer and comes back
        // as 401 "api docs requires authentication" with a bare `Bearer`
        // challenge — no realm, so the client cannot even start the token flow.
        .route("/v2/", get(oci::api_version_check))
        .route("/health", get(health))
        .route("/metrics", get(metrics::metrics_handler))
        .merge(docs_routes)
        .merge(spa_routes(Path::new("web/build")))
        // ── Middleware layers (order: bottom-up, last .layer() runs first) ──
        .layer(axum::middleware::from_fn(
            middleware::http_metrics_middleware,
        ))
        .layer(axum::middleware::from_fn(
            security::security_headers_middleware,
        ))
        .layer(axum::middleware::from_fn(middleware::request_id_middleware))
        .layer(TraceLayer::new_for_http().make_span_with(
            |request: &axum::http::Request<axum::body::Body>| {
                let request_id = request
                    .headers()
                    .get("x-request-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-");
                tracing::info_span!(
                    "http_request",
                    method = %request.method(),
                    uri = %request.uri(),
                    status = tracing::field::Empty,
                    request_id = %request_id,
                )
            },
        ))
        .layer(build_cors_layer())
        .layer(axum::middleware::from_extractor::<
            axum::extract::ConnectInfo<std::net::SocketAddr>,
        >())
        .layer(axum::middleware::from_fn_with_state(
            rate_limiter.clone(),
            rate_limit::rate_limit_middleware,
        ))
        // Maintenance mode check (runs early, before most handlers)
        .layer(axum::middleware::from_fn(
            middleware::maintenance_middleware,
        ))
        .with_state(state)
}

/// Build OCI Distribution v2 routes (Docker/OCI container registry).
fn build_v2_routes(state: &AppState) -> Router<AppState> {
    // 10 GiB body limit for blob upload requests.
    let upload_body_limit = RequestBodyLimitLayer::new(10 * 1024 * 1024 * 1024);

    // Upload sub-router with body size limit
    let upload_routes = Router::new()
        .route("/", post(oci::start_upload))
        .route(
            "/{uuid}",
            patch(oci::chunk_upload).put(oci::complete_upload),
        )
        .layer(upload_body_limit);

    Router::new()
        // API version check
        .route("/", get(oci::api_version_check))
        // Token authentication
        .route("/auth/token", get(oci::get_token))
        // Tags
        .route("/{owner}/{repo}/tags/list", get(oci::list_tags))
        // Manifests
        .route(
            "/{owner}/{repo}/manifests/{reference}",
            get(oci::get_manifest)
                .head(oci::head_manifest)
                .put(oci::put_manifest),
        )
        // Blobs
        .route(
            "/{owner}/{repo}/blobs/{digest}",
            get(oci::get_blob).head(oci::head_blob),
        )
        // Uploads (with body size limit)
        .route(
            "/{owner}/{repo}/blobs/uploads/",
            post(oci::start_upload).layer(upload_body_limit),
        )
        .nest("/{owner}/{repo}/blobs/uploads", upload_routes)
        .with_state(state.clone())
}

/// Build API docs routes with authentication required.
fn build_docs_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/api-docs/openapi.json", get(openapi_handler))
        .route("/api-docs", get(swagger_ui_root_handler))
        .route("/api-docs/", get(swagger_ui_root_handler))
        .route("/api-docs/{*tail}", get(swagger_ui_handler))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            docs_auth_middleware,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            pat_auth_middleware,
        ))
        .with_state(state.clone())
}

/// Build route definitions (shared between production and test routers).
fn build_routes(
    state: &AppState,
    auth_limiters: Option<rate_limit::AuthLimiters>,
) -> (Router<AppState>, Router<AppState>) {
    // ── Git Smart HTTP routes ──────────────────────────────────────────────
    let git_routes = Router::new()
        .route("/{owner}/{repo}/info/refs", get(handle_info_refs))
        .route(
            "/{owner}/{repo}/git-upload-pack",
            post(handle_git_upload_pack),
        )
        .route(
            "/{owner}/{repo}/git-receive-pack",
            post(handle_git_receive_pack),
        );

    // Runner routes that require authentication (single middleware layer)
    let runners_auth = Router::new()
        .route("/runners/{id}/heartbeat", post(api::runners::heartbeat))
        .route("/runners/{id}/deregister", post(api::runners::deregister))
        .route("/runners/{id}/jobs/poll", get(api::runners::poll_job))
        .route(
            "/runners/{id}/jobs/{job_id}/start",
            post(api::runners::start_job).get(api::runners::job_execution_status),
        )
        .route(
            "/runners/{id}/jobs/{job_id}/log",
            post(api::runners::upload_log),
        )
        .route(
            "/runners/{id}/jobs/{job_id}/workspace",
            get(api::runners::download_workspace),
        )
        .route(
            "/runners/{id}/jobs/{job_id}/cache",
            get(api::runners::download_cache)
                .put(api::runners::upload_cache)
                .layer(RequestBodyLimitLayer::new(1024 * 1024 * 1024)),
        )
        .route(
            "/runners/{id}/jobs/{job_id}/finish",
            post(api::runners::finish_job),
        )
        .route(
            "/runners/{id}/jobs/{job_id}/artifacts",
            post(api::artifacts::upload_artifact),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            api::runners::authenticate_runner,
        ))
        .with_state(state.clone());

    // ── Credential endpoints: stricter, always-on limiter ─────────────────
    // Layered per-route rather than globally so ordinary API traffic keeps
    // using the configurable global limiter. These are the credential and
    // account-recovery surface: they must be throttled even when
    // `--rate-limit-max` is left at its disabled default, otherwise
    // registration spam and password guessing run unbounded.
    //
    // Registration and credentials use separate buckets because a team behind
    // one NAT egress IP legitimately provisions many accounts, while login is
    // the brute-force target. `None` (test routers) wires the routes without
    // any limiter — integration tests create dozens of users from 127.0.0.1.
    let registration_routes = Router::new().route("/users/register", post(api::users::register));
    let grants = axum::Extension(api::device::Grants::default());
    let credential_routes = Router::new()
        .route(
            "/oauth/device/code",
            post(api::device::start).layer(grants.clone()),
        )
        .route(
            "/oauth/device/confirm",
            post(api::device::confirm).layer(grants.clone()),
        )
        .route("/users/login", post(api::users::login))
        .route("/users/forgot-password", post(api::users::forgot_password))
        .route("/users/reset-password", post(api::users::reset_password));

    let auth_routes = match auth_limiters {
        Some(limiters) => registration_routes
            .route_layer(axum::middleware::from_fn_with_state(
                limiters.registration,
                rate_limit::auth_rate_limit_middleware,
            ))
            .merge(
                credential_routes.route_layer(axum::middleware::from_fn_with_state(
                    limiters.credentials,
                    rate_limit::auth_rate_limit_middleware,
                )),
            ),
        None => registration_routes.merge(credential_routes),
    };

    // ── REST API routes ───────────────────────────────────────────────────
    let api_v1 = Router::new()
        .merge(auth_routes)
        // A legitimate poller must not exhaust the login budget. Each device
        // has its own enforced polling interval and a high-entropy secret.
        .route("/oauth/token", post(api::device::exchange).layer(grants))
        // Users
        .route("/users/logout", post(api::users::logout))
        .route("/users/me", get(api::users::me))
        .route("/users/me/credential", get(api::credentials::credential))
        .route("/users/me/work", get(api::dashboard::my_work))
        .route("/users/me/work-items", get(api::dashboard::work_items))
        .route("/users/me/milestones", get(api::dashboard::my_milestones))
        .route("/users/me/repositories", get(api::dashboard::my_repositories))
        .route(
            "/projects/capabilities/organization",
            get(api::project_organizations::capabilities),
        )
        .route("/projects/{id}/roles", get(api::project_organizations::list_roles))
        .route(
            "/projects/{id}/roles/{member}",
            put(api::project_organizations::put_role).delete(api::project_organizations::delete_role),
        )
        .route(
            "/projects/links/{kind}/{object_id}",
            get(api::project_organizations::object_links),
        )
        .route(
            "/projects/{id}/fields",
            get(api::project_planning::list_fields).post(api::project_planning::create_field),
        )
        .route(
            "/projects/{id}/fields/{key}",
            patch(api::project_planning::edit_field).delete(api::project_planning::remove_field),
        )
        .route(
            "/projects/{id}/iterations",
            get(api::project_planning::list_iterations).post(api::project_planning::create_iteration),
        )
        .route(
            "/projects/{id}/iterations/{iteration_id}",
            patch(api::project_planning::edit_iteration).delete(api::project_planning::remove_iteration),
        )
        .route(
            "/projects/{id}/items/{item_id}/planning",
            patch(api::project_planning::update_planning),
        )
        .route(
            "/projects/{id}/drafts",
            get(api::project_drafts::list_drafts).post(api::project_drafts::create_draft),
        )
        .route(
            "/projects/{id}/drafts/{draft_id}",
            get(api::project_drafts::get_draft).patch(api::project_drafts::update_draft),
        )
        .route("/projects/{id}/drafts/{draft_id}/convert", post(api::project_drafts::convert_draft))
        .route("/projects/copy", post(api::project_drafts::copy_structure))
        .route("/projects/deleted", get(api::project_lifecycle::list_deleted))
        .route("/projects/{id}/restore", post(api::project_lifecycle::restore_project))
        .route("/projects/{id}/template", put(api::project_lifecycle::set_template))
        .route(
            "/projects/{id}/links",
            get(api::project_lifecycle::list_links)
                .put(api::project_lifecycle::add_link)
                .delete(api::project_lifecycle::remove_link),
        )
        // Personal cross-repository projects
        .route(
            "/projects",
            get(api::projects::list_projects).post(api::projects::create_project),
        )
        .route(
            "/projects/{id}",
            get(api::projects::get_project)
                .patch(api::projects::update_project)
                .delete(api::project_lifecycle::delete_project),
        )
        .route("/projects/{id}/close", post(api::projects::close_project))
        .route("/projects/{id}/reopen", post(api::projects::reopen_project))
        .route(
            "/projects/{id}/items",
            get(api::projects::list_project_items).post(api::projects::add_project_item),
        )
        .route(
            "/projects/{id}/items/{item_id}",
            get(api::projects::get_project_item)
                .patch(api::projects::update_project_item)
                .delete(api::projects::remove_project_item),
        )
        .route("/users/{username}", get(api::users::get_user))
        // Handshake endpoints a Gitea client calls before anything else.
        .route("/version", get(api::gitea_compat::version))
        .route("/settings/api", get(api::gitea_compat::api_settings))
        .route("/settings/ui", get(api::gitea_compat::ui_settings))
        .route("/user", get(api::users::me))
        // PAT
        .route(
            "/users/tokens",
            get(api::users::list_tokens).post(api::users::create_token),
        )
        .route("/users/tokens/{id}", delete(api::users::delete_token))
        // Agent accounts owned by the caller
        .route(
            "/agents",
            get(api::agents::list_agents).post(api::agents::create_agent),
        )
        .route(
            "/agents/{username}",
            get(api::agents::get_agent)
                .patch(api::agents::update_agent)
                .delete(api::agents::delete_agent),
        )
        .route(
            "/agents/{username}/tokens",
            get(api::agents::list_agent_tokens).post(api::agents::create_agent_token),
        )
        .route(
            "/agents/{username}/tokens/{id}",
            delete(api::agents::delete_agent_token),
        )
        // SSH keys
        .route(
            "/users/ssh-keys",
            get(api::ssh_keys::list_ssh_keys).post(api::ssh_keys::create_ssh_key),
        )
        .route(
            "/users/ssh-keys/{id}",
            delete(api::ssh_keys::delete_ssh_key),
        )
        .route(
            "/repos/{owner}/{name}/keys",
            get(api::deploy_keys::list_deploy_keys).post(api::deploy_keys::create_deploy_key),
        )
        .route(
            "/repos/{owner}/{name}/keys/{id}",
            delete(api::deploy_keys::delete_deploy_key),
        )
        // MFA
        .route("/users/mfa/setup", post(api::mfa::setup_mfa))
        .route("/users/mfa/enable", post(api::mfa::enable_mfa))
        .route("/users/mfa/verify", post(api::mfa::verify_mfa))
        .route("/users/mfa/backup", get(api::mfa::get_backup_codes))
        .route("/users/mfa/disable", post(api::mfa::disable_mfa))
        // SSO
        .route("/auth/sso/providers", get(api::sso::list_providers))
        .route(
            "/auth/sso/accounts",
            get(api::sso::list_linked_accounts),
        )
        .route("/auth/sso/{slug}", get(api::sso::authorize))
        .route("/auth/sso/{slug}/callback", get(api::sso::callback))
        .route("/auth/sso/{slug}/refresh", post(api::sso::refresh_token))
        .route(
            "/auth/sso/{slug}/unlink",
            delete(api::sso::unlink_oauth_account),
        )
        // Repos
        .route("/repos", post(api::repos::create_repo))
        // Template listing & explore (must be before /repos/{owner} to avoid route conflict)
        .route(
            "/repos/templates/gitignores",
            get(api::repos::list_gitignore_templates),
        )
        .route(
            "/repos/templates/gitignores/{key}",
            get(api::repos::get_gitignore_template),
        )
        .route(
            "/repos/templates/licenses",
            get(api::repos::list_license_templates),
        )
        .route(
            "/repos/templates/licenses/{key}",
            get(api::repos::get_license_template),
        )
        .route(
            "/repos/templates/readmes",
            get(api::repos::list_readme_templates),
        )
        .route("/repos/templates/labels", get(api::repos::list_label_sets))
        .route(
            "/repos/templates/available",
            get(api::repos::list_available_templates),
        )
        .route("/repos/explore", get(api::repos::explore))
        .route("/repos/{owner}", get(api::repos::list_repos))
        .route("/repos/{owner}/{name}", get(api::repos::get_repo).patch(api::repos::update_repo_settings))
        .route(
            "/repos/{owner}/{name}/template",
            put(api::repos::set_repo_template),
        )
        .route(
            "/repos/{owner}/{name}/rename",
            post(api::repos::rename_repo),
        )
        .route(
            "/repos/{owner}/{name}/archive",
            post(api::repos::archive_repo),
        )
        .route(
            "/repos/{owner}/{name}/unarchive",
            post(api::repos::unarchive_repo),
        )
        // Milestones (before issues to avoid routing conflicts)
        .route(
            "/repos/{owner}/{name}/milestones",
            get(api::issues::list_milestones).post(api::issues::create_milestone),
        )
        .route(
            "/repos/{owner}/{name}/milestones/{id}",
            get(api::issues::get_milestone)
                .patch(api::issues::update_milestone)
                .delete(api::issues::delete_milestone),
        )
        // Labels
        .route(
            "/repos/{owner}/{name}/labels",
            get(api::labels::list_labels).post(api::labels::create_label),
        )
        .route(
            "/repos/{owner}/{name}/labels/{id}",
            get(api::labels::get_label)
                .patch(api::labels::update_label)
                .delete(api::labels::delete_label),
        )
        // Issues
        .route(
            "/repos/{owner}/{name}/issue_templates",
            get(api::issues::list_issue_templates),
        )
        .route(
            "/repos/{owner}/{name}/issue_config",
            get(api::issues::get_issue_config),
        )
        .route(
            "/repos/{owner}/{name}/issue_config/validate",
            get(api::issues::validate_issue_config),
        )
        .route(
            "/repos/{owner}/{name}/pull_request_template",
            get(api::issues::get_pull_request_template),
        )
        .route(
            "/repos/{owner}/{name}/write-receipts/{operation}/{operation_id}",
            get(api::write_recovery::receipt),
        )
        .route(
            "/repos/{owner}/{name}/issues",
            get(api::issues::list_issues).post(api::issues::create_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/deleted",
            get(api::issue_lifecycle::list_deleted),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/lifecycle",
            get(api::issue_lifecycle::get).put(api::issue_lifecycle::set),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}",
            get(api::issues::get_issue).patch(api::issues::update_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/reopen",
            post(api::issues::reopen_with_comment),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/close",
            post(api::issues::close_issue_with_metadata),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/relations",
            axum::routing::get(api::issue_relations::list_relations),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/parent",
            axum::routing::put(api::issue_relations::set_parent)
                .delete(api::issue_relations::clear_parent),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/dependencies",
            axum::routing::post(api::issue_relations::add_dependency),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/dependencies/{issue_number}",
            axum::routing::delete(api::issue_relations::remove_dependency),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/pin",
            axum::routing::post(api::issues::pin_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/unpin",
            axum::routing::post(api::issues::unpin_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/lock",
            axum::routing::post(api::issues::lock_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/unlock",
            axum::routing::post(api::issues::unlock_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/transfer",
            axum::routing::post(api::issues::transfer_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/develop",
            axum::routing::post(api::issues::develop_issue),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/branches",
            get(api::issues::list_issue_develop),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/labels",
            get(api::issues::get_issue_labels),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/assignees",
            get(api::issues::list_issue_assignees).put(api::issues::set_issue_assignees),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/comments",
            get(api::issues::list_comments).post(api::issues::add_comment),
        )
        .route(
            "/repos/{owner}/{name}/issues/comments/{comment_id}",
            patch(api::issues::update_comment).delete(api::issues::delete_comment),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/reactions",
            get(api::issues::list_issue_reactions)
                .post(api::issues::add_issue_reaction)
                .delete(api::issues::remove_issue_reaction),
        )
        .route(
            "/repos/{owner}/{name}/issues/comments/{comment_id}/reactions",
            get(api::issues::list_comment_reactions)
                .post(api::issues::add_comment_reaction)
                .delete(api::issues::remove_comment_reaction),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/artifacts",
            get(api::issue_artifacts::list).post(api::issue_artifacts::create),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}",
            get(api::issue_artifacts::view)
                .patch(api::issue_artifacts::edit)
                .delete(api::issue_artifacts::delete),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}/history",
            get(api::issue_artifacts::history),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}/restore",
            post(api::issue_artifacts::restore),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}/restore-version",
            post(api::issue_artifacts::restore_version),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/assets",
            get(api::attachments::list_issue_attachments)
                .post(api::attachments::create_issue_attachment)
                .layer(RequestBodyLimitLayer::new(101 * 1024 * 1024)),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/assets/{attachment_id}",
            get(api::attachments::get_issue_attachment)
                .delete(api::attachments::delete_issue_attachment),
        )
        .route(
            "/repos/{owner}/{name}/issues/comments/{comment_id}/assets",
            get(api::attachments::list_issue_comment_attachments)
                .post(api::attachments::create_issue_comment_attachment)
                .layer(RequestBodyLimitLayer::new(101 * 1024 * 1024)),
        )
        .route(
            "/repos/{owner}/{name}/issues/comments/{comment_id}/assets/{attachment_id}",
            get(api::attachments::get_issue_comment_attachment)
                .delete(api::attachments::delete_issue_comment_attachment),
        )
        // Pull Requests
        .route(
            "/repos/{owner}/{name}/review-requests",
            get(api::dashboard::repo_review_requests),
        )
        .route(
            "/repos/{owner}/{name}/pulls",
            get(api::pulls::list_prs).post(api::pulls::create_pr),
        )
        .route(
            "/repos/{owner}/{name}/pulls/compare",
            get(api::pulls::compare_branches),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/pipelines",
            get(api::ci::list_pull_pipelines),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}",
            get(api::pulls::get_pr).patch(api::pulls::update_pr),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reopen",
            post(api::pulls::reopen_with_comment),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/close",
            post(api::pulls::close_with_comment),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/lock",
            put(api::pulls::lock_discussion).delete(api::pulls::unlock_discussion),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/assets",
            get(api::attachments::list_pull_request_attachments)
                .post(api::attachments::create_pull_request_attachment)
                .layer(RequestBodyLimitLayer::new(101 * 1024 * 1024)),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/assets/{attachment_id}",
            get(api::attachments::get_pull_request_attachment)
                .delete(api::attachments::delete_pull_request_attachment),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reviews/{review_id}/assets",
            get(api::attachments::list_pr_review_attachments)
                .post(api::attachments::create_pr_review_attachment)
                .layer(RequestBodyLimitLayer::new(101 * 1024 * 1024)),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reviews/{review_id}/assets/{attachment_id}",
            get(api::attachments::get_pr_review_attachment)
                .delete(api::attachments::delete_pr_review_attachment),
        )
        .route(
            "/repos/{owner}/{name}/pulls/comments/{comment_id}/assets",
            get(api::attachments::list_review_comment_attachments)
                .post(api::attachments::create_review_comment_attachment)
                .layer(RequestBodyLimitLayer::new(101 * 1024 * 1024)),
        )
        .route(
            "/repos/{owner}/{name}/pulls/comments/{comment_id}/assets/{attachment_id}",
            get(api::attachments::get_review_comment_attachment)
                .delete(api::attachments::delete_review_comment_attachment),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/export",
            get(api::pr_export::export_pr),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/diff",
            get(api::pulls::get_diff),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/commits",
            get(api::pr_commits::get_pr_commits),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/merge",
            post(api::pulls::merge_pr),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/merge-readiness",
            get(api::pull_readiness::get_merge_readiness),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/maintainer-edit",
            patch(api::fork_pr_edit::update),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/update-branch",
            post(api::pull_readiness::update_branch),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/auto-merge",
            put(api::pulls::enable_auto_merge).delete(api::pulls::disable_auto_merge),
        )
        .route(
            "/repos/{owner}/{name}/merge-queue",
            get(api::pulls::list_merge_queue),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/merge-queue",
            put(api::pulls::enqueue_merge_queue).delete(api::pulls::cancel_merge_queue),
        )
        // PR Reviews
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reviews",
            get(api::reviews::list_reviews).post(api::reviews::submit_review),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reviews/{id}",
            get(api::reviews::get_review)
                .patch(api::reviews::update_pr_comment)
                .delete(api::reviews::delete_pr_comment),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reviews/{id}/dismiss",
            post(api::reviews::dismiss_review),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/comments",
            get(api::reviews::list_review_comments).post(api::reviews::create_review_comment),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/timeline",
            get(api::reviews::get_review_timeline),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/labels",
            get(api::pr_collab::list_pr_labels).post(api::pr_collab::add_pr_labels),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/labels/{label}",
            delete(api::pr_collab::remove_pr_label),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/assignees",
            get(api::pr_collab::list_pr_assignees).post(api::pr_collab::add_pr_assignees),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/assignees/{username}",
            delete(api::pr_collab::remove_pr_assignee),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/comments/{id}/resolution",
            patch(api::reviews::set_thread_resolution),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/comments/{id}/suggestion/apply",
            post(api::reviews::apply_review_suggestion),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/suggestions/apply",
            post(api::reviews::apply_review_suggestions),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/suggestions/preview",
            post(api::reviews::preview_review_suggestions),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reviewers",
            get(api::reviews::list_requested_reviewers).post(api::reviews::request_reviewer),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/reviewers/{username}",
            delete(api::reviews::remove_requested_reviewer),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/team-reviewers",
            post(api::team_reviewers::request_team_reviewer),
        )
        .route(
            "/repos/{owner}/{name}/pulls/{number}/team-reviewers/{organization}/{team}",
            delete(api::team_reviewers::remove_team_reviewer),
        )
        // Wiki
        .route(
            "/repos/{owner}/{name}/wiki",
            get(api::wiki::list_pages).post(api::wiki::create_page),
        )
        .route(
            "/repos/{owner}/{name}/wiki/{title}",
            get(api::wiki::get_page)
                .patch(api::wiki::update_page)
                .delete(api::wiki::delete_page),
        )
        .route(
            "/repos/{owner}/{name}/wiki/{title}/history",
            get(api::wiki::list_revisions),
        )
        .route(
            "/repos/{owner}/{name}/wiki/{title}/revisions/{rev_id}",
            get(api::wiki::get_revision),
        )
        // LFS (body size limit for object uploads: 10 GiB)
        .route(
            "/repos/{owner}/{name}/lfs/objects/batch",
            post(api::lfs::batch),
        )
        .route(
            "/repos/{owner}/{name}/lfs/objects/{oid}",
            get(api::lfs::download_object)
                .put(api::lfs::upload_object)
                .layer(RequestBodyLimitLayer::new(10 * 1024 * 1024 * 1024)),
        )
        // Webhooks
        .route(
            "/repos/{owner}/{name}/hooks",
            get(api::webhooks::list_webhooks).post(api::webhooks::create_webhook),
        )
        .route(
            "/repos/{owner}/{name}/hooks/{id}",
            get(api::webhooks::get_webhook)
                .patch(api::webhooks::update_webhook)
                .delete(api::webhooks::delete_webhook),
        )
        .route("/repos/{owner}/{name}/hooks/{id}/test", post(api::webhooks::test_delivery))
        .route(
            "/repos/{owner}/{name}/hooks/{id}/deliveries",
            get(api::webhooks::list_deliveries),
        )
        .route(
            "/repos/{owner}/{name}/hooks/{id}/deliveries/{delivery_id}/redeliver",
            post(api::webhooks::redeliver),
        )
        // CI/CD Pipelines
        // Workflow definitions: what the repository declares, not what ran.
        .route(
            "/repos/{owner}/{name}/workflows",
            get(api::workflows::list_workflows),
        )
        .route(
            "/repos/{owner}/{name}/workflows/{workflow_id}",
            get(api::workflows::get_workflow),
        )
        .route(
            "/repos/{owner}/{name}/workflows/{workflow_id}/enabled",
            put(api::workflows::enable_workflow).delete(api::workflows::disable_workflow),
        )
        .route(
            "/repos/{owner}/{name}/workflows/{workflow_id}/dispatches",
            post(api::workflows::dispatch_workflow),
        )
        .route(
            "/repos/{owner}/{name}/pipelines",
            get(api::ci::list_pipelines).post(api::ci::trigger_pipeline),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}",
            get(api::ci::get_pipeline).delete(api::ci::delete_pipeline),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/retry",
            post(api::ci::retry_pipeline),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/retry-debug",
            post(api::ci::retry_pipeline_debug),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/cancel",
            post(api::ci::cancel_pipeline),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}",
            get(api::ci::get_job),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}/log",
            get(api::ci_feedback::get_job_log),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/wait",
            get(api::ci_feedback::wait_pipeline),
        )
        .route(
            "/repos/{owner}/{name}/events",
            get(api::repo_events::list_events),
        )
        // Same-account multi-agent collaboration
        .route(
            "/repos/{owner}/{name}/collaboration/search",
            get(api::collab_search::search),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/sessions",
            get(api::collab_sessions::list_sessions).post(api::collab_sessions::create_session),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/sessions/{id}/heartbeat",
            post(api::collab_sessions::heartbeat),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/sessions/{id}/end",
            post(api::collab_sessions::end_session),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks",
            get(api::collab_tasks::list_tasks).post(api::collab_tasks::create_task),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}",
            get(api::collab_tasks::get_task).patch(api::collab_tasks::update_task),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/messages",
            get(api::collab_messages::list_messages).post(api::collab_messages::send_message),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/read",
            put(api::collab_messages::mark_read),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/handoffs",
            get(api::collab_handoffs::list_handoffs).post(api::collab_handoffs::create_handoff),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/handoffs/{id}/accept",
            post(api::collab_handoffs::accept_handoff),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/handoffs/{id}/cancel",
            post(api::collab_handoffs::cancel_handoff),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/inbox",
            get(api::collab_inbox::session_inbox),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/inbox/user",
            get(api::collab_inbox::user_inbox),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/inbox/read",
            put(api::collab_inbox::mark_session_read),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/inbox/user/read",
            put(api::collab_inbox::mark_user_read),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/deletion-impact",
            get(api::collab_retention::repo_deletion_impact),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/rules",
            get(api::collab_rules::get_rules),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/takeovers",
            get(api::collab_takeovers::list_takeovers).post(api::collab_takeovers::claim_task),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/dependencies",
            get(api::collab_dependencies::list_dependencies)
                .post(api::collab_dependencies::add_dependency),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/dependencies/{depends_on_id}",
            delete(api::collab_dependencies::remove_dependency),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/completion-status",
            get(api::collab_tasks::get_completion_status),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/reassign",
            post(api::collab_takeovers::reassign_task),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/questions",
            get(api::collab_questions::list_questions).post(api::collab_questions::create_question),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/questions/{id}",
            get(api::collab_questions::get_question),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/questions/{id}/answer",
            post(api::collab_questions::answer_question),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/questions/{id}/cancel",
            post(api::collab_questions::cancel_question),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/decisions",
            get(api::collab_decisions::list_decisions).post(api::collab_decisions::create_decision),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/decisions/{id}",
            get(api::collab_decisions::get_decision),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/decisions/{id}/changes",
            post(api::collab_decisions::change_decision),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/work-packages",
            get(api::collab_work_packages::list_work_packages)
                .post(api::collab_work_packages::create_work_package),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/work-packages/{id}",
            get(api::collab_work_packages::get_work_package),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/groups",
            get(api::collab_groups::list_groups).post(api::collab_groups::create_group),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/groups/{group_id}",
            get(api::collab_groups::get_group),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/groups/{group_id}/links",
            get(api::collab_groups::list_group_links).post(api::collab_groups::add_group_link),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/groups/{group_id}/links/{link_id}",
            delete(api::collab_groups::remove_group_link),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/health",
            get(api::collab_health::get_health),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/health/tasks",
            get(api::collab_health::get_health_tasks),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/health/baseline",
            post(api::collab_health::take_baseline),
        )
        .route(
            "/collaboration/capabilities",
            get(api::collab_capabilities::instance_capabilities),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/capabilities",
            get(api::collab_capabilities::repo_capabilities),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/templates",
            get(api::collab_templates::list_templates).post(api::collab_templates::create_template),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/templates/{id}",
            get(api::collab_templates::get_template),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/templates/{id}/versions",
            post(api::collab_templates::new_template_version),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/from-template",
            post(api::collab_templates::create_task_from_template),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/template",
            get(api::collab_templates::get_task_template),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/sessions/{id}/declaration",
            get(api::collab_declarations::get_declaration)
                .put(api::collab_declarations::put_declaration),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/declarations",
            get(api::collab_declarations::list_declarations),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/budgets",
            put(api::collab_budgets::set_budget),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/budget",
            get(api::collab_budgets::get_budget),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/usage",
            get(api::collab_budgets::list_usage).post(api::collab_budgets::report_usage),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/notices",
            get(api::collab_notices::list_notices),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/escalation-settings",
            get(api::collab_escalation::get_settings).put(api::collab_escalation::put_settings),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/overlaps",
            get(api::collab_overlaps::get_overlaps),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/completion-conditions",
            get(api::collab_conditions::get_conditions).put(api::collab_conditions::put_conditions),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/completion-conditions/versions",
            get(api::collab_conditions::list_versions),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/completion-conditions/{condition_id}/confirmations",
            post(api::collab_conditions::confirm_condition),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/completion-status/snapshots",
            get(api::collab_conditions::list_snapshots).post(api::collab_conditions::create_snapshot),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/completion-status/snapshots/{snapshot_id}",
            get(api::collab_conditions::get_snapshot),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/context",
            get(api::collab_context::get_context),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/overview",
            get(api::collab_overview::get_overview),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/diagnostics",
            get(api::collab_diagnostics::get_diagnostics),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/notices/{id}/ack",
            post(api::collab_notices::ack_notice),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/messages/{message_id}/read-receipt",
            post(api::collab_notices::confirm_receipt),
        )
        .route(
            "/repos/{owner}/{name}/collaboration/tasks/{id}/messages/{message_id}/delivery",
            get(api::collab_notices::get_delivery),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}/play",
            post(api::ci::play_job),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/approve",
            post(api::ci_environments::approve),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/rerun",
            post(api::ci::rerun_job),
        )
        .route(
            "/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/rerun-debug",
            post(api::ci::rerun_job_debug),
        )
        .route(
            "/repos/{owner}/{name}/actions/environments",
            get(api::ci_environments::list).post(api::ci_environments::create),
        )
        .route(
            "/repos/{owner}/{name}/actions/environments/{id}",
            axum::routing::put(api::ci_environments::update).delete(api::ci_environments::delete),
        )
        .route(
            "/ci/oidc/.well-known/openid-configuration",
            get(api::ci_oidc::discovery),
        )
        .route("/ci/oidc/jwks", get(api::ci_oidc::jwks))
        .route("/ci/oidc/token", get(api::ci_oidc::token))
        .route("/ci/provenance/artifacts", post(api::build_provenance::upload))
        .route(
            "/repos/{owner}/{name}/actions/retention",
            get(api::ci_retention::get_policy).put(api::ci_retention::update_policy),
        )
        .route(
            "/repos/{owner}/{name}/actions/retention/expired",
            get(api::ci_retention::preview_expired).delete(api::ci_retention::cleanup),
        )
        .route(
            "/orgs/{name}/actions/secrets",
            get(api::ci_scopes::list_org_secrets),
        )
        .route(
            "/orgs/{name}/actions/secrets/{secret_name}",
            axum::routing::put(api::ci_scopes::put_org_secret).delete(api::ci_scopes::delete_org_secret),
        )
        .route(
            "/orgs/{name}/actions/variables",
            get(api::ci_scopes::list_org_variables),
        )
        .route(
            "/orgs/{name}/actions/variables/{variable_name}",
            get(api::ci_scopes::get_org_variable).put(api::ci_scopes::put_org_variable).delete(api::ci_scopes::delete_org_variable),
        )
        .route(
            "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets",
            get(api::ci_scopes::list_environment_secrets),
        )
        .route(
            "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets/{secret_name}",
            axum::routing::put(api::ci_scopes::put_environment_secret).delete(api::ci_scopes::delete_environment_secret),
        )
        .route(
            "/repos/{owner}/{name}/actions/configuration/effective",
            get(api::ci_scopes::effective),
        )
        .route(
            "/repos/{owner}/{name}/actions/secrets",
            get(api::ci_secrets::list),
        )
        .route(
            "/repos/{owner}/{name}/actions/secrets/{secret_name}",
            axum::routing::put(api::ci_secrets::put).delete(api::ci_secrets::delete),
        )
        .route(
            "/repos/{owner}/{name}/actions/variables",
            get(api::ci_variables::list),
        )
        .route(
            "/repos/{owner}/{name}/actions/variables/{variable_name}",
            get(api::ci_variables::get)
                .put(api::ci_variables::put)
                .delete(api::ci_variables::delete),
        )
        .route(
            "/repos/{owner}/{name}/actions/caches",
            get(api::ci_caches::list),
        )
        .route(
            "/repos/{owner}/{name}/actions/caches/{cache_id}",
            axum::routing::delete(api::ci_caches::delete),
        )
        .route(
            "/repos/{owner}/{name}/actions/caches/{cache_id}/ref-exclusive",
            axum::routing::delete(api::ci_caches::delete_exclusive),
        )
        // Repository archive download
        .route(
            "/repos/{owner}/{name}/archive/{archive}",
            get(api::archive::download_archive),
        )
        // Branch Protection
        .route(
            "/repos/{owner}/{name}/branches/protection",
            get(api::branch_protection::list_protections)
                .post(api::branch_protection::create_protection),
        )
        .route(
            "/repos/{owner}/{name}/branches/protection/inherited",
            get(api::org_branch_rules::inherited),
        )
        .route(
            "/repos/{owner}/{name}/branches/protection/effective",
            get(api::org_branch_rules::effective),
        )
        .route(
            "/orgs/{name}/branches/protection",
            get(api::org_branch_rules::list).post(api::org_branch_rules::create),
        )
        .route(
            "/orgs/{name}/branches/protection/{id}",
            get(api::org_branch_rules::get)
                .patch(api::org_branch_rules::update)
                .delete(api::org_branch_rules::delete),
        )
        .route(
            "/repos/{owner}/{name}/branches/protection/{id}",
            get(api::branch_protection::get_protection)
                .patch(api::branch_protection::update_protection)
                .delete(api::branch_protection::delete_protection),
        )
        .route(
            "/repos/{owner}/{name}/protection/check",
            get(api::protection_check::check_protection),
        )
        .route(
            "/repos/{owner}/{name}/tags/protection",
            get(api::tag_protection::list).post(api::tag_protection::create),
        )
        // Agent draft area (#18): TTL, no notifications, still runs CI.
        .route(
            "/repos/{owner}/{name}/agent-drafts",
            get(api::drafts::list).post(api::drafts::create),
        )
        .route(
            "/repos/{owner}/{name}/agent-drafts/{id}",
            patch(api::drafts::extend).delete(api::drafts::delete),
        )
        .route(
            "/repos/{owner}/{name}/tags/protection/{id}",
            patch(api::tag_protection::update).delete(api::tag_protection::delete),
        )
        // Collaborators
        .route(
            "/repos/{owner}/{name}/collaborators",
            get(api::collaborators::list_collaborators).post(api::collaborators::add_collaborator),
        )
        .route(
            "/repos/{owner}/{name}/collaborators/{id}",
            patch(api::collaborators::update_permission)
                .delete(api::collaborators::remove_collaborator),
        )
        // Repo Content Browsing
        .route(
            "/repos/{owner}/{name}/tree",
            get(api::repo_content::list_tree),
        )
        .route(
            "/repos/{owner}/{name}/blob/{*path}",
            get(api::repo_content::get_blob),
        )
        .route(
            "/repos/{owner}/{name}/blame/{*path}",
            get(api::repo_content::get_blame),
        )
        .route("/repos/{owner}/{name}/log", get(api::repo_content::get_log))
        .route(
            "/repos/{owner}/{name}/branches",
            get(api::repo_content::list_branches),
        )
        // A static `branches/protection...` route wins over this catch-all, so a
        // branch literally named `protection/...` cannot be deleted this way.
        .route(
            "/repos/{owner}/{name}/branches/{*branch}",
            axum::routing::delete(api::repo_content::delete_branch),
        )
        .route(
            "/repos/{owner}/{name}/tags",
            get(api::repo_content::list_tags),
        )
        .route(
            "/repos/{owner}/{name}/refs/branches",
            post(api::repo_refs::create_branch),
        )
        .route(
            "/repos/{owner}/{name}/refs/branches/rename",
            post(api::repo_refs::rename_branch),
        )
        .route(
            "/repos/{owner}/{name}/refs/tags",
            post(api::repo_refs::create_tag),
        )
        .route(
            "/repos/{owner}/{name}/refs/tags/delete",
            post(api::repo_refs::delete_tag),
        )
        // Repository autolinks: map a short prefix to an external URL template.
        .route(
            "/repos/{owner}/{name}/autolinks",
            get(api::repo_autolinks::list_autolinks)
                .post(api::repo_autolinks::create_autolink),
        )
        .route(
            "/repos/{owner}/{name}/autolinks/{id}",
            get(api::repo_autolinks::get_autolink)
                .patch(api::repo_autolinks::update_autolink)
                .delete(api::repo_autolinks::delete_autolink),
        )
        // GPG Signatures
        .route(
            "/repos/{owner}/{name}/commits/{sha}/signature",
            get(api::repo_content::get_commit_signature),
        )
        .route(
            "/repos/{owner}/{name}/commits/{sha}/diff",
            get(api::repo_content::get_commit_diff),
        )
        // Many file edits in one commit
        .route(
            "/repos/{owner}/{name}/commits",
            post(api::repo_commits::create_commit),
        )
        // Apply or undo one existing commit on a branch
        .route(
            "/repos/{owner}/{name}/commits/{sha}/cherry-pick",
            post(api::repo_pick::cherry_pick_commit),
        )
        .route(
            "/repos/{owner}/{name}/commits/{sha}/revert",
            post(api::repo_pick::revert_commit),
        )
        // Apply a caller-supplied unified diff as one commit on a branch
        .route(
            "/repos/{owner}/{name}/commits/apply-patch",
            post(api::repo_patch::apply_patch),
        )
        // File creation/update/deletion
        .route(
            "/repos/{owner}/{name}/contents/{*path}",
            post(api::repo_content::create_or_update_file).delete(api::repo_content::delete_file),
        )
        // Mirror
        .route(
            "/repos/{owner}/{name}/mirror",
            get(api::mirrors::get_mirror)
                .post(api::mirrors::create_mirror)
                .patch(api::mirrors::update_mirror)
                .delete(api::mirrors::delete_mirror),
        )
        .route(
            "/repos/{owner}/{name}/mirror/sync",
            post(api::mirrors::trigger_mirror_sync),
        )
        // Push mirror: forward this repository's refs to an external host after
        // every push. A separate table from `mirror` (pull), so both directions
        // can be configured on the same repository.
        .route(
            "/repos/{owner}/{name}/push-mirror",
            get(api::push_mirrors::get_push_mirror)
                .post(api::push_mirrors::create_push_mirror)
                .patch(api::push_mirrors::update_push_mirror)
                .delete(api::push_mirrors::delete_push_mirror),
        )
        .route(
            "/repos/{owner}/{name}/push-mirror/sync",
            post(api::push_mirrors::trigger_push_sync),
        )
        // Imports (GitHub/GitLab migration)
        .route(
            "/imports",
            post(api::imports::start_import).get(api::imports::list_imports),
        )
        .route(
            "/imports/{id}",
            get(api::imports::get_import_status).delete(api::imports::delete_import),
        )
        .route("/imports/{id}/retry", post(api::imports::retry_import))
        // Project Boards
        .route(
            "/repos/{owner}/{name}/boards",
            get(api::boards::list_boards).post(api::boards::create_board),
        )
        .route(
            "/repos/{owner}/{name}/boards/{id}",
            get(api::boards::get_board)
                .patch(api::boards::update_board)
                .delete(api::boards::delete_board),
        )
        .route(
            "/repos/{owner}/{name}/boards/{id}/columns",
            post(api::boards::create_column),
        )
        .route(
            "/repos/{owner}/{name}/boards/{id}/columns/{col_id}",
            patch(api::boards::update_column).delete(api::boards::delete_column),
        )
        .route(
            "/repos/{owner}/{name}/boards/{id}/columns/{col_id}/cards",
            post(api::boards::create_card),
        )
        .route(
            "/repos/{owner}/{name}/boards/{id}/cards/{card_id}",
            patch(api::boards::update_card).delete(api::boards::delete_card),
        )
        .route(
            "/repos/{owner}/{name}/boards/{id}/cards/{card_id}/move",
            post(api::boards::move_card),
        )
        .route(
            "/repos/{owner}/{name}/boards/{id}/cards/reorder",
            post(api::boards::reorder_cards),
        )
        // Time Tracking
        .route(
            "/repos/{owner}/{name}/issues/{number}/time",
            get(api::time_tracking::list_time_entries).post(api::time_tracking::add_time),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/time/total",
            get(api::time_tracking::total_time),
        )
        .route(
            "/repos/{owner}/{name}/issues/{number}/time/{id}",
            delete(api::time_tracking::delete_time_entry),
        )
        // Commit Statuses
        .route(
            "/repos/{owner}/{name}/statuses/{sha}",
            post(api::repos::create_commit_status),
        )
        .route(
            "/repos/{owner}/{name}/commits/{sha}/statuses",
            get(api::repos::list_commit_statuses),
        )
        .route(
            "/repos/{owner}/{name}/commits/{sha}/status",
            get(api::repos::get_combined_status),
        )
        // Organizations
        .route("/org-grants/capabilities", get(api::org_grants::capabilities))
        .route("/orgs/{name}/grants", get(api::org_grants::list))
        .route("/orgs/{name}/grants/requests", post(api::org_grants::start))
        .route("/orgs/{name}/grants/requests/{request_id}", get(api::org_grants::get_request))
        .route("/orgs/{name}/grants/requests/{request_id}/decision", post(api::org_grants::decide))
        .route("/orgs/{name}/grants/{id}", get(api::org_grants::view).patch(api::org_grants::narrow))
        .route("/orgs/{name}/grants/{id}/revoke", post(api::org_grants::revoke))
        .route("/orgs/{name}/grants/{id}/sessions", post(api::org_grants::exchange))
        .route("/orgs/{name}/grants/repositories", get(api::org_grants::repositories))
        .route(
            "/orgs",
            get(api::orgs::list_orgs).post(api::orgs::create_org),
        )
        .route(
            "/orgs/{name}",
            get(api::orgs::get_org)
                .patch(api::orgs::update_org)
                .delete(api::orgs::delete_org),
        )
        .route(
            "/orgs/{name}/access",
            get(api::org_access::get_org_access),
        )
        .route(
            "/orgs/{name}/members",
            get(api::orgs::list_org_members).post(api::orgs::add_org_member),
        )
        .route(
            "/orgs/{name}/members/{user_id}",
            delete(api::orgs::remove_org_member),
        )
        .route(
            "/orgs/{org}/hooks",
            get(api::scoped_webhooks::list).post(api::scoped_webhooks::create),
        )
        .route(
            "/orgs/{org}/hooks/{id}",
            get(api::scoped_webhooks::get).patch(api::scoped_webhooks::update).delete(api::scoped_webhooks::remove),
        )
        .route(
            "/orgs/{org}/hooks/{id}/test",
            post(api::scoped_webhooks::test_delivery),
        )
        .route(
            "/orgs/{org}/hooks/{id}/deliveries",
            get(api::scoped_webhooks::deliveries),
        )
        .route(
            "/orgs/{org}/hooks/{id}/deliveries/{delivery_id}/redeliver",
            post(api::scoped_webhooks::redeliver),
        )
        .route(
            "/orgs/{name}/teams",
            get(api::orgs::list_org_teams).post(api::orgs::create_team),
        )
        .route(
            "/orgs/{name}/teams/{team_id}",
            get(api::orgs::get_team).delete(api::orgs::delete_team),
        )
        .route(
            "/orgs/{name}/teams/{team_id}/members",
            get(api::orgs::list_team_members).post(api::orgs::add_team_member),
        )
        .route(
            "/orgs/{name}/teams/{team_id}/members/{user_id}",
            delete(api::orgs::remove_team_member),
        )
        // Team → repository mapping (empty list = org-wide, historical default)
        .route(
            "/orgs/{name}/teams/{team_id}/repositories",
            get(api::orgs::list_team_repositories).put(api::orgs::set_team_repositories),
        )
        // Org-owned remote credentials: shared by every repository the org
        // owns, so an org mirror authenticates as the org rather than as
        // whichever member happened to trigger the sync.
        .route(
            "/orgs/{name}/remote-credentials",
            get(api::remote_credentials::list_org_credentials)
                .post(api::remote_credentials::create_org_credential),
        )
        .route(
            "/orgs/{name}/remote-credentials/{id}",
            patch(api::remote_credentials::update_org_credential)
                .delete(api::remote_credentials::delete_org_credential),
        )
        // Notifications
        .route(
            "/notifications",
            get(api::notifications::list_notifications),
        )
        .route(
            "/notifications/unread-count",
            get(api::notifications::unread_count),
        )
        .route(
            "/notifications/mark-all-read",
            post(api::notifications::mark_all_read),
        )
        .route(
            "/notifications/{id}/read",
            post(api::notifications::mark_read),
        )
        .route(
            "/notifications/{id}",
            delete(api::notifications::delete_notification),
        )
        // Notification preferences (#19 step 5): what the caller is subscribed
        // to, and the batch override writer. `in_app` / `email` per event type,
        // globally or for one repository.
        .route(
            "/user/notification-preferences",
            get(api::notification_prefs::list_preferences)
                .put(api::notification_prefs::update_preferences),
        )
        // Remote credentials: tokens for *other* Git hosts, keyed by host and
        // matched from the mirror URL automatically. One row per host covers
        // every mirror (and later every push) against that platform.
        .route(
            "/user/remote-credentials",
            get(api::remote_credentials::list_user_credentials)
                .post(api::remote_credentials::create_user_credential),
        )
        .route(
            "/user/remote-credentials/{id}",
            patch(api::remote_credentials::update_user_credential)
                .delete(api::remote_credentials::delete_user_credential),
        )
        // Star/Watch
        .route(
            "/repos/{owner}/{name}/star",
            put(api::repos::star_repo).delete(api::repos::unstar_repo),
        )
        .route(
            "/repos/{owner}/{name}/starred",
            get(api::repos::get_starred_status),
        )
        .route(
            "/repos/{owner}/{name}/stargazers",
            get(api::repos::get_stargazers),
        )
        .route("/repos/{owner}/{name}/watchers", get(api::repos::list_watchers))
        .route(
            "/repos/{owner}/{name}/watch",
            get(api::repos::get_watch_status)
                .put(api::repos::watch_repo)
                .delete(api::repos::unwatch_repo),
        )
        // Repo Delete (combined with GET)
        .route(
            "/repos/{owner}/{name}",
            delete(api::repos::delete_repo_handler),
        )
        // Releases
        .route(
            "/repos/{owner}/{name}/releases",
            get(api::releases::list_releases).post(api::releases::create_release),
        )
        .route(
            "/repos/{owner}/{name}/releases/tags/{tag}",
            get(api::releases::get_release_by_tag),
        )
        .route(
            "/repos/{owner}/{name}/releases/generate-notes",
            axum::routing::post(api::releases::generate_release_notes),
        )
        .route(
            "/repos/{owner}/{name}/releases/{id}",
            get(api::releases::get_release)
                .patch(api::releases::update_release)
                .delete(api::releases::delete_release),
        )
        .route(
            "/repos/{owner}/{name}/releases/{id}/target",
            get(api::release_refs::preview_target).patch(api::release_refs::edit_target),
        )
        .route(
            "/repos/{owner}/{name}/releases/{id}/cleanup-tag",
            get(api::release_refs::preview_cleanup).post(api::release_refs::delete_and_cleanup),
        )
        .route(
            "/repos/{owner}/{name}/releases/{id}/pipelines",
            get(api::ci::list_release_pipelines),
        )
        .route(
            "/repos/{owner}/{name}/releases/{id}/archive/{archive}",
            get(api::archive::download_release_archive),
        )
        .route(
            "/repos/{owner}/{name}/git/tags/{tag}",
            get(api::releases::get_tag_source),
        )
        // Release Assets
        .route(
            "/repos/{owner}/{name}/build-provenance",
            get(api::build_provenance::capability),
        )
        .route(
            "/repos/{owner}/{name}/artifacts/{artifact_id}/provenance",
            get(api::build_provenance::get_artifact),
        )
        .route(
            "/repos/{owner}/{name}/releases/assets/{asset_id}/provenance",
            get(api::build_provenance::get_asset).put(api::build_provenance::bind_asset),
        )
        .route(
            "/repos/{owner}/{name}/releases/{release_id}/assets",
            get(api::releases::list_assets).post(api::releases::upload_asset).put(api::releases::replace_asset),
        )
        .route(
            "/repos/{owner}/{name}/releases/{release_id}/attestations",
            get(api::releases::list_attestations).post(api::releases::submit_attestation),
        )
        .route(
            "/repos/{owner}/{name}/releases/assets/{asset_id}",
            get(api::releases::get_asset).delete(api::releases::delete_asset),
        )
        .route(
            "/repos/{owner}/{name}/releases/assets/{asset_id}/download",
            get(api::releases::download_asset),
        )
        // Fork
        .route(
            "/repos/{owner}/{name}/fork",
            post(api::repos::fork_repo_handler),
        )
        .route(
            "/repos/{owner}/{name}/forks",
            get(api::repos::list_forks_handler),
        )
        .route(
            "/repos/{owner}/{name}/fork/sync",
            post(api::repos::sync_fork),
        )
        // Transfer
        .route(
            "/repos/{owner}/{name}/transfer",
            post(api::repos::transfer_repo_handler),
        )
        // Cross-repository discovery of skills and MCP server manifests.
        .route("/skills", get(api::registry_discovery::discover_skills))
        .route(
            "/mcp-servers",
            get(api::registry_discovery::discover_mcp_servers),
        )
        // Skill registry. `publish` is a static segment, so a skill cannot be
        // named `publish` (the service refuses that name).
        .route(
            "/repos/{owner}/{name}/skills/publish",
            post(api::skills::publish),
        )
        .route("/repos/{owner}/{name}/skills", get(api::skills::list_skills))
        .route(
            "/repos/{owner}/{name}/skills/{skill}",
            get(api::skills::get_skill),
        )
        .route(
            "/repos/{owner}/{name}/skills/{skill}/resolve",
            get(api::skills::resolve),
        )
        .route(
            "/repos/{owner}/{name}/skills/{skill}/versions/{version}",
            get(api::skills::get_version),
        )
        .route(
            "/repos/{owner}/{name}/skills/{skill}/versions/{version}/content",
            get(api::skills::get_content),
        )
        .route(
            "/repos/{owner}/{name}/skills/{skill}/versions/{version}/files/{*path}",
            get(api::skills::get_file),
        )
        .route(
            "/repos/{owner}/{name}/skills/{skill}/versions/{version}/archive",
            get(api::skills::get_archive),
        )
        // MCP server manifest registry. A server is `namespace/server`, two
        // path segments.
        .route(
            "/repos/{owner}/{name}/mcp-servers",
            post(api::mcp_servers::publish).get(api::mcp_servers::list_servers),
        )
        .route(
            "/repos/{owner}/{name}/mcp-servers/{namespace}/{server}",
            get(api::mcp_servers::get_server),
        )
        .route(
            "/repos/{owner}/{name}/mcp-servers/{namespace}/{server}/resolve",
            get(api::mcp_servers::resolve),
        )
        .route(
            "/repos/{owner}/{name}/mcp-servers/{namespace}/{server}/versions/{version}",
            get(api::mcp_servers::get_version),
        )
        // Package Registry — protocol-specific routes first (before generic catch-all)
        .route(
            "/repos/{owner}/{name}/packages",
            get(api::packages::list_registries),
        )
        .route(
            "/repos/{owner}/{name}/packages/container-tags",
            get(api::packages::list_container_tags),
        )
        .route(
            "/repos/{owner}/{name}/packages/{pkg_type}/publish",
            post(api::packages::publish),
        )
        .route(
            "/repos/{owner}/{name}/packages/{pkg_type}/list",
            get(api::packages::list_packages),
        )
        // Cargo sparse index protocol
        .route(
            "/repos/{owner}/{name}/packages/cargo/index/{pkg}",
            get(api::packages::cargo_sparse_index),
        )
        // npm registry protocol
        .route(
            "/repos/{owner}/{name}/packages/npm/publish",
            post(api::packages::publish_npm),
        )
        .route(
            "/repos/{owner}/{name}/packages/npm/list",
            get(api::packages::list_npm_packages),
        )
        .route(
            "/repos/{owner}/{name}/packages/npm/{pkg_name}",
            get(api::packages::npm_registry_metadata),
        )
        // PyPI Simple Repository API (PEP 503)
        .route(
            "/repos/{owner}/{name}/packages/pypi/simple/{pkg_name}",
            get(api::packages::pypi_simple_index),
        )
        // Maven metadata endpoint
        .route(
            "/repos/{owner}/{name}/packages/maven/{group_id}/{artifact_id}/maven-metadata.xml",
            get(api::packages::maven_metadata),
        )
        // NuGet protocol endpoints
        .route(
            "/repos/{owner}/{name}/packages/nuget/index.json",
            get(api::packages::nuget_service_index),
        )
        .route(
            "/repos/{owner}/{name}/packages/nuget/registration/{id}/index.json",
            get(api::packages::nuget_registration_index),
        )
        .route(
            "/repos/{owner}/{name}/packages/nuget/query",
            get(api::packages::nuget_search),
        )
        // RubyGems protocol endpoints
        .route(
            "/repos/{owner}/{name}/packages/rubygems/api/v1/dependencies",
            get(api::packages::rubygems_dependencies),
        )
        .route(
            "/repos/{owner}/{name}/packages/rubygems/api/v1/gems/{gem_name}",
            get(api::packages::rubygems_gem_info),
        )
        // Helm repository index
        .route(
            "/repos/{owner}/{name}/packages/helm/index.yaml",
            get(api::packages::helm_index),
        )
        // Composer packages.json
        .route(
            "/repos/{owner}/{name}/packages/composer/packages.json",
            get(api::packages::composer_packages_json),
        )
        .route(
            "/repos/{owner}/{name}/packages/{pkg_type}/{pkg_name}",
            get(api::packages::get_package),
        )
        .route(
            "/repos/{owner}/{name}/packages/{pkg_type}/{pkg_name}/versions",
            get(api::packages::list_versions),
        )
        .route(
            "/repos/{owner}/{name}/packages/{pkg_type}/{pkg_name}/{version}",
            get(api::packages::get_version).delete(api::packages::delete_version),
        )
        .route(
            "/repos/{owner}/{name}/packages/{pkg_type}/{pkg_name}/{version}/yank",
            patch(api::packages::yank_version),
        )
        .route(
            "/repos/{owner}/{name}/packages/{pkg_type}/{pkg_name}/{version}/{*file}",
            get(api::packages::download_file),
        )
        // CI/CD Runners
        .route("/runners/register", post(api::runners::register))
        .merge(runners_auth)
        .route(
            "/repos/{owner}/{name}/pipelines/{id}/artifacts",
            get(api::artifacts::list_pipeline_artifacts),
        )
        .route("/artifacts/{id}", get(api::artifacts::get_artifact))
        .route(
            "/artifacts/{id}/download",
            get(api::artifacts::download_artifact),
        )
        .route("/artifacts/{id}", delete(api::artifacts::delete_artifact))
        // Admin
        .route("/admin/runners", get(api::runners::list_runners_admin))
        .route(
            "/admin/runners/{id}",
            get(api::runners::get_runner_admin).delete(api::runners::delete_runner_admin),
        )
        .route(
            "/admin/users",
            get(api::admin::list_users).post(api::admin::create_user),
        )
        .route("/admin/users/{id}", get(api::admin::get_user))
        .route("/admin/users/{id}", patch(api::admin::update_user))
        .route("/admin/users/{id}", delete(api::admin::delete_user))
        .route("/admin/users/{id}/unlock", post(api::admin::unlock_user))
        .route(
            "/admin/users/{id}/collaboration-impact",
            get(api::collab_retention::user_deletion_impact),
        )
        .route("/admin/orgs", get(api::admin::list_orgs))
        .route("/admin/repos", get(api::admin::list_repositories))
        .route("/admin/packages", get(api::admin::list_package_inventory))
        .route("/admin/orgs/{name}", get(api::admin::get_org))
        .route("/admin/orgs/{name}", delete(api::admin::delete_org))
        // Admin SSO
        .route(
            "/admin/sso/providers",
            get(api::admin::list_sso_providers).post(api::admin::create_sso_provider),
        )
        .route(
            "/admin/sso/providers/{id}",
            get(api::admin::get_sso_provider)
                .patch(api::admin::update_sso_provider)
                .delete(api::admin::delete_sso_provider),
        )
        .route(
            "/admin/sso/providers/{id}/test",
            post(api::admin::test_sso_provider_connection),
        )
        // LDAP group -> team sync is a second, optional configuration of a
        // provider: its own endpoint so a provider edit cannot clear it.
        .route(
            "/admin/sso/providers/{id}/ldap-group-sync",
            put(api::admin::set_sso_provider_ldap_group_sync),
        )
        // Audit logs (admin only)
        .route("/admin/audit/logs", get(api::audit::list_audit_logs))
        .route("/admin/audit/logs/{id}", get(api::audit::get_audit_log))
        .route(
            "/admin/login-attempts",
            get(api::audit::list_login_attempts),
        )
        // Admin instance settings
        .route(
            "/admin/hooks/{kind}",
            get(api::scoped_webhooks::list).post(api::scoped_webhooks::create),
        )
        .route(
            "/admin/hooks/{kind}/{id}",
            get(api::scoped_webhooks::get).patch(api::scoped_webhooks::update).delete(api::scoped_webhooks::remove),
        )
        .route(
            "/admin/hooks/{kind}/{id}/test",
            post(api::scoped_webhooks::test_delivery),
        )
        .route(
            "/admin/hooks/{kind}/{id}/deliveries",
            get(api::scoped_webhooks::deliveries),
        )
        .route(
            "/admin/hooks/{kind}/{id}/deliveries/{delivery_id}/redeliver",
            post(api::scoped_webhooks::redeliver),
        )
        .route(
            "/admin/settings",
            get(api::admin::get_settings).patch(api::admin::update_settings),
        )
        // Global Search
        .route("/search", get(api::search::search))
        .route(
            "/repos/{owner}/{name}/search/commits",
            get(api::search_commits::search_commits),
        )
        // External CI/CD Webhook
        .route(
            "/repos/{owner}/{name}/webhooks/external/ci",
            post(api::webhooks_external::external_ci_webhook),
        )
        // ── AI Agent endpoints ─────────────────────────────
        .route(
            "/ai/repos/{owner}/{name}/summary",
            get(api::ai::ai_repo_summary),
        )
        .route(
            "/ai/repos/{owner}/{name}/issues",
            get(api::ai::ai_list_issues),
        )
        .route("/ai/repos/{owner}/{name}/prs", get(api::ai::ai_list_prs))
        .route("/ai/repos/{owner}/{name}/tree", get(api::ai::ai_repo_tree))
        .route("/ai/repos/{owner}/{name}/map", get(api::ai::ai_repo_map))
        .route(
            "/ai/repos/{owner}/{name}/search/code",
            get(api::ai::ai_search_code),
        )
        .route(
            "/ai/repos/{owner}/{name}/index",
            post(api::ai::ai_index_repository),
        )
        .route(
            "/ai/repos/{owner}/{name}/symbols",
            get(api::ai::ai_repo_symbols),
        )
        .route(
            "/ai/repos/{owner}/{name}/pulls/{number}/context",
            get(api::ai_pr_context::pr_context),
        )
        // WebSocket
        .route("/ws/notifications", get(ws::ws_notifications_handler))
        .route("/ws/job/{job_id}", get(ws::ws_job_log_handler));

    // `Idempotency-Key`: replay the first response to a retried create request.
    // Added before the PAT layer so it sits inside it: by then a token has been
    // turned into a session and the token id is stamped on the request.
    let api_v1 = api_v1.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        idempotency::idempotency_middleware,
    ));
    let api_v1 = api_v1.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        api::repo_features::guard,
    ));
    // Archived repositories are read-only: refuse REST writes before handlers
    // (including handlers that only require read permission, such as issue
    // creation). Runs after PAT translation so the caller is known.
    let api_v1 = api_v1.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        middleware::archived_repo_guard,
    ));
    // Accept Personal Access Tokens on the REST API by translating them to a
    // Bearer JWT before the (JWT-only) handlers run.
    let api_v1 = api_v1.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        pat_auth_middleware,
    ));
    // #5: strip JWTs whose `ver` claim no longer matches users.token_version
    // (revoked via password reset / MFA change / deactivation). Added after
    // pat_auth so it wraps it and runs first; PAT-minted JWTs always carry
    // the current version and pass.
    let api_v1 = api_v1.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        api::auth::session_guard_middleware,
    ));

    (api_v1, git_routes)
}

/// Build the test router (no rate limiter, no static file serving).
fn build_test_router(state: AppState) -> Router {
    register_sensitive_paths(&state);
    // No auth rate limiting in tests: every integration test hits 127.0.0.1,
    // so a per-IP budget would throttle the fixtures rather than an attacker.
    let (api_v1, git_routes) = build_routes(&state, None);
    let v2_routes = build_v2_routes(&state);
    let docs_routes = build_docs_routes(&state);

    Router::new()
        .nest("/git", git_routes)
        .route("/{owner}/{repo}/info/refs", get(handle_info_refs))
        .route(
            "/{owner}/{repo}/git-upload-pack",
            post(handle_git_upload_pack),
        )
        .route(
            "/{owner}/{repo}/git-receive-pack",
            post(handle_git_receive_pack),
        )
        .nest("/api/v1", api_v1)
        .nest("/v2", v2_routes)
        .route("/v2/", get(oci::api_version_check))
        .merge(docs_routes)
        .route("/health", get(health))
        .route("/metrics", get(metrics::metrics_handler))
        // ── Middleware layers (no rate limiter for tests) ──────────────────
        .layer(axum::middleware::from_fn(middleware::request_id_middleware))
        .layer(TraceLayer::new_for_http().make_span_with(
            |request: &axum::http::Request<axum::body::Body>| {
                let request_id = request
                    .headers()
                    .get("x-request-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-");
                tracing::info_span!(
                    "http_request",
                    method = %request.method(),
                    uri = %request.uri(),
                    status = tracing::field::Empty,
                    request_id = %request_id,
                )
            },
        ))
        .layer(build_cors_layer())
        .with_state(state)
}

fn spa_routes<S: Clone + Send + Sync + 'static>(build_dir: &Path) -> Router<S> {
    let index = get(spa_index_handler).with_state(build_dir.join("index.html"));
    // ServeDir otherwise serves the raw index for directory requests such as `/`.
    Router::new()
        .route("/index.html", index.clone())
        .fallback_service(
            ServeDir::new(build_dir)
                .append_index_html_on_directories(false)
                .fallback(index),
        )
        .with_state(())
}

/// Serve the SPA bootstrap with the nonce from the response's CSP header.
async fn spa_index_handler(
    State(index_path): State<PathBuf>,
    Extension(nonce): Extension<security::CspNonce>,
) -> Response {
    match tokio::fs::read(index_path).await {
        Ok(html_bytes) => {
            let html = String::from_utf8_lossy(&html_bytes).into_owned();
            let modified = security::inject_csp_nonce(&html, &nonce.0);
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                modified,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "index.html not found").into_response(),
    }
}

#[cfg(test)]
mod spa_tests {
    use super::*;
    use axum::{body::to_bytes, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn spa_entry_points_use_the_response_csp_nonce() {
        let build_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            build_dir.path().join("index.html"),
            "<script>bootstrap()</script>",
        )
        .unwrap();
        let app: Router = spa_routes(build_dir.path()).layer(axum::middleware::from_fn(
            security::security_headers_middleware,
        ));

        for path in ["/", "/index.html", "/login"] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let csp = response.headers()["content-security-policy"]
                .to_str()
                .unwrap();
            let nonce = csp
                .split([' ', ';'])
                .find_map(|source| source.strip_prefix("'nonce-")?.strip_suffix('\''))
                .unwrap();
            let expected = format!("<script nonce=\"{nonce}\">bootstrap()</script>");
            let html = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(html, expected.as_bytes(), "{path}");
        }
    }
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    use sea_orm::{ConnectionTrait, Statement};

    let mut checks = serde_json::Map::new();

    // DB ping
    let db_ok = state
        .db
        .execute_raw(Statement::from_string(
            state.db.get_database_backend(),
            "SELECT 1".to_string(),
        ))
        .await
        .is_ok();
    checks.insert(
        "database".to_string(),
        serde_json::json!(if db_ok { "ok" } else { "error" }),
    );

    // Filesystem check
    let fs_ok = state.repo_root.exists() && state.repo_root.read_dir().is_ok();
    checks.insert(
        "filesystem".to_string(),
        serde_json::json!(if fs_ok { "ok" } else { "error" }),
    );

    // Prometheus registry check
    let metrics_ok = crate::metrics::REGISTRY.get().is_some();
    checks.insert(
        "metrics".to_string(),
        serde_json::json!(if metrics_ok { "ok" } else { "not_initialized" }),
    );

    // Git functionality is provided in-process by gix (no external git
    // binary involved since the CLI retirement); always available.
    checks.insert("git".to_string(), serde_json::json!("builtin"));

    // SMTP connectivity check (TCP connect with timeout)
    let smtp_ok = if let Some(ref smtp) = state.smtp_config {
        match tokio::time::timeout(
            std::time::Duration::from_secs(3),
            tokio::net::TcpStream::connect((smtp.host.as_str(), smtp.port)),
        )
        .await
        {
            Ok(Ok(_)) => true,
            Ok(Err(_)) | Err(_) => false,
        }
    } else {
        true // skipped if not configured
    };
    checks.insert(
        "smtp".to_string(),
        serde_json::json!(if smtp_ok { "ok" } else { "error" }),
    );

    // Overall: all critical checks must pass
    let overall = if db_ok && fs_ok && smtp_ok {
        "ok"
    } else if db_ok || fs_ok {
        "degraded"
    } else {
        "unhealthy"
    };
    let status_code = if db_ok && fs_ok && smtp_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    (
        status_code,
        axum::Json(serde_json::json!({
            "status": overall,
            "version": env!("CARGO_PKG_VERSION"),
            "phase": 22,
            "supports_repo_homepage": true,
            "checks": checks,
        })),
    )
}

/// GET /api-docs/openapi.json — serve the OpenAPI specification.
async fn openapi_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        openapi::openapi_spec(),
    )
}

/// GET /api-docs/{*tail} — serve Swagger UI static files.
async fn swagger_ui_handler(axum::extract::Path(tail): axum::extract::Path<String>) -> Response {
    let path = if tail.is_empty() { "/" } else { &tail };
    swagger_ui_response(path)
}

/// GET /api-docs[/] — serve Swagger UI index.
async fn swagger_ui_root_handler() -> Response {
    swagger_ui_response("/")
}

fn swagger_ui_response(path: &str) -> Response {
    let config = openapi::swagger_config();

    match utoipa_swagger_ui::serve(path, config) {
        Ok(Some(file)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, file.content_type)],
            file.bytes.to_vec(),
        ),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain".to_string())],
            "Not Found".as_bytes().to_vec(),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain".to_string())],
            format!("Swagger UI error: {e}").into_bytes(),
        ),
    }
    .into_response()
}

/// API docs endpoint access requires an authenticated JWT/PAT bearer token.
async fn docs_auth_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // #5: also enforce token_version revocation on the session JWT. JWTs
    // minted from PATs by pat_auth_middleware carry the current version.
    let authenticated = match api::auth::extract_bearer_claims(req.headers(), &state.jwt_secret) {
        Some(claims) => api::auth::validate_session(&state.db, &claims)
            .await
            .is_some(),
        None => false,
    };
    if !authenticated {
        let mut response =
            (StatusCode::UNAUTHORIZED, "api docs requires authentication").into_response();
        if let Ok(challenge) = HeaderValue::from_str("Bearer") {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, challenge);
        }
        return response;
    }
    next.run(req).await
}

/// Resolve a Personal Access Token, honouring expiry.
async fn resolve_pat(
    db: &DatabaseConnection,
    token: &str,
) -> Option<rg_db::entities::access_token::Model> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let hash = hex::encode(hasher.finalize());

    let tok = rg_db::ops::token_ops::find_by_hash(db, &hash)
        .await
        .ok()??;
    if let Some(expires_at) = tok.expires_at {
        if expires_at < chrono::Utc::now() {
            return None; // expired
        }
    }
    Some(tok)
}

/// The request path as the scope table and the repository allow-list see it:
/// without the `/api/v1` prefix (Axum exposes either form depending on the
/// router layer) and without a query string.
fn normalized_api_path(path: &str) -> &str {
    let path = path.strip_prefix("/api/v1").unwrap_or(path);
    path.split('?').next().unwrap_or(path)
}

/// Whether `path` is in the personal-projects family and has only clean
/// segments. Repository-limited PATs are admitted here and filtered per item
/// by the handler.
fn projects_family_path(path: &str) -> bool {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    segments.first() == Some(&"projects")
        && !segments
            .iter()
            .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
}

/// Scope required when a PAT is used for a REST request.
///
/// A scope only controls which API family the token may enter. Normal user,
/// repository and administrator authorization is still enforced by handlers.
///
/// The answer comes from the route metadata registry
/// (`rg_core::auth::route_meta`): a registered route states its scope there, and
/// a path that is not a registered route falls to the family defaults, where an
/// unrecognised prefix requires `admin`. That is **fail-closed**: a PAT must not
/// reach an unrecognised route by default. (An earlier version ended in a
/// catch-all `Some("repo")`, so any new or unlisted route silently became
/// reachable by a `repo`-scoped token.) A route registered without a
/// declaration fails `rg-http/tests/http_contracts/route_metadata_tests.rs`.
fn required_pat_scope(method: &axum::http::Method, path: &str) -> Option<&'static str> {
    use axum::http::Method;
    // Axum may expose either the original URI or the path with the nested
    // `/api/v1` prefix stripped, depending on which router layer is running.
    let path = normalized_api_path(path);
    // "Read" is decided by the HTTP method alone, so a `POST` that only reads is
    // treated as a write: the check fails closed.
    let is_read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    rg_core::auth::route_meta::pat_scope_for(is_read, path)
}

/// Axum middleware: translate a valid Personal Access Token into an equivalent
/// `Authorization: Bearer <JWT>` so the JWT-only API handlers accept PATs.
///
/// Requests already carrying a valid JWT, or no credentials, pass through
/// unchanged. The PAT may be presented as `Bearer <pat>`, `token <pat>`, or
/// HTTP Basic auth (`user:pat`).
async fn pat_auth_middleware(
    State(state): State<AppState>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // The token id header is ours alone: drop whatever the client sent, then set
    // it only when this request is made with a personal access token.
    req.headers_mut().remove(api::audit::ACCESS_TOKEN_ID_HEADER);
    match api::org_grants::authenticate(&state, &mut req).await {
        Ok(true) => return next.run(req).await,
        Ok(false) => {}
        Err(error) => return error.into_response(),
    }

    let required_scope = required_pat_scope(req.method(), req.uri().path());
    match pat_to_bearer_jwt(
        &state,
        req.headers(),
        required_scope,
        req.method(),
        req.uri().path(),
    )
    .await
    {
        Ok(Some(jwt)) => {
            if let Some(token_id) =
                rg_core::auth::jwt::validate_token(&jwt, &state.jwt_secret).and_then(|c| c.tid)
            {
                if let Ok(value) = token_id.to_string().parse() {
                    req.headers_mut()
                        .insert(api::audit::ACCESS_TOKEN_ID_HEADER, value);
                }
            }
            if let Ok(value) = format!("Bearer {jwt}").parse() {
                req.headers_mut().insert(header::AUTHORIZATION, value);
            }
        }
        Ok(None) => {}
        Err(()) => {
            return error::AppError::forbidden("personal access token scope denied").into_response()
        }
    }
    next.run(req).await
}

/// If the Authorization header carries a valid PAT (and not already a valid
/// JWT), return a freshly-minted JWT for the token's owner. Returns the
/// existing JWT for a Basic-auth request that carries one. Otherwise `None`.
async fn pat_to_bearer_jwt(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    required_scope: Option<&str>,
    method: &axum::http::Method,
    request_path: &str,
) -> Result<Option<String>, ()> {
    let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return Ok(None);
    };

    let candidates: Vec<String> = if let Some(t) = auth
        .strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("token "))
    {
        // A valid JWT bearer needs no translation.
        if rg_core::auth::jwt::validate_token(t, &state.jwt_secret).is_some() {
            return Ok(None);
        }
        vec![t.to_string()]
    } else if let Some(encoded) = auth.strip_prefix("Basic ") {
        use base64::Engine as _;
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
            return Ok(None);
        };
        let Ok(creds) = String::from_utf8(decoded) else {
            return Ok(None);
        };
        let Some((user, pass)) = creds.split_once(':') else {
            return Ok(None);
        };
        // Token may be in either the password (`user:token`) or username field.
        [pass, user]
            .into_iter()
            .filter(|c| !c.is_empty())
            .map(|c| c.to_string())
            .collect()
    } else {
        return Ok(None);
    };

    for cand in candidates {
        // A JWT carried via Basic auth: pass it through as a Bearer token, but
        // only while the session behind it is still live. A signature alone
        // proves nothing here — this path is reached for credentials the
        // session guard cannot see (it looks at the cookie and `Bearer` only),
        // so a revoked or deactivated session wrapped in Basic auth would be
        // re-emitted as a working `Bearer` without this check.
        if let Some(claims) = rg_core::auth::jwt::validate_token(&cand, &state.jwt_secret) {
            if api::auth::validate_session(&state.db, &claims)
                .await
                .is_some()
            {
                return Ok(Some(cand));
            }
            crate::metrics::clients::pat_auth("revoked_session");
            continue;
        }
        if let Some(pat) = resolve_pat(&state.db, &cand).await {
            if required_scope
                .is_some_and(|scope| !rg_core::auth::pat_scope::has_scope(&pat.scopes, scope))
            {
                crate::metrics::clients::pat_auth("scope_denied");
                return Err(());
            }
            // A token limited to some repositories may only enter the repository
            // API for those, and nothing else that needs a scope.
            if let (Some(stored), Some(scope)) = (pat.repo_allowlist.as_deref(), required_scope) {
                let allow = rg_core::auth::pat_scope::parse_repo_allowlist(stored);
                let normalized = normalized_api_path(request_path);
                // Projects aggregate objects from many repositories, so a
                // repository-limited token is admitted to the project family
                // and the handler filters every item against the same
                // allow-list (current owner/name) before counting or paging.
                let inside = scope.starts_with("repo")
                    && (rg_core::auth::pat_scope::path_in_allowlist(normalized, &allow)
                        || projects_family_path(normalized));
                if !inside {
                    crate::metrics::clients::pat_auth("repo_denied");
                    return Err(());
                }
            }
            // A token limited to some branches cannot be held to a branch inside
            // the REST handlers (they do not know which token made the request),
            // so its writes are limited to the ones that cannot move a ref.
            if let (Some(_), Some(scope)) = (pat.ref_allowlist.as_deref(), required_scope) {
                use axum::http::Method;
                let is_read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
                let permitted = is_read
                    || (scope.starts_with("repo")
                        && rg_core::auth::pat_scope::ref_limited_write_allowed(
                            normalized_api_path(request_path),
                        ));
                if !permitted {
                    crate::metrics::clients::pat_auth("ref_denied");
                    return Err(());
                }
            }
            let Some(user) = rg_db::ops::user_ops::find_by_id(&state.db, pat.user_id)
                .await
                .ok()
                .flatten()
            else {
                // Owner no longer exists — the PAT must not mint a session.
                crate::metrics::clients::pat_auth("invalid_token");
                continue;
            };
            if !user.is_active {
                // Deactivated accounts must not mint fresh sessions (#5).
                crate::metrics::clients::pat_auth("inactive_owner");
                continue;
            }
            if let Ok(jwt) = rg_core::auth::jwt::generate_token_for(
                user.id,
                &user.username,
                &state.jwt_secret,
                1,
                user.token_version,
                Some(pat.id),
            ) {
                crate::metrics::clients::pat_auth("ok");
                return Ok(Some(jwt));
            }
        }
    }
    crate::metrics::clients::pat_auth("invalid_token");
    Ok(None)
}

/// Resolve a PAT to an actor id, requiring `required` (a repository scope such
/// as `repo:read` for a fetch or `repo:write` for a push) and an active owner
/// account (#5: deactivated accounts lose PAT access too).
///
/// `repo` is the `(owner, name)` the request is for, when it is known. A token
/// limited to some repositories is refused unless that repository is on its
/// list; with no repository to check (a job-id addressed stream) it is refused.
pub(crate) async fn pat_actor(
    db: &DatabaseConnection,
    token: &str,
    required: &str,
    repo: Option<(&str, &str)>,
) -> Option<i64> {
    pat_git_actor(db, token, required, repo)
        .await
        .map(|actor| actor.user_id)
}

/// A git-over-HTTP caller: the account, and the branches it may write when the
/// credential is a token limited to some (`None` = no limit).
pub(crate) struct GitActor {
    pub user_id: i64,
    pub writable_refs: Option<Vec<String>>,
}

/// [`pat_actor`], keeping the token's branch limit.
pub(crate) async fn pat_git_actor(
    db: &DatabaseConnection,
    token: &str,
    required: &str,
    repo: Option<(&str, &str)>,
) -> Option<GitActor> {
    let pat = resolve_pat(db, token).await?;
    if !rg_core::auth::pat_scope::has_scope(&pat.scopes, required) {
        return None;
    }
    if let Some(stored) = pat.repo_allowlist.as_deref() {
        let allow = rg_core::auth::pat_scope::parse_repo_allowlist(stored);
        match repo {
            Some((owner, name))
                if rg_core::auth::pat_scope::repo_in_allowlist(owner, name, &allow) => {}
            _ => return None,
        }
    }
    let user = rg_db::ops::user_ops::find_by_id(db, pat.user_id)
        .await
        .ok()??;
    user.is_active.then(|| GitActor {
        user_id: pat.user_id,
        writable_refs: pat
            .ref_allowlist
            .as_deref()
            .map(rg_core::auth::pat_scope::parse_ref_allowlist),
    })
}

/// Extract the authenticated user id from a git-over-HTTP request.
///
/// Supports both JWT session tokens and Personal Access Tokens (PATs),
/// presented either as `Authorization: Bearer <token>` or HTTP Basic auth
/// (`git clone https://user:<token>@host/...`). Returns `None` for anonymous
/// access (public repos still work; private repos are then rejected).
async fn extract_actor_id(
    db: &DatabaseConnection,
    headers: &axum::http::HeaderMap,
    jwt_secret: &str,
    required_scope: &str,
    repo: (&str, &str),
) -> Option<i64> {
    extract_git_actor(db, headers, jwt_secret, required_scope, repo)
        .await
        .map(|actor| actor.user_id)
}

/// [`extract_actor_id`], keeping the credential's branch limit. A session JWT has
/// none.
async fn extract_git_actor(
    db: &DatabaseConnection,
    headers: &axum::http::HeaderMap,
    jwt_secret: &str,
    required_scope: &str,
    repo: (&str, &str),
) -> Option<GitActor> {
    let auth_str = headers.get(header::AUTHORIZATION)?.to_str().ok()?;

    if let Some(token) = auth_str.strip_prefix("Bearer ") {
        // JWT session token first, then fall back to a PAT.
        if let Some(claims) = rg_core::auth::jwt::validate_token(token, jwt_secret) {
            // #5: enforce token_version revocation on git-over-HTTP too.
            return api::auth::validate_session(db, &claims)
                .await
                .map(|user_id| GitActor {
                    user_id,
                    writable_refs: None,
                });
        }
        return pat_git_actor(db, token, required_scope, Some(repo)).await;
    }

    if let Some(encoded) = auth_str.strip_prefix("Basic ") {
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?;
        let credentials = String::from_utf8(decoded).ok()?;
        let (username, password) = credentials.split_once(':')?;
        // Git clients carry the token in either the password (`user:token`) or
        // the username (`token:x-oauth-basic`) field — try both, JWT then PAT.
        for candidate in [password, username] {
            if candidate.is_empty() {
                continue;
            }
            if let Some(claims) = rg_core::auth::jwt::validate_token(candidate, jwt_secret) {
                // #5: enforce token_version revocation on git-over-HTTP too.
                if let Some(user_id) = api::auth::validate_session(db, &claims).await {
                    return Some(GitActor {
                        user_id,
                        writable_refs: None,
                    });
                }
                continue;
            }
            if let Some(actor) = pat_git_actor(db, candidate, required_scope, Some(repo)).await {
                return Some(actor);
            }
        }
    }

    None
}

/// Check repository access for git protocol.
///
/// - upload-pack (clone/fetch): can_read
/// - receive-pack (push): can_write
///
/// Returns Ok(()) if access is granted, or an error response.
///
/// When access is denied for an **anonymous** request (no valid credentials),
/// responds `401 Unauthorized` with a `WWW-Authenticate: Basic` challenge so
/// that `git` prompts for credentials (a username + PAT). An **authenticated**
/// actor that simply lacks permission gets `403 Forbidden`.
async fn check_git_access(
    db: &DatabaseConnection,
    owner: &str,
    repo_name: &str,
    actor_id: Option<i64>,
    require_write: bool,
) -> Result<(), (StatusCode, [(header::HeaderName, &'static str); 1], String)> {
    // Archived repositories are read-only. Say so when the caller already has
    // write permission; a stranger still gets the ordinary denial/401 below.
    if require_write {
        if let Ok(Some(repo)) =
            rg_core::repo::service::find_repo_by_owner_name(db, owner, repo_name).await
        {
            if repo.archived
                && matches!(
                    rg_core::repo::service::write_permission_repo(db, &repo, actor_id).await,
                    Ok(true)
                )
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    [(header::CONTENT_TYPE, "text/plain")],
                    "repository is archived".to_string(),
                ));
            }
        }
    }
    let access = if require_write {
        rg_core::repo::service::can_write(db, owner, repo_name, actor_id).await
    } else {
        rg_core::repo::service::can_read(db, owner, repo_name, actor_id).await
    };

    match access {
        Ok(true) => Ok(()),
        // Anonymous + denied → 401 with a Basic challenge so git prompts for
        // credentials. The String body carries the default text/plain type.
        Ok(false) if actor_id.is_none() => Err((
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"IronForge\"")],
            "authentication required".to_string(),
        )),
        // Authenticated but lacking permission → 403.
        Ok(false) => Err((
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "text/plain")],
            "access denied".to_string(),
        )),
        Err(e) => Err((
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain")],
            format!("repository not found: {}", e),
        )),
    }
}

/// Git Smart HTTP `/info/refs` endpoint.
///
/// CRITICAL: Content-Type handling (踩坑经验 #6)
///
/// The Git Smart HTTP protocol is VERY sensitive to Content-Type headers.
/// Incorrect Content-Type will cause `git` client to silently fail or
/// report "fatal: protocol error: bad line length character".
///
/// Correct Content-Types:
/// - info/refs response:
///   - upload-pack: `application/x-git-upload-pack-advertisement`
///   - receive-pack: `application/x-git-receive-pack-advertisement`
/// - request body (POST):
///   - upload-pack: `application/x-git-upload-pack-request`
///   - receive-pack: `application/x-git-receive-pack-request`
/// - response body (POST):
///   - upload-pack: `application/x-git-upload-pack-result`
///   - receive-pack: `application/x-git-receive-pack-result`
///
/// Common mistake: Using `text/plain` or wrong subtype will break git clients.
/// Always verify Content-Type matches the Git Smart HTTP spec exactly.
///
/// Strip `.git` suffix from repo name so both `owner/repo.git` and
/// `owner/repo` path formats resolve to the same bare repository.
fn strip_git_suffix(repo: &str) -> String {
    repo.strip_suffix(".git")
        .map(|s| s.to_string())
        .unwrap_or_else(|| repo.to_string())
}

async fn handle_info_refs(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Path((owner, repo)): axum::extract::Path<(String, String)>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    // Strip .git suffix so both `owner/repo.git` and `owner/repo` work
    let repo = strip_git_suffix(&repo);
    let service = params.get("service").map(|s| s.as_str()).unwrap_or("");

    // H-02: Validate owner/repo before constructing repository path
    if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            e.to_string(),
        );
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&repo) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            e.to_string(),
        );
    }

    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, repo));

    if !repo_path.exists() {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain")],
            "repository not found".to_string(),
        );
    }

    // Extract actor from auth header
    let require_write = service == "git-receive-pack";
    let actor_id = extract_actor_id(
        &state.db,
        &headers,
        &state.jwt_secret,
        if require_write {
            "repo:write"
        } else {
            "repo:read"
        },
        (&owner, &repo),
    )
    .await;

    // Check access
    if let Err(resp) = check_git_access(&state.db, &owner, &repo, actor_id, require_write).await {
        return resp;
    }

    // Check if client wants Protocol V2
    let wants_v2 = git_v2::wants_protocol_v2(&headers);

    match service {
        "git-upload-pack" | "git-receive-pack" => {
            if wants_v2 {
                // Protocol V2: send capability advertisement (refs sent via ls-refs command)
                return match build_v2_capability_advertisement() {
                    Ok(data) => {
                        let content_type = if service == "git-upload-pack" {
                            "application/x-git-upload-pack-advertisement"
                        } else {
                            "application/x-git-receive-pack-advertisement"
                        };
                        (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], data)
                    }
                    Err(e) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        [(header::CONTENT_TYPE, "text/plain")],
                        format!("error: {:#}", e),
                    ),
                };
            }

            // Protocol V1: send full ref advertisement
            let content_type = if service == "git-upload-pack" {
                "application/x-git-upload-pack-advertisement"
            } else {
                "application/x-git-receive-pack-advertisement"
            };

            match build_info_refs(&repo_path, service) {
                Ok(data) => (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], data),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    [(header::CONTENT_TYPE, "text/plain")],
                    format!("error: {:#}", e),
                ),
            }
        }
        _ => (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            "invalid or missing service parameter".to_string(),
        ),
    }
}

fn build_info_refs(repo_path: &std::path::Path, service: &str) -> Result<String> {
    let mut buf = String::new();
    // 踩坑 #1: # service= 行必须用 pkt-line 包裹，不能裸写
    let svc_line = format!("# service={}\n", service);
    buf.push_str(&format!("{:04x}", svc_line.len() + 4));
    buf.push_str(&svc_line);
    buf.push_str("0000");

    let repo = gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {:?}", repo_path))?;

    // Get all references (like git for-each-ref)
    let references = repo.references()?;
    let mut ref_list: Vec<(String, String)> = references
        .all()?
        .filter_map(|r| r.ok())
        .filter_map(|r| {
            let oid = r.target().try_id()?.to_owned();
            let name = String::from_utf8_lossy(r.name().as_bstr()).to_string();
            Some((oid.to_string(), name))
        })
        .collect();

    // Get HEAD SHA
    let head_sha = repo.head().ok().and_then(|head| {
        head.try_into_referent() // Returns Option<Reference>
            .and_then(|r| r.target().try_id().map(|id| id.to_string()))
    });

    if let Some(sha) = &head_sha {
        ref_list.insert(0, (sha.clone(), "HEAD".to_string()));
    }

    // `agent` comes from the one definition in rg-git so the version string has
    // a single source of truth across HTTP, SSH and V2.
    let caps = if service == "git-upload-pack" {
        format!(
            "multi_ack_detailed no-done side-band-64k thin-pack ofs-delta {}",
            rg_git::protocol::v2::AGENT_CAPABILITY
        )
    } else {
        // `delete-refs` is what allows `git push --delete`; SSH advertises it
        // through the same list in rg-git.
        format!(
            "report-status report-status-v2 delete-refs side-band-64k {}",
            rg_git::protocol::v2::AGENT_CAPABILITY
        )
    };

    if let Some((sha, refname)) = ref_list.first() {
        // First ref line carries capabilities after NUL separator
        // Format: <SHA> <refname>\0<capabilities>\n
        let payload = format!("{} {}\0{}\n", sha, refname, caps);
        let line = format!("{:04x}", payload.len() + 4);
        buf.push_str(&line);
        buf.push_str(&payload);
    } else {
        // Empty repository: send a dummy HEAD line with capabilities
        // Format: <null SHA> HEAD\0<capabilities>\n
        let null_sha = "0000000000000000000000000000000000000000";
        let payload = format!("{} HEAD\0{}\n", null_sha, caps);
        let line = format!("{:04x}", payload.len() + 4);
        buf.push_str(&line);
        buf.push_str(&payload);
    }

    for (sha, refname) in ref_list.iter().skip(1) {
        let payload = format!("{} {}\n", sha, refname);
        let line = format!("{:04x}", payload.len() + 4);
        buf.push_str(&line);
        buf.push_str(&payload);
    }

    buf.push_str("0000");
    Ok(buf)
}

/// Build Protocol V2 capability advertisement.
/// Format: version 2 + capabilities + flush
/// Manual pkt-line construction to avoid async in sync context.
fn build_v2_capability_advertisement() -> Result<String> {
    use std::io::Write;

    let mut buf = Vec::new();

    // 踩坑: Smart HTTP 要求 # service= 行用 pkt-line 包裹 + flush
    let svc_line = "# service=git-upload-pack\n";
    let len = svc_line.len() + 4;
    write!(buf, "{:04x}", len)?;
    buf.extend_from_slice(svc_line.as_bytes());
    buf.extend_from_slice(b"0000");

    // Helper to write pkt-line data (踩坑: pkt-line payload 末尾带 \n,
    // 长度头 = payload.len() + 4(头) + 1(\n); 用 write! 不是 writeln!)
    let write_pkt = |buf: &mut Vec<u8>, text: &str| {
        let payload = text.as_bytes();
        let len = payload.len() + 4 + 1; // +4 for hex header, +1 for trailing \n
        writeln!(buf, "{:04x}{}", len, text)?;
        Ok::<(), std::io::Error>(())
    };

    // Protocol version line
    write_pkt(&mut buf, "version 2")?;
    for capability in rg_git::protocol::v2::ADVERTISED_CAPABILITIES {
        write_pkt(&mut buf, capability)?;
    }

    // Flush packet
    buf.extend_from_slice(b"0000");

    Ok(String::from_utf8(buf)?)
}

/// Default wall-clock deadline for one git smart-protocol streaming call.
const DEFAULT_GIT_STREAM_TIMEOUT_SECS: u64 = 3600;

/// Wall-clock deadline applied to a single git upload-pack/receive-pack call.
///
/// Without a deadline, a client that stalls mid-transfer — or starts an
/// oversized pack negotiation and then stops reading — ties up a connection
/// and its task indefinitely: a slowloris-style resource-exhaustion vector.
///
/// The default is deliberately generous (1 hour) because cloning a genuinely
/// large repository is long-running and must not be cut off. Override with
/// `IRONFORGE_GIT_STREAM_TIMEOUT_SECS`; `0` disables the deadline.
///
/// T38 note: upload-pack responses are now written to the client while they are
/// produced, so the status line is committed before the first pack byte exists.
/// The deadline still bounds the server's work — when it fires the write half is
/// dropped, the blocking pack generator fails on the closed pipe and stops — but
/// the client no longer receives `504 GATEWAY_TIMEOUT`: it sees a truncated
/// stream (`early EOF`). Only receive-pack, whose response is a few hundred
/// bytes produced after the whole push is validated, can still answer with a
/// status code.
fn git_stream_timeout() -> std::time::Duration {
    static TIMEOUT: std::sync::LazyLock<std::time::Duration> = std::sync::LazyLock::new(|| {
        let secs = std::env::var("IRONFORGE_GIT_STREAM_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_GIT_STREAM_TIMEOUT_SECS);
        if secs == 0 {
            // Explicit opt-out: effectively unbounded (≈136 years).
            std::time::Duration::from_secs(u32::MAX as u64)
        } else {
            std::time::Duration::from_secs(secs)
        }
    });
    *TIMEOUT
}

/// Buffer between a git handler and the HTTP body while a response is streamed.
///
/// This is the entire memory budget of an upload-pack response (T38): the pack
/// is encoded straight into it and the body drains it as the client reads, so a
/// slow client backpressures the encoder instead of growing a buffer.
const GIT_STREAM_PIPE: usize = 64 * 1024;

/// Report how a streamed git response ended.
///
/// Upload-pack answers `200 OK` before the pack exists, so an error can no
/// longer become a status code — the client only sees `early EOF`. The log is
/// the only place the real reason survives, hence `error!` rather than `debug!`.
fn log_git_stream_outcome(
    what: &'static str,
    repo: &str,
    outcome: std::result::Result<anyhow::Result<()>, tokio::time::error::Elapsed>,
) {
    match outcome {
        Ok(Ok(())) => tracing::debug!(repo, what, "streamed git response finished"),
        Ok(Err(error)) => {
            tracing::error!(repo, what, error = %format!("{error:#}"), "git response stream failed")
        }
        Err(_elapsed) => tracing::warn!(
            repo,
            what,
            "git response stream exceeded the deadline; body cut short"
        ),
    }
}

/// Turn a git handler into an HTTP response that streams its output (T38).
///
/// The handler runs on its own task writing into a bounded duplex; the body
/// reads the other half, so the pack never exists in memory. The status line is
/// `200 OK` from the start: git's own framing carries any later failure, and the
/// client reports it as `early EOF`.
fn streamed_git_response<F, Fut>(
    repo_label: String,
    what: &'static str,
    content_type: &'static str,
    handler: F,
) -> Response
where
    F: FnOnce(tokio::io::DuplexStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send,
{
    let (body_read, handler_write) = tokio::io::duplex(GIT_STREAM_PIPE);
    tokio::spawn(async move {
        let outcome = tokio::time::timeout(git_stream_timeout(), handler(handler_write)).await;
        log_git_stream_outcome(what, &repo_label, outcome);
    });

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type)],
        Body::from_stream(tokio_util::io::ReaderStream::new(body_read)),
    )
        .into_response()
}

async fn handle_git_upload_pack(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Path((owner, repo)): axum::extract::Path<(String, String)>,
    body: axum::body::Body,
) -> Response {
    // Strip .git suffix so both `owner/repo.git` and `owner/repo` work
    let repo = strip_git_suffix(&repo);
    // H-02: Validate owner/repo before constructing repository path
    if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            Body::from(e.to_string()),
        )
            .into_response();
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&repo) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            Body::from(e.to_string()),
        )
            .into_response();
    }

    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, repo));

    if !repo_path.exists() {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/x-git-upload-pack-result")],
            Body::from("repository not found"),
        )
            .into_response();
    }

    // Check read access
    let actor_id = extract_actor_id(
        &state.db,
        &headers,
        &state.jwt_secret,
        "repo:read",
        (&owner, &repo),
    )
    .await;
    if let Err(resp) = check_git_access(&state.db, &owner, &repo, actor_id, false).await {
        return (resp.0, resp.1, Body::from(resp.2)).into_response();
    }

    // Check if client wants Protocol V2
    let wants_v2 = git_v2::wants_protocol_v2(&headers);

    if wants_v2 {
        // Protocol V2: stream the request body straight into the handler, and
        // stream the response out as the handler writes it (T38). Buffering the
        // request made memory proportional to its size; buffering the response
        // (`read_to_end` into a Vec) made it proportional to the pack — 1.2 GB
        // for a large clone.
        let pipe_read = crate::body_reader::BodyReader::new(body.into_data_stream());
        let repo_label = format!("{owner}/{repo}");
        let repo_for_task = repo_path.clone();
        return streamed_git_response(
            repo_label,
            "upload-pack v2",
            "application/x-git-upload-pack-result",
            move |writer| async move {
                rg_git::protocol::v2::handle_v2_http(&repo_for_task, pipe_read, writer).await
            },
        );
    }

    // Protocol V1: same shape, streamed request in and streamed response out.
    let pipe_read = crate::body_reader::BodyReader::new(body.into_data_stream());
    let repo_label = format!("{owner}/{repo}");
    let repo_for_task = repo_path.clone();
    streamed_git_response(
        repo_label,
        "upload-pack v1",
        "application/x-git-upload-pack-result",
        move |writer| async move {
            rg_git::protocol::upload_pack::handle_upload_pack_http(
                &repo_for_task,
                pipe_read,
                writer,
            )
            .await
        },
    )
}

async fn handle_git_receive_pack(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Path((owner, repo)): axum::extract::Path<(String, String)>,
    body: axum::body::Body,
) -> impl IntoResponse {
    // Strip .git suffix so both `owner/repo.git` and `owner/repo` work
    let repo = strip_git_suffix(&repo);
    // H-02: Validate owner/repo before constructing repository path
    if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            Body::from(e.to_string()),
        );
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&repo) {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain")],
            Body::from(e.to_string()),
        );
    }

    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, repo));

    if !repo_path.exists() {
        return (
            StatusCode::NOT_FOUND,
            [(
                header::CONTENT_TYPE,
                "application/x-git-receive-pack-result",
            )],
            Body::from("repository not found"),
        );
    }

    // Check write access
    let git_actor = extract_git_actor(
        &state.db,
        &headers,
        &state.jwt_secret,
        "repo:write",
        (&owner, &repo),
    )
    .await;
    let actor_id = git_actor.as_ref().map(|actor| actor.user_id);
    // The branches a limited token may write, as full refs; `None` = no limit.
    let writable_refs = git_actor
        .and_then(|actor| actor.writable_refs)
        .map(|allow| rg_core::auth::pat_scope::ref_allowlist_full_patterns(&allow));
    if let Err(resp) = check_git_access(&state.db, &owner, &repo, actor_id, true).await {
        return (resp.0, resp.1, Body::from(resp.2));
    }

    let repo_model = match find_repo_by_name(&state.db, &owner, &repo).await {
        Ok(Some(repo_model)) => repo_model,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                [(
                    header::CONTENT_TYPE,
                    "application/x-git-receive-pack-result",
                )],
                Body::from("repository not found"),
            );
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(
                    header::CONTENT_TYPE,
                    "application/x-git-receive-pack-result",
                )],
                Body::from(format!("failed to load repository: {:#}", e)),
            );
        }
    };
    let protection_rules = match rg_core::branch_protection::organization::all_for_repo(
        &state.db,
        repo_model.id,
    )
    .await
    {
        Ok(rules) => rules,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(
                    header::CONTENT_TYPE,
                    "application/x-git-receive-pack-result",
                )],
                Body::from(format!("failed to load branch protections: {:#}", e)),
            );
        }
    };
    let tag_protection_rules =
        match rg_db::ops::protected_tag_ops::list_by_repo(&state.db, repo_model.id).await {
            Ok(rules) => rules,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    [(
                        header::CONTENT_TYPE,
                        "application/x-git-receive-pack-result",
                    )],
                    Body::from(format!("failed to load tag protections: {:#}", e)),
                );
            }
        };

    // Stream the pack instead of buffering it: the previous `Bytes` extractor
    // held the entire push in memory, and it was read *before* the access check
    // above, so an unauthenticated client could make the server buffer an
    // arbitrarily large body.
    let pipe_read = crate::body_reader::BodyReader::new(body.into_data_stream());

    let (buf_reader, mut buf_writer) = tokio::io::duplex(64 * 1024);
    // T38: unlike upload-pack, this side is deliberately **not** streamed.
    //
    // The response is the report-status of a push: a few hundred bytes, decided
    // only after the whole pack has been read, indexed, checked against branch
    // protection and the refs updated. Streaming it would mean committing to
    // `200 OK` before any of that runs, so a rejected push (protected branch,
    // non-fast-forward, hook failure) could no longer be reported as a failure.
    // Buffering a kilobyte is the cheaper trade, and it keeps `Vec` here on
    // purpose — do not "fix" this into a stream without moving the protocol
    // status out of the HTTP status line first.
    let reader_task = tokio::spawn(async move {
        let mut buf_reader = buf_reader;
        let mut output = Vec::new();
        let _ = buf_reader.read_to_end(&mut output).await;
        output
    });

    // Shared with the direct-commit path (contents API / review suggestions):
    // one implementation of wildcard matching and allowlist semantics.
    let require_signed_refs =
        rg_core::branch_protection::service::signed_commit_required_patterns(&protection_rules);
    let mut rejected_refs =
        rg_core::branch_protection::service::direct_push_rejections(&protection_rules, actor_id);
    rejected_refs.extend(tag_protection_rejected_refs(tag_protection_rules, actor_id));
    // The agent draft area (#18): a namespace whose gate is closed (expired, or
    // cleaned up) refuses pushes to its directory — that is the "close first,
    // delete later" half of the TTL. An open namespace refuses only the
    // directory itself, which is not a branch.
    //
    // A failed lookup refuses the push rather than letting it through: the
    // namespace is what says whether the agent may write here, so "we could not
    // tell" must not read as "yes".
    let draft_namespaces =
        match rg_db::ops::agent_draft_ops::list_by_repo(&state.db, repo_model.id).await {
            Ok(namespaces) => namespaces,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    [(
                        header::CONTENT_TYPE,
                        "application/x-git-receive-pack-result",
                    )],
                    Body::from(format!("failed to load draft namespaces: {:#}", error)),
                );
            }
        };
    rejected_refs.extend(rg_core::repo::draft::push_rejections(
        &draft_namespaces,
        chrono::Utc::now(),
    ));
    // `git push --delete` runs the same policy as
    // `DELETE /repos/{o}/{n}/branches/{x}`: the branch limit, the default
    // branch, protection rules and open pull requests. The guard owns the
    // deletion (it is the same service call) and returns the reason the client
    // sees in report-status.
    let on_delete = {
        let repo_label = format!("{owner}/{repo}");
        let db = state.db.clone();
        let repo = repo_model.clone();
        let repo_path = repo_path.clone();
        let headers = headers.clone();
        let actor = actor_id;
        move |refname: String, expected_sha: Option<String>| -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<(), String>> + Send>,
            > {
                let db = db.clone();
                let repo = repo.clone();
                let repo_path = repo_path.clone();
                let headers = headers.clone();
                let repo_label = repo_label.clone();
                Box::pin(async move {
                    let branch = refname
                        .strip_prefix("refs/heads/")
                        .unwrap_or(&refname)
                        .to_string();
                    match rg_core::repo::branch::delete_branch(
                        &db, &repo, &repo_path, &branch, expected_sha.as_deref(), false,
                    )
                    .await
                    {
                        Ok(report) => {
                            if let Some(user_id) = actor {
                                crate::api::audit::record_write(
                                    &db,
                                    user_id,
                                    "repo.branch_delete",
                                    "repo",
                                    Some(repo.id),
                                    &repo_label,
                                    &headers,
                                    serde_json::json!({
                                        "branch": report.branch,
                                        "sha": report.sha,
                                        "via": "git_push",
                                    }),
                                )
                                .await;
                            }
                            Ok(())
                        }
                        Err(error) => Err(rg_core::repo::branch::delete_branch_message(&error)),
                    }
                })
            }
    };

    // Secret-scan audit events are emitted by `rg-git` while this push is being
    // processed; register the task so they come back here instead of being lost.
    let mut secret_scan_audit = SecretScanAudit::begin();
    let on_applied = |ref_order: &mut RefUpdateGuard, ref_updates: &[RefUpdate]| {
        let secret_scan_events = secret_scan_audit
            .as_mut()
            .map(SecretScanAudit::drain)
            .unwrap_or_default();
        spawn_post_push_hooks(
            ref_order,
            &state,
            (&owner, &repo),
            repo_path.clone(),
            ref_updates.to_vec(),
            actor_id,
            secret_scan_events,
        );
    };

    let push_result = tokio::time::timeout(
        git_stream_timeout(),
        rg_git::protocol::receive_pack::handle_receive_pack_http_with_rejections(
            &repo_path,
            pipe_read,
            &mut buf_writer,
            rejected_refs,
            require_signed_refs,
            writable_refs,
            Some(&on_delete),
            on_applied,
        ),
    )
    .await;

    drop(secret_scan_audit);

    match push_result {
        Ok(Ok(_)) => {
            let _ = buf_writer.flush().await;
            drop(buf_writer);
            let output = reader_task.await.unwrap_or_default();

            (
                StatusCode::OK,
                [(
                    header::CONTENT_TYPE,
                    "application/x-git-receive-pack-result",
                )],
                Body::from(output),
            )
        }
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain")],
            Body::from(format!("error: {:#}", e)),
        ),
        Err(_elapsed) => {
            // Dropping the future kills the child git process (spawned with
            // `kill_on_drop`), so an abandoned push cannot keep running.
            drop(buf_writer);
            reader_task.abort();
            tracing::warn!(
                owner = %owner,
                repo = %repo,
                "git receive-pack exceeded the streaming deadline"
            );
            (
                StatusCode::GATEWAY_TIMEOUT,
                [(header::CONTENT_TYPE, "text/plain")],
                Body::from("git operation timed out"),
            )
        }
    }
}

/// Secret-scan audit events come from `rg-git`, which has no database: its
/// scanner reports through a process-wide sink, and the caller persists them
/// (`docs/design/ci.md` §5 left exactly this gap for the push path).
///
/// The sink is one global callback shared by every push, while the audit rows
/// need the repository of the push that produced the event. Events are
/// therefore routed back to the receive-pack task that is scanning them —
/// `tokio::task::try_id()` inside the (synchronous) callback is that same task.
/// Events arriving with no registered task are dropped rather than attributed
/// to the wrong repository.
type SecretScanSinks = std::sync::Mutex<
    std::collections::HashMap<
        tokio::task::Id,
        tokio::sync::mpsc::UnboundedSender<rg_git::secret_scan::AuditEvent>,
    >,
>;

fn secret_scan_sinks() -> &'static SecretScanSinks {
    static SINKS: std::sync::OnceLock<SecretScanSinks> = std::sync::OnceLock::new();
    SINKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn install_secret_scan_sink() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        rg_git::secret_scan::set_audit_sink(std::sync::Arc::new(
            |event: &rg_git::secret_scan::AuditEvent| {
                let Some(task) = tokio::task::try_id() else {
                    return;
                };
                let sinks = secret_scan_sinks()
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if let Some(sender) = sinks.get(&task) {
                    let _ = sender.send(event.clone());
                }
            },
        ));
    });
}

/// The audit events of the current receive-pack call. Dropping it unregisters
/// the task, so an aborted or panicking push cannot leak its slot.
struct SecretScanAudit {
    task: tokio::task::Id,
    receiver: tokio::sync::mpsc::UnboundedReceiver<rg_git::secret_scan::AuditEvent>,
}

impl SecretScanAudit {
    /// `None` outside a tokio task (the scanner then has no task to route to).
    fn begin() -> Option<Self> {
        let task = tokio::task::try_id()?;
        install_secret_scan_sink();
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        secret_scan_sinks()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(task, sender);
        Some(Self { task, receiver })
    }

    fn drain(&mut self) -> Vec<rg_git::secret_scan::AuditEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.receiver.try_recv() {
            events.push(event);
        }
        events
    }
}

impl Drop for SecretScanAudit {
    fn drop(&mut self) {
        secret_scan_sinks()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.task);
    }
}

/// Persist the secret-scan events of one push. The details carry the ref, path,
/// rule name and counters only — never the matched text.
async fn record_secret_scan_events(
    db: &DatabaseConnection,
    repo_id: i64,
    repo_label: &str,
    actor_id: Option<i64>,
    events: &[rg_git::secret_scan::AuditEvent],
) {
    for event in events {
        let details = serde_json::json!({
            "via": "git_push",
            "ref": event.refname,
            "path": event.path,
            "rule": event.rule.map(|rule| rule.name()),
            "files": event.files,
            "reason": event.reason,
        })
        .to_string();
        let action = format!("repo.{}", event.kind.name());
        rg_core::audit::record(
            db,
            actor_id,
            None,
            &action,
            Some("repo"),
            Some(repo_id),
            Some(repo_label),
            None,
            None,
            Some(&details),
        )
        .await;
    }
}

/// Queue effects (PR head sync, CI, webhooks, event log) while holding the
/// guard used to apply these ref updates.
pub fn spawn_post_push_hooks(
    ref_order: &mut RefUpdateGuard,
    state: &AppState,
    (owner, repo): (&str, &str),
    repo_path: std::path::PathBuf,
    ref_updates: Vec<RefUpdate>,
    pushed_by: Option<i64>,
    secret_scan_events: Vec<rg_git::secret_scan::AuditEvent>,
) {
    if secret_scan_events.is_empty() && !ref_updates.iter().any(|update| update.status == "ok") {
        return;
    }
    let state = state.clone();
    let owner = owner.to_string();
    let repo = repo.to_string();

    ref_order.enqueue(async move {
        post_push_hooks(
            &PostPushParams {
                db: &state.db,
                repo_path: &repo_path,
                repo_root: &state.repo_root,
                owner: &owner,
                repo_name: &repo,
                docker_enabled: state.docker_enabled,
                external_runners: state.external_runners,
                allow_host_execution: state.allow_host_execution,
                jwt_secret: &state.jwt_secret,
                notification_hub: &state.notification_hub,
                smtp_config: &state.smtp_config,
                ci_engine: &*state.ci_engine,
                external_url: state.external_url.as_deref(),
                pushed_by,
                secret_scan_events: &secret_scan_events,
            },
            &ref_updates,
        )
        .await;
    });
}

/// Parameters for post-push hooks.
struct PostPushParams<'a> {
    db: &'a DatabaseConnection,
    repo_path: &'a std::path::Path,
    repo_root: &'a std::path::Path,
    owner: &'a str,
    repo_name: &'a str,
    docker_enabled: bool,
    external_runners: bool,
    allow_host_execution: bool,
    jwt_secret: &'a str,
    notification_hub: &'a ws::NotificationHub,
    smtp_config: &'a Option<rg_core::email::SmtpConfig>,
    ci_engine: &'a dyn rg_core::ci::CiTrigger,
    external_url: Option<&'a str>,
    /// The account that moved the ref (git push credential or REST file commit).
    /// Recorded in the push event so the actor stays traceable; the commit author
    /// of a pushed commit is whatever the client wrote and is not rewritten.
    pushed_by: Option<i64>,
    /// Secret-scan audit events produced by the receive-pack call that moved
    /// these refs (`rg-git` cannot write them itself).
    secret_scan_events: &'a [rg_git::secret_scan::AuditEvent],
}

const TASK_CI_TRIGGERED_EMAIL: &str = "ci.triggered_email";

#[derive(serde::Serialize, serde::Deserialize)]
struct CiTriggeredEmail {
    recipient_id: i64,
    repo_id: i64,
    subject: String,
    body: String,
}

fn tag_protection_rejected_refs(
    protections: Vec<rg_db::entities::protected_tag::Model>,
    actor_id: Option<i64>,
) -> Vec<(String, String)> {
    rg_core::branch_protection::service::tag_protection_rejected_refs(&protections, actor_id)
}

/// Post-push hook: trigger CI pipeline and webhook for push events.
async fn post_push_hooks(
    params: &PostPushParams<'_>,
    ref_updates: &[rg_git::protocol::receive_pack::RefUpdate],
) {
    let PostPushParams {
        db,
        repo_path,
        repo_root,
        owner,
        repo_name,
        docker_enabled,
        external_runners,
        allow_host_execution,
        jwt_secret,
        notification_hub,
        smtp_config,
        ci_engine,
        external_url,
        pushed_by,
        secret_scan_events: _,
    } = params;

    // Find repo_id from DB
    let repo_model = find_repo_by_name(db, owner, repo_name).await;

    let repo_model = match repo_model {
        Ok(Some(r)) => r,
        _ => {
            tracing::warn!(owner = %owner, repo = %repo_name, "Post-push: repo not found in DB, skipping hooks");
            return;
        }
    };
    let repo_id = repo_model.id;
    let repo_owner_id = repo_model.owner_id;
    let default_ref = format!("refs/heads/{}", repo_model.default_branch);
    if let Some(update) = ref_updates
        .iter()
        .find(|update| update.status == "ok" && update.refname == default_ref)
    {
        if let Err(error) = rg_core::search::git_sizes::invalidate_default_ref(
            db,
            repo_id,
            &repo_model.default_branch,
            &update.new_sha,
        )
        .await
        {
            tracing::warn!(repo_id, %error, "could not invalidate repository size observation");
        }
    }

    // Secret-scan audit trail for the push that just moved these refs (T04's
    // scanner reported it through a sink because `rg-git` has no database).
    if !params.secret_scan_events.is_empty() {
        record_secret_scan_events(
            db,
            repo_id,
            &format!("{owner}/{repo_name}"),
            *pushed_by,
            params.secret_scan_events,
        )
        .await;
    }

    for update in ref_updates {
        if update.status != "ok" {
            continue;
        }

        // The agent draft area (#18): a branch under a registered draft
        // namespace is pushed by an agent whose work nobody has reviewed yet.
        // It runs CI and lands in `repo_events` (the agent waits for its own
        // push there), but it must not wake anyone: no push webhook, no branch
        // webhook, no WebSocket fan-out, no mail.
        let is_draft = rg_core::repo::draft::find_namespace(db, repo_id, &update.refname)
            .await
            .ok()
            .flatten()
            .is_some();

        tracing::info!(
            refname = %update.refname,
            new_sha = %update.new_sha,
            draft = is_draft,
            "Post-push: triggering hooks"
        );

        // 0. Branch protection audit: log if push targets a protected branch
        if let Some(branch_name) = update.refname.strip_prefix("refs/heads/") {
            if !update.new_sha.chars().all(|character| character == '0') {
                match rg_core::pull_request::head_sync::sync_pr_head_on_push(
                    db,
                    repo_id,
                    branch_name,
                    &update.new_sha,
                )
                .await
                {
                    Ok(synced) => {
                        // Mirror the pushed head into refs/pull/<n>/head so
                        // `git fetch <url> refs/pull/<n>/head` works and keeps
                        // working after the head branch is deleted.
                        // (For a fork pull request the pushed repository is the
                        // fork: the ref belongs in the target repository, which
                        // `publish_head_ref` copies the objects into.)
                        for entry in &synced {
                            let pr = &entry.pull_request;
                            if let Err(error) = rg_core::pull_request::publish_head_ref(
                                db,
                                repo_root,
                                pr,
                                &update.new_sha,
                            )
                            .await
                            {
                                tracing::warn!(%error, number = pr.number, "could not update pull-request head ref");
                            }
                        }
                        if let Err(error) = rg_core::pull_request::try_auto_merges_for_head_commit(
                            db,
                            repo_root,
                            repo_id,
                            &update.new_sha,
                        )
                        .await
                        {
                            tracing::warn!(%error, "auto-merge evaluation after push failed");
                        }
                        if let Err(error) =
                            rg_core::pull_request::merge_queue::process_for_head_commit_with_ci(
                                db,
                                repo_root,
                                repo_id,
                                &update.new_sha,
                                &rg_core::pull_request::merge_queue::MergeQueueCi {
                                    trigger: params.ci_engine,
                                    docker_enabled: params.docker_enabled,
                                    external_runners: params.external_runners,
                                    allow_host_execution: params.allow_host_execution,
                                    jwt_secret: Some(params.jwt_secret),
                                    external_url: params.external_url,
                                },
                            )
                            .await
                        {
                            tracing::warn!(%error, "merge queue evaluation after push failed");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "failed to refresh PR head SHA after push")
                    }
                }
            }
            match rg_db::ops::protected_branch_ops::find_by_repo_and_branch(
                db,
                repo_id,
                branch_name,
            )
            .await
            {
                Ok(Some(_protection)) => {
                    tracing::info!(
                        branch = %branch_name,
                        "Post-push: protected branch update accepted by pre-receive rules"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to check branch protection");
                }
                _ => {}
            }
        }

        // 1. Trigger CI pipeline if .ironforge-ci.yml exists
        if ci_engine.has_ci_config(repo_path, &update.new_sha) {
            match ci_engine
                .trigger_pipeline(rg_core::ci::TriggerPipelineParams {
                    db,
                    repo_path,
                    repo_id,
                    commit_sha: &update.new_sha,
                    ref_name: &update.refname,
                    trigger_type: "push",
                    // The pusher (git credential or REST file commit). `None`
                    // when the push carries no account (deleted user, anonymous
                    // or internal push): such triggers are neither limited nor
                    // counted by the agent quota (`rg_ci::quota`).
                    triggered_by: *pushed_by,
                    docker_enabled: *docker_enabled,
                    external_runners: *external_runners,
                    // A draft branch never gets host execution (#18): its CI
                    // config is the pusher's own, and no one reviews a draft.
                    allow_host_execution: *allow_host_execution && !is_draft,
                    jwt_secret: Some(jwt_secret),
                    external_url: *external_url,
                })
                .await
            {
                Ok(pipeline_id) => {
                    tracing::info!(pipeline_id, draft = is_draft, "CI pipeline triggered");

                    if is_draft {
                        // The pipeline exists and will run; the human-facing
                        // channels stay quiet (§5.3 of the design).
                        tracing::debug!(
                            pipeline_id,
                            refname = %update.refname,
                            "draft branch: no CI notification or email"
                        );
                    } else {
                        // Push real-time notification to repo owner
                        ws::push_notification(
                            notification_hub,
                            repo_owner_id,
                            "ci_triggered",
                            serde_json::json!({
                                "pipeline_id": pipeline_id,
                                "repo": format!("{}/{}", owner, repo_name),
                                "ref": update.refname,
                                "commit": update.new_sha,
                            }),
                        );

                        // SMTP delivery and retries run independently of the
                        // ordered push hooks. The worker rechecks preferences.
                        if smtp_config.is_some() {
                            let subject = format!(
                                "[IronForge] CI pipeline #{} triggered for {}/{}",
                                pipeline_id, owner, repo_name
                            );
                            let body = format!(
                                "A CI pipeline has been triggered for repository {}/{} on branch {}.\n\nCommit: {}\nPipeline ID: {}",
                                owner, repo_name, update.refname, update.new_sha, pipeline_id
                            );
                            let payload = serde_json::json!(CiTriggeredEmail {
                                recipient_id: repo_owner_id,
                                repo_id,
                                subject,
                                body,
                            });
                            let queue =
                                rg_core::background_jobs::BackgroundJobQueue::new((*db).clone());
                            if let Err(error) =
                                queue.enqueue(TASK_CI_TRIGGERED_EMAIL, &payload).await
                            {
                                tracing::error!(
                                    pipeline_id,
                                    %error,
                                    "failed to enqueue CI notification email"
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to trigger CI pipeline");
                }
            }
        }

        // 2. Trigger push webhook
        let payload = serde_json::json!({
            "ref": update.refname,
            "before": update.old_sha,
            "after": update.new_sha,
            "pushed_by": pushed_by,
            "repository": {
                "owner": owner,
                "name": repo_name,
            },
        });

        // A draft push is still an event the agent can wait on
        // (`GET /repos/.../events`); it is simply not delivered to anyone.
        let push_event = if is_draft {
            rg_core::webhook::service::trigger_event_quietly(db, repo_id, "push", &payload).await
        } else {
            rg_core::webhook::service::trigger_event(db, repo_id, "push", &payload).await
        };
        if let Err(e) = push_event {
            tracing::warn!(error = %e, "Failed to trigger push webhook");
        }

        // 3. Trigger branch/tag-specific webhooks. A draft branch produces
        // neither: `branch.created` / `branch.deleted` are exactly the
        // human-facing notifications the area exists to suppress (and the
        // design keeps them out of the event log too).
        if is_draft {
            tracing::debug!(
                refname = %update.refname,
                "draft branch: no branch/tag webhook"
            );
        } else if let Some(branch_name) = update.refname.strip_prefix("refs/heads/") {
            if update.new_sha.is_empty()
                || update.new_sha == "0000000000000000000000000000000000000000"
            {
                // An abbreviated delete also has an empty old SHA.
                if let Err(e) =
                    rg_core::webhook::service::trigger_branch_deleted(db, repo_id, branch_name)
                        .await
                {
                    tracing::warn!(
                        "Failed to trigger branch.deleted webhook for {}: {e}",
                        branch_name
                    );
                }
            } else if update.old_sha.is_empty()
                || update.old_sha == "0000000000000000000000000000000000000000"
            {
                if let Err(e) =
                    rg_core::webhook::service::trigger_branch_created(db, repo_id, branch_name)
                        .await
                {
                    tracing::warn!(
                        "Failed to trigger branch.created webhook for {}: {e}",
                        branch_name
                    );
                }
            }
        } else if let Some(tag_name) = update.refname.strip_prefix("refs/tags/") {
            if update.old_sha.is_empty()
                || update.old_sha == "0000000000000000000000000000000000000000"
            {
                // New tag created
                if let Err(e) =
                    rg_core::webhook::service::trigger_tag_created(db, repo_id, tag_name).await
                {
                    tracing::warn!(
                        "Failed to trigger tag.created webhook for {}: {e}",
                        tag_name
                    );
                }
            } else if update.new_sha.is_empty()
                || update.new_sha == "0000000000000000000000000000000000000000"
            {
                // Tag deleted
                if let Err(e) =
                    rg_core::webhook::service::trigger_tag_deleted(db, repo_id, tag_name).await
                {
                    tracing::warn!(
                        "Failed to trigger tag.deleted webhook for {}: {e}",
                        tag_name
                    );
                }
            }
        }

        // Push real-time notification for push event. A draft push is silent
        // here as well: the agent already has what it needs in the event log.
        if !is_draft {
            ws::push_notification(
                notification_hub,
                repo_owner_id,
                "push",
                serde_json::json!({
                    "repo": format!("{}/{}", owner, repo_name),
                    "ref": update.refname,
                    "commit": update.new_sha,
                }),
            );
        }
    }

    // Schedule the outgoing mirror separately. The ordered hook can finish
    // while the mirror reads and sends refs, so a later push can reach CI.
    let accepted = ref_updates.iter().any(|update| update.status == "ok");
    if accepted {
        let enc_key = rg_core::auth::encryption::derive_key(jwt_secret);
        if let Err(e) = rg_core::mirror::push_service::schedule_push_after_receive(
            db,
            &repo_model,
            repo_path,
            &enc_key,
        )
        .await
        {
            tracing::warn!(
                owner = %owner,
                repo = %repo_name,
                error = %e,
                "failed to schedule push mirror"
            );
        }
    }
}

/// Find a repository by owner name (user or org) and repo name (DB lookup).
async fn find_repo_by_name(
    db: &DatabaseConnection,
    owner: &str,
    name: &str,
) -> anyhow::Result<Option<rg_db::entities::repository::Model>> {
    Ok(rg_core::repo::service::find_repo_by_owner_name(db, owner, name).await?)
}

// ── Runner Watchdog ───────────────────────────────────────

/// One-time recovery at startup: find all jobs left in "assigned" or "running"
/// state from a previous server instance and mark them as failed to prevent
/// duplicate execution after restart.
async fn recover_orphaned_jobs(db: &DatabaseConnection) {
    tracing::info!("Startup recovery: scanning for orphaned jobs...");

    // Find all assigned/running jobs — these are orphans from a prior crash/restart.
    match rg_db::ops::pipeline_ops::find_stuck_jobs(db, 0).await {
        Ok(orphans) => {
            if orphans.is_empty() {
                tracing::info!("Startup recovery: no orphaned jobs found");
            } else {
                tracing::warn!(
                    count = orphans.len(),
                    "Startup recovery: found {} orphaned jobs (assigned/running), marking as failed",
                    orphans.len()
                );
                for job in &orphans {
                    let job_id = job.id;
                    if let Err(e) = rg_db::ops::pipeline_ops::mark_job_timeout(db, job_id).await {
                        tracing::error!(
                            job_id,
                            error = %e,
                            "Startup recovery: failed to mark orphaned job as failed"
                        );
                    } else {
                        tracing::warn!(
                            job_id,
                            status = %job.status,
                            "Startup recovery: marked orphaned job as failed"
                        );
                    }
                }
            }
        }
        Err(e) => {
            tracing::error!(
                error = %e,
                "Startup recovery: failed to scan for orphaned jobs"
            );
        }
    }
}

/// Build and spawn the QUEUE-001 background job worker with the server's
/// handlers: `webhook.deliver` (transport-failure retries recorded in
/// `webhook_deliveries`), `email.send` (SMTP retry; skipped silently when
/// SMTP is not configured, mirroring the direct-send semantics), CI notice
/// delivery with preference checks for each attempt, and a
/// periodic mirror-sync tick driving `sync_due_mirrors` (each mirror keeps
/// its own `next_sync_at` cadence).
fn spawn_background_job_worker(state: AppState) {
    use rg_core::background_jobs::{
        BackgroundJobQueue, BackgroundJobWorker, JobHandler, PeriodicTask, TASK_EMAIL_SEND,
        TASK_WEBHOOK_DELIVER,
    };
    use std::sync::Arc;

    let worker_db = state.db.clone();

    // email.send — retry notification emails through SMTP.
    let smtp_config = state.smtp_config.clone();
    let email_handler: JobHandler = Arc::new(move |payload| {
        let smtp = smtp_config.clone();
        Box::pin(async move {
            let Some(smtp) = smtp else {
                // SMTP removed after the retry was scheduled — drop the job.
                return Ok(());
            };
            let to = payload["to"].as_str().unwrap_or_default();
            let subject = payload["subject"].as_str().unwrap_or_default();
            let message = payload["message"].as_str().unwrap_or_default();
            let action_url = payload["action_url"].as_str();
            if to.is_empty() || subject.is_empty() {
                anyhow::bail!("email retry payload is missing 'to' or 'subject'");
            }
            rg_core::email::send_html_notification(&smtp, to, subject, message, action_url)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))
        })
    });

    let ci_email_db = state.db.clone();
    let ci_email_smtp = state.smtp_config.clone();
    let ci_email_handler: JobHandler = Arc::new(move |payload| {
        let db = ci_email_db.clone();
        let smtp = ci_email_smtp.clone();
        Box::pin(async move {
            let Some(smtp) = smtp else {
                return Ok(());
            };
            let mail: CiTriggeredEmail = serde_json::from_value(payload)?;
            let outcome = rg_core::notification::dispatch::dispatch_email_only(
                &db,
                Some(&smtp),
                rg_core::notification::dispatch::NotifyRequest {
                    recipients: vec![mail.recipient_id],
                    event_type: "ci_triggered".to_string(),
                    repo_id: Some(mail.repo_id),
                    title: mail.subject,
                    body: Some(mail.body),
                    action_url: None,
                },
            )
            .await;
            anyhow::ensure!(outcome.failed == 0, "CI notification email failed");
            Ok(())
        })
    });

    // webhook.deliver — redeliver webhooks after transport failures.
    let webhook_db = state.db.clone();
    let webhook_handler: JobHandler = Arc::new(move |payload| {
        let db = webhook_db.clone();
        Box::pin(async move {
            rg_core::webhook::service::deliver_retry_job(&db, &payload)
                .await
                .map_err(|e| anyhow::anyhow!("{e:#}"))
        })
    });

    // Periodic: sync due mirrors (each mirror has its own interval).
    let mirror_db = state.db.clone();
    let mirror_repo_root = state.repo_root.clone();
    // Derived once and copied into each tick: the same envelope that encrypts
    // CI secrets and SSO tokens encrypts mirror passwords and remote
    // credentials, so a mirror sync can decrypt what the API stored.
    let mirror_enc_key = rg_core::auth::encryption::derive_key(&state.jwt_secret);
    let mirror_task: PeriodicTask = Arc::new(move || {
        let db = mirror_db.clone();
        let repo_root = mirror_repo_root.clone();
        Box::pin(async move {
            match rg_core::mirror::service::sync_due_mirrors(&db, &repo_root, 10, &mirror_enc_key)
                .await
            {
                Ok(0) => Ok(()),
                Ok(count) => {
                    tracing::info!(count, "mirrors synced");
                    Ok(())
                }
                Err(e) => Err(anyhow::anyhow!("{e:#}")),
            }
        })
    });

    // Periodic: LDAP directory sync. Six hours is a compromise — often enough
    // that a departure is noticed the same working day, rare enough that a
    // directory hiccup does not turn into a stream of writes.
    let ldap_db = state.db.clone();
    let ldap_jwt_secret = state.jwt_secret.clone();
    let ldap_first_tick = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ldap_task: PeriodicTask = Arc::new(move || {
        let db = ldap_db.clone();
        let secret = ldap_jwt_secret.clone();
        let first = ldap_first_tick.clone();
        Box::pin(async move {
            // `tokio::time::interval` fires immediately; skip that one. An
            // instance that just booted should not start disabling accounts
            // before anyone has looked at the plan.
            if first.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return Ok(());
            }
            // `sync_all_enabled` refuses a mass deactivation on its own; the
            // scheduled path deliberately has no way to override that.
            let outcomes = rg_core::auth::ldap_sync::sync_all_enabled(&db, &secret).await;
            // Group memberships run on the same tick: a provider with the three
            // group columns empty is skipped inside, so this costs nothing for
            // instances that do not use it.
            let group_outcomes =
                rg_core::auth::ldap_group_sync::sync_all_enabled(&db, &secret).await;
            for outcome in group_outcomes {
                match outcome {
                    rg_core::auth::ldap_group_sync::GroupOutcome::NotConfigured { .. } => {}
                    rg_core::auth::ldap_group_sync::GroupOutcome::Unchanged { provider_id } => {
                        tracing::debug!(provider_id, "LDAP group sync: nothing to add");
                    }
                    rg_core::auth::ldap_group_sync::GroupOutcome::Applied {
                        provider_id,
                        inserted,
                        plan,
                    } => {
                        tracing::info!(
                            provider_id,
                            inserted,
                            unmatched_groups = plan.unmatched_groups.len(),
                            unmatched_members = plan.unmatched_members.len(),
                            extra_members = plan.extra_members.len(),
                            "LDAP group sync: applied"
                        );
                    }
                    rg_core::auth::ldap_group_sync::GroupOutcome::Failed { provider_id, error } => {
                        tracing::error!(provider_id, %error, "LDAP group sync: provider failed");
                    }
                }
            }
            for outcome in outcomes {
                match outcome {
                    rg_core::auth::ldap_sync::ProviderOutcome::Unchanged { provider_id } => {
                        tracing::debug!(provider_id, "LDAP sync: nothing to do");
                    }
                    rg_core::auth::ldap_sync::ProviderOutcome::Applied {
                        provider_id,
                        changed,
                        ..
                    } => {
                        tracing::info!(provider_id, changed, "LDAP sync: applied");
                    }
                    rg_core::auth::ldap_sync::ProviderOutcome::RefusedMassDeactivation {
                        provider_id,
                        plan,
                    } => {
                        tracing::warn!(
                            provider_id,
                            deactivate = plan.deactivate.len(),
                            "LDAP sync: refused a mass deactivation; run `ironforge ldap-sync` to review"
                        );
                    }
                    rg_core::auth::ldap_sync::ProviderOutcome::Failed { provider_id, error } => {
                        tracing::error!(provider_id, %error, "LDAP sync: provider failed");
                    }
                }
            }
            Ok(())
        })
    });

    // Periodic: remove the git data of repositories whose retention expired.
    let purge_db = state.db.clone();
    let purge_repo_root = state.repo_root.clone();
    let purge_task: PeriodicTask = Arc::new(move || {
        let db = purge_db.clone();
        let repo_root = purge_repo_root.clone();
        Box::pin(async move {
            match rg_core::repo::service::purge_deleted_repositories(
                &db,
                &repo_root,
                rg_core::repo::service::deleted_repo_retention(),
            )
            .await
            {
                Ok(0) => Ok(()),
                Ok(count) => {
                    tracing::info!(count, "purged expired deleted repositories");
                    Ok(())
                }
                Err(e) => Err(anyhow::anyhow!("{e:#}")),
            }
        })
    });

    let worker = BackgroundJobWorker::new(BackgroundJobQueue::new(worker_db))
        .register_handler(TASK_EMAIL_SEND, email_handler)
        .register_handler(TASK_CI_TRIGGERED_EMAIL, ci_email_handler)
        .register_handler(TASK_WEBHOOK_DELIVER, webhook_handler)
        .register_periodic(
            "mirror.sync_due",
            std::time::Duration::from_secs(60),
            mirror_task,
        )
        .register_periodic(
            "repo.purge_deleted",
            std::time::Duration::from_secs(3600),
            purge_task,
        )
        .register_periodic(
            "auth.ldap_sync",
            std::time::Duration::from_secs(6 * 3600),
            ldap_task,
        );
    // Dropping the JoinHandles keeps the tasks running (tokio semantics).
    drop(worker.spawn());
    tracing::info!("background job worker started (webhook/email retries, mirror sync)");
}

/// Background task that periodically checks for offline runners:
/// runners with no heartbeat for 90 seconds (3 missed 30s heartbeats) are
/// marked offline and their active jobs are marked failed (Q3.2: mark failed
/// instead of re-queueing to avoid duplicate execution).
///
/// Note: per-job timeouts are enforced runner-side (rg-runner applies
/// `tokio::time::timeout` with the job's configured timeout); server restart
/// orphans are handled by `recover_orphaned_jobs` at startup.
async fn run_runner_watchdog(db: DatabaseConnection) {
    // Run one-time startup recovery first
    recover_orphaned_jobs(&db).await;

    // Wait for server to fully start
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;

    loop {
        // Check every 60 seconds
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;

        // Mark runners as offline if no heartbeat for 90 seconds
        match rg_db::ops::pipeline_ops::find_offline_runners(&db, 90).await {
            Ok(offline) => {
                for runner in &offline {
                    tracing::warn!(
                        runner_id = runner.id,
                        name = %runner.name,
                        "Runner watchdog: marking runner as offline"
                    );
                    if let Err(e) =
                        rg_db::ops::runner_ops::update_status(&db, runner.id, "offline").await
                    {
                        tracing::error!(runner_id = runner.id, error = %e, "Failed to mark runner offline");
                    }

                    // Mark active jobs of this offline runner as failed
                    match rg_db::ops::pipeline_ops::fail_runner_jobs(&db, runner.id).await {
                        Ok(failed) => {
                            for job in &failed {
                                tracing::warn!(
                                    job_id = job.id,
                                    runner_id = runner.id,
                                    "Runner watchdog: marked job as failed (runner offline)"
                                );
                            }
                        }
                        Err(e) => {
                            tracing::error!(runner_id = runner.id, error = %e, "Failed to fail jobs for offline runner");
                        }
                    }
                }
                if !offline.is_empty() {
                    tracing::info!(
                        count = offline.len(),
                        "Runner watchdog: marked {} runners offline",
                        offline.len()
                    );
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "Runner watchdog: failed to find offline runners");
            }
        }
    }
}

#[cfg(test)]
mod pat_scope_tests {
    use super::required_pat_scope;
    use axum::http::Method;

    fn get(path: &str) -> Option<&'static str> {
        required_pat_scope(&Method::GET, path)
    }

    fn post(path: &str) -> Option<&'static str> {
        required_pat_scope(&Method::POST, path)
    }

    #[test]
    fn maps_known_families() {
        assert_eq!(get("/api/v1/users/me"), Some("user"));
        assert_eq!(get("/api/v1/notifications"), Some("user"));
        assert_eq!(get("/api/v1/auth/sso/x"), Some("user"));
        assert_eq!(get("/api/v1/ws/notifications"), Some("user"));
        assert_eq!(get("/api/v1/repos/o/r"), Some("repo:read"));
        assert_eq!(get("/api/v1/orgs/x/teams"), Some("repo:read"));
        assert_eq!(get("/api/v1/ci/pipelines"), Some("repo:read"));
        assert_eq!(get("/api/v1/search"), Some("repo:read"));
        assert_eq!(get("/api/v1/admin/users"), Some("admin"));
        assert_eq!(get("/api/v1/runners/register"), Some("admin"));
        assert_eq!(get("/api/v1/api-docs"), None);
    }

    #[test]
    fn user_and_admin_families_do_not_depend_on_the_method() {
        assert_eq!(post("/api/v1/users/tokens"), Some("user"));
        assert_eq!(post("/api/v1/notifications/1/read"), Some("user"));
        assert_eq!(post("/api/v1/admin/users"), Some("admin"));
        assert_eq!(post("/api/v1/runners/register"), Some("admin"));
    }

    #[test]
    fn repository_reads_and_writes_need_different_scopes() {
        for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert_eq!(
                required_pat_scope(&method, "/api/v1/repos/o/r/issues"),
                Some("repo:read"),
                "{method}"
            );
        }
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert_eq!(
                required_pat_scope(&method, "/api/v1/repos/o/r/issues"),
                Some("repo:write"),
                "{method}"
            );
            assert_eq!(
                required_pat_scope(&method, "/api/v1/repos"),
                Some("repo:write")
            );
            assert_eq!(
                required_pat_scope(&method, "/api/v1/orgs/x"),
                Some("repo:write")
            );
            assert_eq!(
                required_pat_scope(&method, "/api/v1/ci/pipelines"),
                Some("repo:write")
            );
        }
    }

    #[test]
    fn collaboration_writes_need_only_the_collab_scope() {
        for path in [
            "/api/v1/repos/o/r/collaboration",
            "/api/v1/repos/o/r/collaboration/sessions",
            "/api/v1/repos/o/r/collaboration/tasks/abc/questions",
            "/repos/o/r/collaboration/tasks",
            "/api/v1/repos/o/r/collaboration/tasks?limit=5",
        ] {
            assert_eq!(post(path), Some("repo:collab"), "{path}");
            assert_eq!(get(path), Some("repo:read"), "{path}");
        }
    }

    #[test]
    fn near_misses_of_the_collaboration_path_are_ordinary_writes() {
        for path in [
            // A repository that happens to be called "collaboration".
            "/api/v1/repos/o/collaboration/issues",
            "/api/v1/repos/o/collaboration",
            // Prefix lookalikes and traversal.
            "/api/v1/repos/o/r/collaborationx",
            "/api/v1/repos/o/r/collaboration/../issues",
            "/api/v1/repos/o/r/collaboration/./x/../../issues",
            "/api/v1/repos/o//collaboration/tasks",
            "/api/v1/repos//r/collaboration/tasks",
            // Other repository areas.
            "/api/v1/repos/o/r/issues/collaboration",
            "/api/v1/orgs/o/r/collaboration/tasks",
        ] {
            assert_eq!(post(path), Some("repo:write"), "{path}");
        }
    }

    #[test]
    fn strips_prefix_and_query() {
        // The middleware sees both prefixed and stripped forms, and paths may
        // carry a query string.
        assert_eq!(get("/users/me"), Some("user"));
        assert_eq!(get("/repos?page=1"), Some("repo:read"));
        assert_eq!(get("/api/v1/repos?page=1"), Some("repo:read"));
    }

    /// Regression: an unrecognised route used to fall through to `repo`. A new
    /// endpoint must not become reachable by a `repo`-scoped token by default.
    #[test]
    fn unknown_routes_fail_closed() {
        assert_eq!(get("/api/v1/brand-new"), Some("admin"));
        assert_eq!(get("/brand-new"), Some("admin"));
        assert_eq!(post("/api/v1/brand-new"), Some("admin"));
    }
}

#[cfg(test)]
mod tls_config_tests {
    use super::load_tls_config;
    use std::path::Path;

    /// Throwaway certificates and keys, generated for this test by
    /// `scripts/gen-test-tls.sh` (nothing secret is kept in the repository).
    fn fixtures() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("create fixture dir");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/gen-test-tls.sh");
        let output = std::process::Command::new("bash")
            .arg(&script)
            .arg(dir.path())
            .output()
            .expect("run scripts/gen-test-tls.sh (needs bash and openssl)");
        assert!(
            output.status.success(),
            "gen-test-tls.sh failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The point of these tests is the key *format*; make sure the
        // generator really produced each one.
        for (file, header) in [
            ("ec-pkcs8.key", "-----BEGIN PRIVATE KEY-----"),
            ("ec-sec1.key", "-----BEGIN EC PRIVATE KEY-----"),
            ("rsa-pkcs1.key", "-----BEGIN RSA PRIVATE KEY-----"),
        ] {
            let text = std::fs::read_to_string(dir.path().join(file)).expect("read key");
            assert!(text.starts_with(header), "{file} is not {header}");
        }
        dir
    }

    // No process-wide crypto provider is installed here, as in the real binary:
    // both `ring` and `aws-lc-rs` are compiled in, so rustls cannot pick one on
    // its own and the config must name the provider it wants.
    async fn load(dir: &tempfile::TempDir, cert: &str, key: &str) -> anyhow::Result<()> {
        load_tls_config(&dir.path().join(cert), &dir.path().join(key))
            .await
            .map(|_| ())
    }

    #[tokio::test]
    async fn loads_every_private_key_format_a_certificate_authority_hands_out() {
        let dir = fixtures();
        load(&dir, "ec.crt", "ec-pkcs8.key")
            .await
            .expect("PKCS#8 key");
        load(&dir, "ec.crt", "ec-sec1.key")
            .await
            .expect("SEC1 EC key");
        load(&dir, "rsa.crt", "rsa-pkcs1.key")
            .await
            .expect("PKCS#1 RSA key");
    }

    #[tokio::test]
    async fn a_key_that_does_not_belong_to_the_certificate_is_rejected() {
        let dir = fixtures();
        let error = load(&dir, "rsa.crt", "ec-pkcs8.key").await.unwrap_err();
        assert!(
            format!("{error:#}").contains("failed to build TLS server config"),
            "unexpected error: {error:#}"
        );
    }

    #[tokio::test]
    async fn a_missing_file_names_the_path_it_could_not_open() {
        let dir = fixtures();
        let error = load(&dir, "does-not-exist.crt", "ec-pkcs8.key")
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("failed to open TLS cert"),
            "{error:#}"
        );
        let error = load(&dir, "ec.crt", "does-not-exist.key")
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("failed to open TLS key"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn a_key_file_without_a_key_is_reported_as_such() {
        // The certificate file holds PEM, but no private key.
        let dir = fixtures();
        let error = load(&dir, "ec.crt", "ec.crt").await.unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("no private key found"),
            "unexpected error: {message}"
        );
    }

    #[tokio::test]
    async fn a_certificate_file_with_no_certificate_cannot_serve_tls() {
        // A key where the certificate chain should be: nothing to present.
        let dir = fixtures();
        let error = load(&dir, "ec-pkcs8.key", "ec-pkcs8.key")
            .await
            .unwrap_err();
        assert!(!format!("{error:#}").is_empty());
    }
}
