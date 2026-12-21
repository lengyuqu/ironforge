//! IronForge SSH server implementation using russh.
//!
//! Phase 2: auth_publickey queries the database for matching SSH keys.
//! auth_password queries the database and verifies via Argon2.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{load_secret_key, Algorithm, PrivateKey};
use russh::server::{Auth, Config, Handler, Msg, Server as _, Session};
use russh::{Channel, ChannelId, ChannelStream};
use sea_orm::DatabaseConnection;
use tokio::io::AsyncWriteExt;

use rg_git::protocol::receive_pack::{
    handle_receive_pack_stream, handle_receive_pack_stream_with_rejections, RefUpdate,
};
use rg_git::protocol::upload_pack::handle_upload_pack_stream;
use rg_git::protocol::v2::handle_v2_stream;
use rg_git::ref_updates::RefUpdateGuard;

/// Default wall-clock deadline for one git smart-protocol streaming call.
const DEFAULT_GIT_STREAM_TIMEOUT_SECS: u64 = 3600;

/// Wall-clock deadline applied to a single git upload-pack/receive-pack call.
///
/// An SSH session has no request-level deadline: a client that stalls
/// mid-transfer — or starts an expensive pack negotiation and then stops
/// reading — keeps the session task and its child git process alive
/// indefinitely, which is a slowloris-style resource-exhaustion vector.
///
/// The default is generous (1 hour) so legitimate clones of large
/// repositories are not cut off. Override with
/// `IRONFORGE_GIT_STREAM_TIMEOUT_SECS`; `0` disables the deadline.
fn git_stream_timeout() -> std::time::Duration {
    static TIMEOUT: std::sync::LazyLock<std::time::Duration> = std::sync::LazyLock::new(|| {
        let secs = std::env::var("IRONFORGE_GIT_STREAM_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_GIT_STREAM_TIMEOUT_SECS);
        if secs == 0 {
            std::time::Duration::from_secs(u32::MAX as u64)
        } else {
            std::time::Duration::from_secs(secs)
        }
    });
    *TIMEOUT
}

/// Apply a wall-clock deadline to one git streaming call.
///
/// On elapse the future is dropped (taking the child git process with it),
/// an error is returned, and the caller closes the channel with a non-zero
/// exit status.
async fn with_deadline<F, T>(deadline: std::time::Duration, fut: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    match tokio::time::timeout(deadline, fut).await {
        Ok(result) => result,
        Err(_elapsed) => Err(anyhow::anyhow!(
            "git operation exceeded the {}s streaming deadline",
            deadline.as_secs()
        )),
    }
}

/// Error type for SSH handler.
#[derive(Debug)]
struct HandlerError(String);

impl std::fmt::Display for HandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for HandlerError {}

impl From<russh::Error> for HandlerError {
    fn from(e: russh::Error) -> Self {
        HandlerError(e.to_string())
    }
}

impl From<anyhow::Error> for HandlerError {
    fn from(e: anyhow::Error) -> Self {
        HandlerError(format!("{:#}", e))
    }
}

impl From<rg_core::error::CoreError> for HandlerError {
    fn from(e: rg_core::error::CoreError) -> Self {
        HandlerError(format!("{:#}", e))
    }
}

/// The result of a push that wrote at least one ref.
pub struct CompletedPush {
    pub owner: String,
    pub repo: String,
    pub repo_path: PathBuf,
    pub actor_id: Option<i64>,
    pub ref_updates: Vec<RefUpdate>,
}

type PostPushHook = Box<dyn Fn(&mut RefUpdateGuard, CompletedPush) + Send + Sync>;

/// SSH server configuration.
pub struct SshServerConfig {
    /// Path to the SSH host key file (e.g., ed25519).
    pub host_key_path: PathBuf,
    /// Address to listen on (e.g., "0.0.0.0:2222").
    pub listen_addr: String,
    /// Root directory for git repositories.
    pub repo_root: PathBuf,
    /// Database connection (None = open access, Phase 1 compat).
    pub db: Option<DatabaseConnection>,
}

/// Shared state passed to every SshHandler.
struct SharedState {
    repo_root: Arc<PathBuf>,
    db: Option<Arc<DatabaseConnection>>,
    post_push: Option<PostPushHook>,
}

/// The IronForge SSH server — implements `russh::server::Server`.
struct SshServer {
    config: Arc<Config>,
    shared: Arc<SharedState>,
    id: usize,
}

/// Ensure an SSH host key exists at `path`, generating a fresh ed25519 key
/// (written as a PKCS#8 PEM, mode 0600) on first start when the file is
/// missing. This makes zero-config startup possible, mirroring Gitea.
fn ensure_host_key(path: &std::path::Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create host key directory: {:?}", parent))?;
        }
    }
    // russh 0.64 pulls ssh-key 0.7, whose `PrivateKey::random` requires a
    // rand_core 0.10 `CryptoRng`; the rand 0.8 `OsRng` no longer satisfies it.
    // `rand::rng()` (rand 0.10) is the pattern russh itself uses. This crate
    // therefore depends on rand 0.10 while the rest of the workspace stays on
    // 0.8 — the two coexist, and only host-key generation needs the newer one.
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
        .context("failed to generate ed25519 host key")?;
    let pem = key
        .to_openssh(LineEnding::LF)
        .context("failed to encode generated host key")?;
    std::fs::write(path, pem.as_bytes())
        .with_context(|| format!("failed to write generated host key: {:?}", path))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to set host key permissions: {:?}", path))?;
    }
    tracing::info!(path = ?path, "generated new SSH host key (ed25519)");
    Ok(())
}

