//! Cross-repository projects.
//!
//! A project is owned by one account and holds items that point at issues and
//! pull requests in any repository on the instance. See
//! `docs/design/projects.md` for the model, authorization boundary and the
//! visibility rules; [`service`] implements them.

pub mod access;
pub mod drafts;
mod filters;
pub mod lifecycle;
pub mod planning;
pub mod query;
pub mod service;

use serde::{Deserialize, Serialize};

/// Built-in item statuses, in display order.
pub const STATUSES: [&str; 3] = ["todo", "in_progress", "done"];

/// Object kinds an item may point at.
pub const OBJECT_TYPES: [&str; 2] = ["issue", "pr"];

/// Project lifecycle states.
pub const PROJECT_OPEN: &str = "open";
pub const PROJECT_CLOSED: &str = "closed";

pub const VISIBILITY_PRIVATE: &str = "private";
pub const VISIBILITY_ORGANIZATION: &str = "organization";

/// Errors raised by the project service, carrying the stable codes the API
/// exposes to clients.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    IssueNumberAmbiguous(String),
    /// A closed project refuses every item write until it is reopened.
    #[error("the project is closed; reopen it before changing items")]
    ProjectClosed,
    /// The same source object is already linked to the project.
    #[error("this object is already in the project")]
    ItemAlreadyExists,
    /// The caller's `expected_version` is stale.
    #[error("the object was modified; re-read it and retry")]
    VersionConflict { current_version: i64 },
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type ProjectResult<T> = Result<T, ProjectError>;

impl From<sea_orm::DbErr> for ProjectError {
    fn from(e: sea_orm::DbErr) -> Self {
        ProjectError::Internal(anyhow::Error::new(e))
    }
}

impl From<crate::error::CoreError> for ProjectError {
    fn from(e: crate::error::CoreError) -> Self {
        use crate::error::CoreError;
        match e {
            CoreError::NotFound(msg) => ProjectError::NotFound(msg),
            CoreError::Forbidden(msg) => ProjectError::Forbidden(msg),
            CoreError::Conflict(msg) => ProjectError::Conflict(msg),
            CoreError::InvalidInput(msg) => ProjectError::InvalidInput(msg),
            CoreError::Coded {
                code: "VERSION_CONFLICT",
                ..
            } => ProjectError::VersionConflict { current_version: 0 },
            CoreError::Coded {
                code: "ISSUE_NUMBER_AMBIGUOUS",
                message,
                ..
            } => ProjectError::IssueNumberAmbiguous(message),
            CoreError::Coded { message, .. } => ProjectError::Conflict(message),
            CoreError::Internal(inner) => ProjectError::Internal(inner),
        }
    }
}

/// Per-status item counts. Every count is computed after source visibility
/// filtering, so a hidden repository never contributes to a total.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusCounts {
    pub todo: u64,
    pub in_progress: u64,
    pub done: u64,
}

impl StatusCounts {
    pub fn total(&self) -> u64 {
        self.todo + self.in_progress + self.done
    }
}

/// Current path of a source repository, as it exists right now (after renames
/// and transfers), paired with the stable repository id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub id: i64,
    pub owner: String,
    pub name: String,
}

/// A project item together with the live source object it currently resolves
/// to. Only constructed after the visibility check has passed.
#[derive(Debug, Clone)]
pub struct VisibleItem {
    pub item: rg_db::entities::project_item::Model,
    pub repo: RepoRef,
    pub object_number: i64,
    pub object_title: String,
    pub object_state: String,
}

/// Filters for [`service::list_items`].
#[derive(Debug, Clone, Default)]
pub struct ItemFilter {
    pub search: Option<String>,
    pub status: Option<String>,
    pub object_type: Option<String>,
    /// Current `owner/name` of a source repository.
    pub repo: Option<(String, String)>,
    pub assignee: Option<String>,
    pub label: Option<String>,
    pub object_state: Option<String>,
    pub archived: Option<bool>,
    /// Count matches even when only legacy basic predicates were supplied.
    pub matching_counts: bool,
    pub query: Option<query::ItemQuery>,
}

/// One page of visible items plus the visible totals.
#[derive(Debug, Clone)]
pub struct ItemPage {
    pub items: Vec<VisibleItem>,
    pub total: u64,
    pub status_counts: StatusCounts,
}
