//! IronForge core business logic.
//!
//! Handles users, repositories, authentication, access control,
//! issues, pull requests, wiki, LFS, webhooks, code reviews,
//! branch protection, collaborators, organizations, and notifications.
//!
//! ## Module Groups (for future crate splits)
//!
//! - **Identity**: auth, user, org
//! - **Collaboration**: repo, issue, pull_request, wiki, review, collaborator,
//!   label, board, time_tracking, branch_protection, webhook, notification
//! - **Delivery & CI**: ci, release, package_registry, mirror, import
//! - **Infrastructure**: search, lfs, email, audit, platform

// ── Identity & Auth ─────────────────────────────────
pub mod agent;
pub mod attachment;
pub mod auth;
pub mod discussion;
pub mod org;
pub mod user;

// ── Collaboration ───────────────────────────────────
pub mod authorization;
pub mod board;
pub mod branch_protection;
pub mod collaboration;
pub mod collaborator;
pub mod issue;
pub mod issue_template;
pub mod label;
pub mod notification;
pub mod project;
pub mod pull_request;
pub mod repo;
pub mod review;
pub mod time_tracking;
pub mod webhook;
pub mod wiki;
pub mod write_receipt;

// ── Delivery & CI ───────────────────────────────────
pub mod ci;
pub mod import;
pub mod mirror;
pub mod package_registry;
pub mod release;
pub mod remote_credential;

// ── Infrastructure ──────────────────────────────────
pub mod audit;
pub mod background_jobs;
pub mod blob_storage;
pub mod email;
pub mod lfs;
pub mod net_guard; // SSRF/RCE guard for outbound URLs (webhook, mirror)
pub mod platform;
pub mod search; // Cross-platform abstractions

pub mod error; // Domain error types (CoreError)
pub mod task_supervisor;
pub mod yaml; // YAML parsing for workflows, issue templates, package metadata // panic-resistant supervision for background tasks

use crate::error::{CoreError, CoreResult};

/// Check if a username is valid (alphanumeric + hyphen + underscore, max 39).
pub fn validate_username(username: &str) -> CoreResult<()> {
    if username.is_empty() {
        return Err(CoreError::InvalidInput("username cannot be empty".into()));
    }
    if username.len() > 39 {
        return Err(CoreError::InvalidInput(
            "username too long (max 39 characters)".into(),
        ));
    }
    for c in username.chars() {
        if !c.is_alphanumeric() && c != '-' && c != '_' {
            return Err(CoreError::InvalidInput(format!(
                "username contains invalid character: {}",
                c
            )));
        }
    }
    // Users and organizations share the owner namespace, and `<owner>-agent-<name>`
    // is how agent accounts are named: an organization with such a name could
    // be shadowed by (or mistaken for) someone's agent.
    if agent::is_reserved_username(username) {
        return Err(CoreError::InvalidInput(
            "name must not contain '-agent-' (reserved for agent accounts)".into(),
        ));
    }
    Ok(())
}

/// Check if a repository name is valid.
pub fn validate_repo_name(name: &str) -> CoreResult<()> {
    if name.is_empty() {
        return Err(CoreError::InvalidInput(
            "repository name cannot be empty".into(),
        ));
    }
    if name == "." || name == ".." {
        return Err(CoreError::InvalidInput(
            "repository name cannot be a dot segment".into(),
        ));
    }
    if name.len() > 100 {
        return Err(CoreError::InvalidInput(
            "repository name too long (max 100 characters)".into(),
        ));
    }
    for c in name.chars() {
        if !c.is_alphanumeric() && c != '-' && c != '_' && c != '.' {
            return Err(CoreError::InvalidInput(format!(
                "repository name contains invalid character: {}",
                c
            )));
        }
    }
    Ok(())
}