impl SshServer {
    /// Create a new SSH server from configuration.
    /// Loads the host key and validates the key file permissions.
    fn new(ssh_config: SshServerConfig, post_push: Option<PostPushHook>) -> Result<Self> {
        ensure_host_key(&ssh_config.host_key_path)?;
        let host_key = load_secret_key(&ssh_config.host_key_path, None)
            .with_context(|| format!("failed to load host key: {:?}", ssh_config.host_key_path))?;

        let config = Config {
            auth_rejection_time: std::time::Duration::from_secs(1),
            auth_rejection_time_initial: Some(std::time::Duration::from_secs(0)),
            keys: vec![host_key],
            ..Default::default()
        };

        let shared = Arc::new(SharedState {
            repo_root: Arc::new(ssh_config.repo_root),
            db: ssh_config.db.map(Arc::new),
            post_push,
        });

        Ok(Self {
            config: Arc::new(config),
            shared,
            id: 0,
        })
    }

    /// Run the SSH server on the given address. Blocks until the server stops.
    pub async fn run(&mut self, listen_addr: &str) -> Result<()> {
        let addr: std::net::SocketAddr = listen_addr
            .parse()
            .with_context(|| format!("invalid listen address: {}", listen_addr))?;

        tracing::info!(%listen_addr, "Starting SSH server");
        self.run_on_address(self.config.clone(), addr)
            .await
            .context("SSH server error")?;

        Ok(())
    }
}

impl russh::server::Server for SshServer {
    type Handler = SshHandler;

    fn new_client(&mut self, peer: Option<std::net::SocketAddr>) -> Self::Handler {
        let handler = SshHandler {
            shared: self.shared.clone(),
            id: self.id,
            _peer: peer,
            channel: None,
            authenticated_identity: None,
            git_protocol_version: "1".to_string(),
        };
        self.id += 1;
        handler
    }

    fn handle_session_error(&mut self, error: <Self::Handler as Handler>::Error) {
        tracing::error!("Session error: {:?}", error);
    }
}

/// russh Handler implementation for IronForge.
/// One SshHandler per client connection.
struct SshHandler {
    shared: Arc<SharedState>,
    id: usize,
    _peer: Option<std::net::SocketAddr>,
    /// The channel opened by the client for this session.
    channel: Option<Channel<Msg>>,
    /// Repository-scoped identity resolved during authentication.
    authenticated_identity: Option<AuthenticatedIdentity>,
    /// Git protocol version requested by the client (default: "1").
    /// Set to "2" when the client sends GIT_PROTOCOL=version=2 via env_request.
    git_protocol_version: String,
}

#[derive(Clone, Debug)]
enum AuthenticatedIdentity {
    User(i64),
    DeployKey { repo_id: i64, read_only: bool },
}

impl AuthenticatedIdentity {
    fn user_id(&self) -> Option<i64> {
        match self {
            Self::User(user_id) => Some(*user_id),
            Self::DeployKey { .. } => None,
        }
    }
}

