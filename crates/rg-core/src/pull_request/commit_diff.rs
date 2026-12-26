//! Bounded file and line details for a single commit.

use std::ops::ControlFlow;
use std::path::Path;

use anyhow::{anyhow, Context as _};
use gix::bstr::ByteSlice as _;
use gix::object::tree::diff::Change;
use gix::prelude::TreeDiffChangeExt as _;

use super::gix_patch::{is_tree_change, render_change};
use super::service::{parse_diff_lines, DiffStats, FileDiff};
use crate::error::{CoreError, CoreResult};

const FILE_LIMIT: usize = 100;
const BLOB_BYTES: u64 = 256 * 1024;
const PATCH_BYTES: usize = 512 * 1024;
const PATCH_LINES: usize = 6_000;

#[derive(serde::Serialize)]
pub struct CommitDiff {
    pub commit_sha: String,
    pub parent_sha: Option<String>,
    pub files_changed: Vec<FileDiff>,
    pub stats: DiffStats,
    pub files_truncated: bool,
}

pub fn diff_commit(repo_path: &Path, sha: &str, parent: Option<usize>) -> CoreResult<CommitDiff> {
    if !(4..=64).contains(&sha.len()) || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CoreError::invalid_input("expected a hexadecimal commit ID"));
    }
    let repo = gix::open(repo_path).context("failed to open repository for commit diff")?;
    let sha = sha.to_ascii_lowercase();
    let revision = format!("{sha}^{{commit}}");
    let commit_id = repo
        .rev_parse_single(revision.as_str())
        .ok()
        .filter(|id| id.to_string().starts_with(&sha))
        .ok_or_else(|| CoreError::not_found("commit not found"))?;
    let commit = repo
        .find_commit(commit_id)
        .context("failed to read commit")?;
    let parent_id = match parent {
        None => commit.parent_ids().next(),
        Some(number) => Some(
            number
                .checked_sub(1)
                .and_then(|index| commit.parent_ids().nth(index))
                .ok_or_else(|| CoreError::invalid_input("invalid parent number for this commit"))?,
        ),
    };
    let previous_tree = match parent_id {
        Some(id) => repo
            .find_commit(id)
            .context("failed to read commit parent")?
            .tree()
            .context("failed to read parent tree")?,
        None => repo.empty_tree(),
    };
    let tree = commit.tree().context("failed to read commit tree")?;
    let mut platform = previous_tree
        .changes()
        .context("failed to compare commit trees")?;
    platform.options(|options| {
        options.track_rewrites(None);
    });
    let mut changes = Vec::new();
    let mut files_truncated = false;
    let traversal = platform.for_each_to_obtain_tree(&tree, |change| -> gix::Result<_> {
        if is_tree_change(&change) {
            return Ok(ControlFlow::Continue(()));
        }
        if changes.len() == FILE_LIMIT {
            files_truncated = true;
            return Ok(ControlFlow::Break(()));
        }
        changes.push((change.location().to_owned(), change.detach()));
        Ok(ControlFlow::Continue(()))
    });
    // Gix reports visitor cancellation as an error when the display limit is reached.
    if !files_truncated {
        traversal.map_err(|error| anyhow!("failed to list commit changes: {error}"))?;
    }
    changes.sort_by(|left, right| left.0.cmp(&right.0));

    let mut cache = repo
        .diff_resource_cache(
            gix::diff::blob::pipeline::Mode::ToGit,
            gix::diff::blob::pipeline::WorktreeRoots::default(),
        )
        .context("failed to prepare commit diff")?;
    cache.options.skip_internal_diff_if_external_is_configured = false;
    let mut remaining_bytes = PATCH_BYTES;
    let mut remaining_lines = PATCH_LINES;
    let mut files_changed = Vec::with_capacity(changes.len());
    for (location, detached) in changes {
        let change = detached.attach(&repo, &repo);
        let status = match &change {
            Change::Addition { .. } => "added",
            Change::Deletion { .. } => "deleted",
            Change::Modification { .. } => "modified",
            Change::Rewrite { .. } => "renamed",
        };
        let mut file = FileDiff {
            path: location.to_str_lossy().into_owned(),
            old_path: None,
            status: status.into(),
            additions: 0,
            deletions: 0,
            patch: None,
            lines: Vec::new(),
            patch_omitted: true,
        };
        if remaining_bytes > 0 && remaining_lines > 0 && change_is_small(&change)? {
            let mut bytes = Vec::new();
            render_change(&change, &mut cache, &mut bytes)?;
            cache.clear_resource_cache_keep_allocation();
            let patch = String::from_utf8_lossy(&bytes);
            let line_count = patch.lines().take(remaining_lines + 1).count();
            if patch.len() <= remaining_bytes && line_count <= remaining_lines {
                remaining_bytes -= patch.len();
                remaining_lines -= line_count;
                file.lines = parse_diff_lines(&patch);
                file.patch_omitted = false;
                file.additions = file
                    .lines
                    .iter()
                    .filter(|line| line.kind == "addition")
                    .count() as i64;
                file.deletions = file
                    .lines
                    .iter()
                    .filter(|line| line.kind == "deletion")
                    .count() as i64;
            }
        }
        files_changed.push(file);
    }
    let stats = DiffStats {
        total_additions: files_changed.iter().map(|file| file.additions).sum(),
        total_deletions: files_changed.iter().map(|file| file.deletions).sum(),
        files_changed: files_changed.len() as i64,
    };
    Ok(CommitDiff {
        commit_sha: commit_id.to_string(),
        parent_sha: parent_id.map(|id| id.to_string()),
        files_changed,
        stats,
        files_truncated,
    })
}

fn change_is_small(change: &Change<'_, '_, '_>) -> anyhow::Result<bool> {
    let fits = |id: &gix::Id<'_>, mode: gix::objs::tree::EntryMode| -> anyhow::Result<bool> {
        // Gitlink objects are stored in the submodule's repository.
        Ok(!mode.is_commit()
            && id
                .header()
                .context("failed to read diff object header")?
                .size()
                <= BLOB_BYTES)
    };
    match change {
        Change::Addition { id, entry_mode, .. } | Change::Deletion { id, entry_mode, .. } => {
            fits(id, *entry_mode)
        }
        Change::Modification {
            id,
            entry_mode,
            previous_id,
            previous_entry_mode,
            ..
        } => Ok(fits(id, *entry_mode)? && fits(previous_id, *previous_entry_mode)?),
        Change::Rewrite {
            id,
            entry_mode,
            source_id,
            source_entry_mode,
            ..
        } => Ok(fits(id, *entry_mode)? && fits(source_id, *source_entry_mode)?),
    }
}
