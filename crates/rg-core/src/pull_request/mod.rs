//! Pull request service — create, diff, merge strategies, fork PR support.
mod collab;
mod commit_diff;
pub mod gix_patch;
pub mod head_sync;
pub mod merge_queue;
pub mod readiness;
pub mod repair;
pub mod service;
pub mod update_branch;

pub use collab::*;
pub use commit_diff::{diff_commit, CommitDiff};
pub use merge_queue::*;
pub use repair::*;
pub use service::*;