impl Handler for SshHandler {
    type Error = HandlerError;

    // CRITICAL: Auth::Reject must include `partial_success: false` (踩坑经验 #5)
    //
    // russh's `Auth::Reject` has a field `partial_success: bool`.
    // If this is `true`, the server tells the client "you partially succeeded,
    // try other methods". This can cause:
    //   - Infinite auth loops
    //   - Clients reporting "partial success" errors
    //   - Unexpected behavior where auth should have been a clear reject
    //
    // Always use `partial_success: false` unless you specifically implement
    // multi-method partial auth (which we don't).
    //
    // Also: `fingerprint()` REQUIRES `HashAlg::Sha256` argument.
    // Without it, the method signature doesn't match (it requires the alg).
    // The returned Fingerprint displays as "SHA256:<base64>" which is
    // the standard format for authorized_keys.

    async fn auth_publickey(
        &mut self,
        _user: &str,
        verified: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        // russh 0.65 only calls this after the signature has been verified and
        // key ownership confirmed; the key itself is `verified.public_key`.
        let public_key = verified.public_key;
        let Some(db) = &self.shared.db else {
            // Phase 1 compat: no DB, accept all
            return Ok(Auth::Accept);
        };

        // Compute SHA-256 fingerprint. ssh_key is a transitive dep of russh via
        // internal-russh-forked-ssh-key. The fingerprint() method returns a
        // Fingerprint that implements Display as "SHA256:<base64>".
        use russh::keys::ssh_key;
        let fp = public_key.fingerprint(ssh_key::HashAlg::Sha256);
        let fp_str = fp.to_string();
        tracing::debug!(fingerprint = %fp_str, "SSH pubkey auth attempt");

        match rg_db::ops::ssh_key_ops::find_by_fingerprint(db, &fp_str).await {
            Ok(Some(key)) => {
                // The key proves who the caller is, not that the account may
                // still sign in: refuse a deactivated or deleted owner.
                if !user_may_sign_in(db, key.user_id).await {
                    tracing::warn!(
                        user_id = key.user_id,
                        "SSH pubkey auth rejected: account disabled"
                    );
                    return Ok(Auth::Reject {
                        proceed_with_methods: None,
                        partial_success: false,
                    });
                }
                self.authenticated_identity = Some(AuthenticatedIdentity::User(key.user_id));
                if let Err(error) = rg_db::ops::ssh_key_ops::touch_last_used(db, key.id).await {
                    tracing::warn!(key_id = key.id, error = %error, "failed to update SSH key usage time");
                }
                tracing::info!(user_id = key.user_id, "SSH pubkey auth accepted");
                Ok(Auth::Accept)
            }
            Ok(None) => match rg_db::ops::deploy_key_ops::find_by_fingerprint(db, &fp_str).await {
                Ok(Some(key)) => {
                    self.authenticated_identity = Some(AuthenticatedIdentity::DeployKey {
                        repo_id: key.repo_id,
                        read_only: key.read_only,
                    });
                    if let Err(error) =
                        rg_db::ops::deploy_key_ops::touch_last_used(db, key.id).await
                    {
                        tracing::warn!(key_id = key.id, error = %error, "failed to update deploy key usage time");
                    }
                    tracing::info!(
                        repo_id = key.repo_id,
                        read_only = key.read_only,
                        "SSH deploy key auth accepted"
                    );
                    Ok(Auth::Accept)
                }
                Ok(None) => {
                    tracing::warn!(fingerprint = %fp_str, "SSH pubkey not found");
                    Ok(Auth::Reject {
                        proceed_with_methods: None,
                        partial_success: false,
                    })
                }
                Err(error) => {
                    tracing::error!(%error, "DB error during deploy-key lookup");
                    Ok(Auth::Reject {
                        proceed_with_methods: None,
                        partial_success: false,
                    })
                }
            },
            Err(e) => {
                tracing::error!(error = %e, "DB error during pubkey lookup");
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }
    }

    async fn auth_password(&mut self, username: &str, password: &str) -> Result<Auth, Self::Error> {
        let Some(db) = &self.shared.db else {
            // Phase 1 compat
            return Ok(Auth::Accept);
        };

        match rg_db::ops::user_ops::find_by_username(db.as_ref(), username).await {
            // An agent has no password and never signs in over SSH.
            Ok(Some(user)) if rg_core::agent::is_agent(&user) => {
                tracing::warn!(username, "SSH password auth rejected: agent account");
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
            // A deactivated or deleted account is refused before its password
            // is even checked, like `user::service::login` does (issue #43).
            Ok(Some(user)) if !account_may_sign_in(&user) => {
                tracing::warn!(username, "SSH password auth rejected: account disabled");
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
            Ok(Some(user)) => {
                match rg_core::auth::password::verify_password(password, &user.password_hash) {
                    Ok(true) => {
                        self.authenticated_identity = Some(AuthenticatedIdentity::User(user.id));
                        tracing::info!(username, "SSH password auth accepted");
                        Ok(Auth::Accept)
                    }
                    Ok(false) => {
                        tracing::warn!(username, "SSH password auth rejected");
                        Ok(Auth::Reject {
                            proceed_with_methods: None,
                            partial_success: false,
                        })
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "password verify error");
                        Ok(Auth::Reject {
                            proceed_with_methods: None,
                            partial_success: false,
                        })
                    }
                }
            }
            Ok(None) => {
                tracing::warn!(username, "SSH password auth: user not found");
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
            Err(e) => {
                tracing::error!(error = %e, "DB error during password auth");
                Ok(Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }
    }

    async fn auth_keyboard_interactive(
        &mut self,
        _user: &str,
        _submethods: &str,
        _response: Option<russh::server::Response<'_>>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Reject {
            proceed_with_methods: None,
            partial_success: false,
        })
    }

    async fn env_request(
        &mut self,
        _channel_id: ChannelId,
        name: &str,
        value: &str,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "GIT_PROTOCOL" && value.contains("version=2") {
            tracing::info!(%value, "SSH client requested Git Protocol V2");
            self.git_protocol_version = "2".to_string();
        }
        // Accept env request (git needs GIT_PROTOCOL)
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        tracing::debug!(id = self.id, channel_id = ?channel.id(), "channel_open_session");
        self.channel = Some(channel);
        // russh 0.64 changed channel opening to an explicit two-phase reply:
        // the handler gets a handle and MUST accept it. Dropping the handle
        // without calling accept()/reject() sends `AdministrativelyProhibited`,
        // which would reject every session.
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel_id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).to_string();
        tracing::info!(%command, id = self.id, "SSH exec request");

        let (service, repo_path) = parse_git_command(&command)?;

        // H-02: Validate repo_path before joining with repo_root
        rg_core::platform::validate_repo_path(&repo_path)
            .with_context(|| format!("invalid repository path: {}", repo_path))?;

        if let Some(db) = &self.shared.db {
            if let Err(e) = authorize_git_service(
                db,
                &service,
                &repo_path,
                self.authenticated_identity.as_ref(),
            )
            .await
            {
                tracing::warn!(
                    error = %e,
                    identity = ?self.authenticated_identity,
                    %service,
                    %repo_path,
                    "SSH git repository access denied"
                );
                session.channel_failure(channel_id)?;
                return Err(HandlerError(format!(
                    "repository access denied: {}",
                    repo_path
                )));
            }
        }

        let receive_pack_context = if service == "git-receive-pack" {
            if let Some(db) = &self.shared.db {
                let (owner, repo_name) = parse_repo_owner_name(&repo_path)?;
                let repo = rg_core::repo::service::find_repo_by_owner_name(db, &owner, &repo_name)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("repository not found"))?;
                let protection_rules =
                    rg_db::ops::protected_branch_ops::list_by_repo(db, repo.id).await?;
                let tag_protection_rules =
                    rg_db::ops::protected_tag_ops::list_by_repo(db, repo.id).await?;
                Some((
                    protection_rules,
                    tag_protection_rules,
                    self.authenticated_identity
                        .as_ref()
                        .and_then(AuthenticatedIdentity::user_id),
                    repo,
                    db.clone(),
                    owner,
                ))
            } else {
                None
            }
        } else {
            None
        };

        let repo_full_path = {
            let p = self.shared.repo_root.join(&repo_path);
            if p.exists() {
                p
            } else {
                let with_git = self.shared.repo_root.join(format!("{}.git", repo_path));
                if with_git.exists() {
                    with_git
                } else {
                    let err_msg = format!("repository not found: {}", repo_path);
                    tracing::error!(%err_msg);
                    session.channel_failure(channel_id)?;
                    return Err(HandlerError(err_msg));
                }
            }
        };

        let ch = match self.channel.take() {
            Some(ch) => ch,
            None => {
                let msg = "no channel available for exec_request";
                tracing::error!(msg);
                session.channel_failure(channel_id)?;
                return Err(HandlerError(msg.into()));
            }
        };

        session.channel_success(channel_id)?;

        let handle = session.handle();
        let service_name = service.clone();
        let git_protocol_version = self.git_protocol_version.clone();
        let shared = self.shared.clone();

        tokio::spawn(async move {
            tracing::info!(%service_name, path = %repo_full_path.display(), "Starting git SSH session");

            let mut stream: ChannelStream<Msg> = ch.into_stream();

            let deadline = git_stream_timeout();
            let result: Result<(), anyhow::Error> = if git_protocol_version == "2" {
                tracing::info!(%service_name, "Using Protocol V2");
                with_deadline(deadline, handle_v2_stream(&repo_full_path, &mut stream)).await
            } else {
                match service_name.as_str() {
                    "git-upload-pack" => with_deadline(
                        deadline,
                        handle_upload_pack_stream(&repo_full_path, &mut stream),
                    )
                    .await
                    .map(|_| ()),
                    "git-receive-pack" => {
                        if let Some((
                            protection_rules,
                            tag_protection_rules,
                            actor_id,
                            repo,
                            db,
                            owner,
                        )) = receive_pack_context
                        {
                            // Same shared rule semantics as the HTTP push path.
                            let require_signed_refs =
                                rg_core::branch_protection::service::signed_commit_required_patterns(
                                    &protection_rules,
                                );
                            let mut rejected_refs =
                                rg_core::branch_protection::service::direct_push_rejections(
                                    &protection_rules,
                                    actor_id,
                                );
                            rejected_refs.extend(tag_protection_rejected_refs(
                                tag_protection_rules,
                                actor_id,
                            ));
                            // `git push --delete` over SSH runs the same
                            // policy as the REST endpoint. There is no access
                            // token here, so no branch limit and no
                            // `access_token_id` to audit -- the deletion is
                            // recorded in the log, not in the audit table.
                            let on_delete = {
                                let db = db.clone();
                                let repo = repo.clone();
                                let repo_path = repo_full_path.clone();
                                let repo_label = format!("{}/{}", owner, repo.name);
                                move |refname: String,
                                      expected_sha: Option<String>|
                                      -> std::pin::Pin<
                                    Box<
                                        dyn std::future::Future<Output = Result<(), String>> + Send,
                                    >,
                                > {
                                    let db = db.clone();
                                    let repo = repo.clone();
                                    let repo_path = repo_path.clone();
                                    let repo_label = repo_label.clone();
                                    Box::pin(async move {
                                        let branch = refname
                                            .strip_prefix("refs/heads/")
                                            .unwrap_or(&refname)
                                            .to_string();
                                        match rg_core::repo::branch::delete_branch(
                                            &db,
                                            &repo,
                                            &repo_path,
                                            &branch,
                                            expected_sha.as_deref(),
                                            false,
                                        )
                                        .await
                                        {
                                            Ok(report) => {
                                                tracing::info!(
                                                    branch = %report.branch,
                                                    sha = %report.sha,
                                                    "branch deleted by an SSH push"
                                                );
                                                // Same audit action as REST and
                                                // the HTTP push. SSH carries no
                                                // access token, so there is no
                                                // `access_token_id` to add.
                                                if let Some(user_id) = actor_id {
                                                    let username =
                                                        rg_db::ops::user_ops::find_by_id(
                                                            db.as_ref(),
                                                            user_id,
                                                        )
                                                        .await
                                                        .ok()
                                                        .flatten()
                                                        .map(|user| user.username);
                                                    // Fire-and-forget, like the
                                                    // REST and HTTP push paths;
                                                    // SSH carries no access
                                                    // token, so there is no
                                                    // `access_token_id`.
                                                    let details = serde_json::json!({
                                                        "branch": report.branch,
                                                        "sha": report.sha,
                                                        "via": "git_ssh",
                                                    })
                                                    .to_string();
                                                    rg_core::audit::record(
                                                        &db,
                                                        Some(user_id),
                                                        username.as_deref(),
                                                        "repo.branch_delete",
                                                        Some("repo"),
                                                        Some(repo.id),
                                                        Some(&repo_label),
                                                        None,
                                                        None,
                                                        Some(&details),
                                                    )
                                                    .await;
                                                }
                                                Ok(())
                                            }
                                            Err(error) => {
                                                Err(rg_core::repo::branch::delete_branch_message(
                                                    &error,
                                                ))
                                            }
                                        }
                                    })
                                }
                            };
                            let on_applied =
                                |ref_order: &mut RefUpdateGuard, ref_updates: &[RefUpdate]| {
                                    if let Some(post_push) = &shared.post_push {
                                        if ref_updates.iter().any(|update| update.status == "ok") {
                                            post_push(
                                                ref_order,
                                                CompletedPush {
                                                    owner,
                                                    repo: repo.name,
                                                    repo_path: repo_full_path.clone(),
                                                    actor_id,
                                                    ref_updates: ref_updates.to_vec(),
                                                },
                                            );
                                        }
                                    }
                                };
                            with_deadline(
                                deadline,
                                handle_receive_pack_stream_with_rejections(
                                    &repo_full_path,
                                    &mut stream,
                                    rejected_refs,
                                    require_signed_refs,
                                    // SSH authenticates with keys and passwords,
                                    // never with an access token, so there is no
                                    // branch limit to apply.
                                    None,
                                    Some(&on_delete),
                                    on_applied,
                                ),
                            )
                            .await
                            .map(|_| ())
                        } else {
                            with_deadline(
                                deadline,
                                handle_receive_pack_stream(&repo_full_path, &mut stream),
                            )
                            .await
                            .map(|_| ())
                        }
                    }
                    _ => Err(anyhow::anyhow!("Unknown git service: {}", service_name)),
                }
            };

            let exit_code: u32 = if result.is_ok() { 0 } else { 1 };

            match &result {
                Ok(_) => tracing::info!(%service_name, "Git SSH session complete"),
                Err(e) => tracing::error!(error = %e, %service_name, "Git SSH session failed"),
            }

            // CRITICAL: SSH stream shutdown order (踩坑经验)
            //
            // Must send exit_status BEFORE shutting down the stream.
            // The russh client expects to receive the exit-status message before
            // the channel is closed. If we shutdown the stream first, the
            // exit_status message may be lost, causing the client to report
            // "connection closed unexpectedly" or exit code 255.
            //
            // Correct order:
            //   1. Send exit_status to client
            //   2. Shutdown the stream (which sends SSH_MSG_CHANNEL_CLOSE)
            //   3. Drop the channel (happens automatically when tokio::spawn future completes)
            if let Err(e) = handle.exit_status_request(channel_id, exit_code).await {
                tracing::warn!(error = ?e, "failed to send exit_status to client");
            }

            // Now safe to shutdown the stream - client has received exit_status
            if let Err(e) = stream.shutdown().await {
                tracing::warn!(error = ?e, "failed to shutdown SSH stream");
            }
        });

        Ok(())
    }
}

fn tag_protection_rejected_refs(
    protections: Vec<rg_db::entities::protected_tag::Model>,
    actor_id: Option<i64>,
) -> Vec<(String, String)> {
    protections
        .into_iter()
        .filter_map(|protection| {
            let allowed = actor_id.is_some_and(|uid| {
                protection
                    .allowed_user_ids
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<Vec<i64>>(json).ok())
                    .is_some_and(|ids| ids.contains(&uid))
            });
            (!allowed).then(|| {
                (
                    format!("refs/tags/{}", protection.pattern),
                    format!(
                        "creation or update of protected tag pattern '{}' is not allowed",
                        protection.pattern
                    ),
                )
            })
        })
        .collect()
}

/// Parse a git SSH command string like:
///   `git-upload-pack '/owner/repo'`
///   `git-receive-pack '/owner/repo.git'`
fn parse_git_command(command: &str) -> Result<(String, String)> {
    let parts: Vec<&str> = command.splitn(2, ' ').collect();
    if parts.len() < 2 {
        anyhow::bail!("invalid git command: {}", command);
    }

    let service = parts[0].trim().to_string();
    if service != "git-upload-pack" && service != "git-receive-pack" {
        anyhow::bail!("unsupported git command: {}", service);
    }

    let raw_path = parts[1].trim();
    let repo_path = raw_path
        .trim_start_matches('\'')
        .trim_end_matches('\'')
        .trim_start_matches('"')
        .trim_end_matches('"')
        .trim_start_matches('/')
        .to_string();

    Ok((service, repo_path))
}

fn parse_repo_owner_name(repo_path: &str) -> Result<(String, String)> {
    let normalized = repo_path
        .trim_start_matches('/')
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(repo_path.trim_start_matches('/').trim_end_matches('/'));

    let mut parts = normalized.split('/');
    let owner = parts.next().unwrap_or_default();
    let repo_name = parts.next().unwrap_or_default();

    if owner.is_empty() || repo_name.is_empty() || parts.next().is_some() {
        anyhow::bail!("repository path must be owner/repo: {}", repo_path);
    }

    Ok((owner.to_string(), repo_name.to_string()))
}

/// Whether `user` may sign in at all: active and not deleted. An account that
/// fails this has no SSH access, whatever credential it presents.
fn account_may_sign_in(user: &rg_db::entities::user::Model) -> bool {
    user.is_active && user.deleted_at.is_none()
}

/// [`account_may_sign_in`] for an id. Fails closed: a missing row or a database
/// error means the account may not sign in.
async fn user_may_sign_in(db: &DatabaseConnection, user_id: i64) -> bool {
    match rg_db::ops::user_ops::find_by_id(db, user_id).await {
        Ok(Some(user)) => account_may_sign_in(&user),
        Ok(None) => false,
        Err(error) => {
            tracing::error!(user_id, %error, "DB error while checking the account state");
            false
        }
    }
}

async fn authorize_git_service(
    db: &DatabaseConnection,
    service: &str,
    repo_path: &str,
    identity: Option<&AuthenticatedIdentity>,
) -> Result<()> {
    let identity = identity.ok_or_else(|| anyhow::anyhow!("authentication required"))?;
    let (owner, repo_name) = parse_repo_owner_name(repo_path)?;
    let repo = rg_core::repo::service::find_repo_by_owner_name(db, &owner, &repo_name)
        .await?
        .ok_or_else(|| anyhow::anyhow!("repository not found"))?;

    // Authentication happened when the connection opened; the account may have
    // been deactivated since, so check again for every git command.
    if let AuthenticatedIdentity::User(actor_id) = identity {
        if !user_may_sign_in(db, *actor_id).await {
            anyhow::bail!("account is disabled");
        }
    }

    let allowed = match identity {
        AuthenticatedIdentity::User(actor_id) => match service {
            "git-upload-pack" => {
                rg_core::repo::service::can_read_repo(db, &repo, Some(*actor_id)).await?
            }
            "git-receive-pack" => {
                let permitted =
                    rg_core::repo::service::write_permission_repo(db, &repo, Some(*actor_id))
                        .await?;
                if permitted && repo.archived {
                    anyhow::bail!("repository is archived");
                }
                permitted
            }
            _ => false,
        },
        AuthenticatedIdentity::DeployKey { repo_id, read_only } => {
            if service == "git-receive-pack" && repo.archived {
                anyhow::bail!("repository is archived");
            }
            deploy_key_allows(*repo_id, *read_only, repo.id, service)
        }
    };

    if !allowed {
        anyhow::bail!("insufficient repository permission");
    }

    Ok(())
}

fn deploy_key_allows(
    key_repo_id: i64,
    read_only: bool,
    requested_repo_id: i64,
    service: &str,
) -> bool {
    key_repo_id == requested_repo_id
        && (service == "git-upload-pack" || (service == "git-receive-pack" && !read_only))
}

/// Public entry point to start the SSH server.
pub async fn start_ssh_server(config: SshServerConfig) -> Result<()> {
    start_server(config, None).await
}

/// Start SSH with the application's handler for successful pushes.
pub async fn start_ssh_server_with_post_push(
    config: SshServerConfig,
    post_push: impl Fn(&mut RefUpdateGuard, CompletedPush) + Send + Sync + 'static,
) -> Result<()> {
    start_server(config, Some(Box::new(post_push))).await
}

async fn start_server(config: SshServerConfig, post_push: Option<PostPushHook>) -> Result<()> {
    let addr = config.listen_addr.clone();
    let mut server = SshServer::new(config, post_push)?;
    server.run(&addr).await
}

#[cfg(test)]
mod tests {
    use super::{
        authorize_git_service, deploy_key_allows, parse_git_command, parse_repo_owner_name,
        AuthenticatedIdentity,
    };

    #[test]
    fn parses_git_command_with_quoted_repo_path() {
        let (service, path) = parse_git_command("git-upload-pack '/alice/project.git'").unwrap();

        assert_eq!(service, "git-upload-pack");
        assert_eq!(path, "alice/project.git");
    }

    #[test]
    fn parses_repo_owner_name_without_git_suffix() {
        let (owner, repo) = parse_repo_owner_name("alice/project").unwrap();

        assert_eq!(owner, "alice");
        assert_eq!(repo, "project");
    }

    #[test]
    fn parses_repo_owner_name_with_git_suffix() {
        let (owner, repo) = parse_repo_owner_name("alice/project.git").unwrap();

        assert_eq!(owner, "alice");
        assert_eq!(repo, "project");
    }

    #[test]
    fn rejects_nested_repo_paths_for_db_permission_lookup() {
        assert!(parse_repo_owner_name("alice/team/project").is_err());
    }

    #[tokio::test]
    async fn archived_repository_refuses_ssh_push_but_allows_fetch() {
        use sea_orm::{Database, Set};
        let db = Database::connect("sqlite::memory:").await.unwrap();
        // SQLite in-memory foreign keys are off by default; migrations run cleanly.
        rg_db::run_migrations(&db).await.unwrap();
        let user = rg_db::ops::user_ops::create_user(
            &db,
            "ssharch",
            "ssharch@example.com",
            "unused",
            "SSH Archive",
        )
        .await
        .unwrap();
        let now = chrono::Utc::now();
        let repo = rg_db::ops::repo_ops::create(
            &db,
            rg_db::entities::repository::ActiveModel {
                owner_id: Set(user.id),
                name: Set("proj".to_string()),
                is_private: Set(false),
                default_branch: Set("main".to_string()),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(authorize_git_service(
            &db,
            "git-receive-pack",
            "ssharch/proj.git",
            Some(&AuthenticatedIdentity::User(user.id)),
        )
        .await
        .is_ok());

        rg_core::repo::service::archive_repo(&db, repo.id, true)
            .await
            .unwrap();
        let err = authorize_git_service(
            &db,
            "git-receive-pack",
            "ssharch/proj.git",
            Some(&AuthenticatedIdentity::User(user.id)),
        )
        .await
        .expect_err("archived repo must refuse pushes");
        assert!(err.to_string().contains("archived"), "{err}");
        assert!(authorize_git_service(
            &db,
            "git-upload-pack",
            "ssharch/proj.git",
            Some(&AuthenticatedIdentity::User(user.id)),
        )
        .await
        .is_ok());
        let deploy_err = authorize_git_service(
            &db,
            "git-receive-pack",
            "ssharch/proj.git",
            Some(&AuthenticatedIdentity::DeployKey {
                repo_id: repo.id,
                read_only: false,
            }),
        )
        .await
        .expect_err("archived repo must refuse deploy-key pushes too");
        assert!(deploy_err.to_string().contains("archived"), "{deploy_err}");

        rg_core::repo::service::archive_repo(&db, repo.id, false)
            .await
            .unwrap();
        assert!(authorize_git_service(
            &db,
            "git-receive-pack",
            "ssharch/proj.git",
            Some(&AuthenticatedIdentity::User(user.id)),
        )
        .await
        .is_ok());
    }

    #[test]
    fn deploy_keys_are_repository_scoped_and_respect_read_only() {
        assert!(deploy_key_allows(7, true, 7, "git-upload-pack"));
        assert!(!deploy_key_allows(7, true, 7, "git-receive-pack"));
        assert!(deploy_key_allows(7, false, 7, "git-receive-pack"));
        assert!(!deploy_key_allows(7, false, 8, "git-upload-pack"));
        assert!(!deploy_key_allows(7, false, 8, "git-receive-pack"));
    }
}
