//! gix-native repository operations that replace individual `git` CLI calls.
//!
//! Every helper here mirrors exactly one CLI invocation (or a tightly coupled
//! pair, like `show <rev>:<path>` + `rev-parse <rev>:<path>`), so call sites
//! can migrate incrementally without changing their surrounding error-handling
//! shape. The regression guard in `cli_gateway.rs` still applies: raw git
//! process spawning is only allowed inside `cli_gateway.rs`.
//!
//! # Error semantics
//!
//! Helpers return `anyhow::Result`. Where the CLI call was used in an
//! "optional" style (e.g. `cat-file` failing → treat as missing), callers turn
//! the `Option`/`Err` into their existing fallback; see `codeowners.rs` for an
//! example.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{bail, Context};

fn open_repo(repo_path: &Path) -> anyhow::Result<gix::Repository> {
    gix::open(repo_path)
        .with_context(|| format!("failed to open repository: {}", repo_path.display()))
}

/// Equivalent of `git rev-parse <spec>` — resolve a revspec
/// (`refs/heads/main`, `HEAD`, a hex SHA, `<ref>^{commit}`, …) to a hex SHA.
pub fn rev_parse(repo_path: &Path, spec: &str) -> anyhow::Result<String> {
    let repo = open_repo(repo_path)?;
    let id = repo
        .rev_parse_single(spec)
        .with_context(|| format!("failed to resolve revision '{spec}'"))?;
    Ok(id.to_string())
}

/// Equivalent of `git rev-parse --verify <spec>` in an optional style:
/// `Ok(Some(sha))` when the spec resolves, `Ok(None)` when it does not.
pub fn try_rev_parse(repo_path: &Path, spec: &str) -> anyhow::Result<Option<String>> {
    let repo = open_repo(repo_path)?;
    match repo.rev_parse_single(spec) {
        Ok(id) => Ok(Some(id.to_string())),
        Err(_) => Ok(None),
    }
}

/// Equivalent of `git show <commitish>:<path>` (content) plus
/// `git rev-parse <commitish>:<path>` (blob SHA): returns
/// `(blob_sha, contents)` for the blob at `path` inside the tree of
/// `commitish`. `Ok(None)` when `path` does not exist in that tree.
pub fn blob_at(
    repo_path: &Path,
    commitish: &str,
    path: &str,
) -> anyhow::Result<Option<(String, Vec<u8>)>> {
    let repo = open_repo(repo_path)?;
    let id = repo
        .rev_parse_single(commitish)
        .with_context(|| format!("failed to resolve revision '{commitish}'"))?;
    let tree = id
        .object()
        .with_context(|| format!("failed to read object for '{commitish}'"))?
        .peel_to_tree()
        .with_context(|| format!("failed to peel '{commitish}' to a tree"))?;
    let Some(entry) = tree
        .lookup_entry_by_path(path)
        .with_context(|| format!("failed to look up '{path}' in tree of '{commitish}'"))?
    else {
        return Ok(None);
    };
    let object = entry
        .id()
        .object()
        .with_context(|| format!("failed to read blob for '{path}'"))?;
    if object.kind != gix::object::Kind::Blob {
        bail!(
            "'{path}' in '{commitish}' is not a blob but {}",
            object.kind
        );
    }
    Ok(Some((entry.id().to_string(), object.data.to_vec())))
}

/// What a non-directory tree entry is, as far as a packager cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeFileKind {
    /// Regular file, mode 100644.
    File,
    /// Executable regular file, mode 100755.
    Executable,
    /// Symbolic link, mode 120000.
    Symlink,
    /// Submodule commit pointer, mode 160000.
    Submodule,
}

/// One non-directory entry found by [`list_tree_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFileEntry {
    /// Path relative to the listed directory, `/`-separated, no leading `/`.
    pub path: String,
    pub kind: TreeFileKind,
    pub blob_sha: String,
    /// Blob size in bytes (0 for a submodule pointer).
    pub size: u64,
}

/// Result of [`list_tree_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeListing {
    /// Entries sorted by path (byte order, not git's tree order).
    pub entries: Vec<TreeFileEntry>,
    /// `true` when the walk stopped at the entry limit; `entries` is then a
    /// prefix of an unspecified order and must not be used as a whole.
    pub truncated: bool,
}

/// Directory depth the walk will follow below the listed directory.
const LIST_TREE_MAX_DEPTH: usize = 32;

/// Recursively list the non-directory entries under `dir` in the tree of
/// `commitish` (`dir` empty or `"."` means the root tree). Nothing is checked
/// out and no attribute or line-ending filter is applied: the listing is the
/// object database's content, byte for byte.
///
/// `Ok(None)` when `dir` does not exist or is not a directory. The walk stops
/// after `max_entries` entries and reports `truncated: true`, so a hostile
/// tree cannot make it unbounded. Paths that are not valid UTF-8 are an error.
pub fn list_tree_files(
    repo_path: &Path,
    commitish: &str,
    dir: &str,
    max_entries: usize,
) -> anyhow::Result<Option<TreeListing>> {
    use gix::bstr::ByteSlice;
    use gix::object::tree::EntryKind;

    let repo = open_repo(repo_path)?;
    let root = repo
        .rev_parse_single(commitish)
        .with_context(|| format!("failed to resolve revision '{commitish}'"))?
        .object()
        .with_context(|| format!("failed to read object for '{commitish}'"))?
        .peel_to_tree()
        .with_context(|| format!("failed to peel '{commitish}' to a tree"))?;

    let dir = dir.trim_matches('/');
    let start = if dir.is_empty() || dir == "." {
        root
    } else {
        let Some(entry) = root
            .lookup_entry_by_path(dir)
            .with_context(|| format!("failed to look up '{dir}' in tree of '{commitish}'"))?
        else {
            return Ok(None);
        };
        if !entry.mode().is_tree() {
            return Ok(None);
        }
        entry
            .id()
            .object()
            .with_context(|| format!("failed to read tree for '{dir}'"))?
            .into_tree()
    };

    let mut entries: Vec<TreeFileEntry> = Vec::new();
    let mut truncated = false;
    // (tree, path prefix, depth) — an explicit stack, so depth is bounded by us
    // and not by the thread's stack.
    let mut stack = vec![(start, String::new(), 0usize)];
    'walk: while let Some((tree, prefix, depth)) = stack.pop() {
        for entry in tree.iter() {
            let entry = entry.context("failed to decode a tree entry")?;
            let filename = entry
                .filename()
                .to_str()
                .map_err(|_| anyhow::anyhow!("tree entry name under '{prefix}' is not UTF-8"))?;
            let path = if prefix.is_empty() {
                filename.to_string()
            } else {
                format!("{prefix}/{filename}")
            };
            let kind = match entry.mode().kind() {
                EntryKind::Tree => {
                    if depth + 1 > LIST_TREE_MAX_DEPTH {
                        anyhow::bail!(
                            "directory nesting under '{dir}' is deeper than {LIST_TREE_MAX_DEPTH}"
                        );
                    }
                    let child = entry
                        .id()
                        .object()
                        .with_context(|| format!("failed to read tree '{path}'"))?
                        .into_tree();
                    stack.push((child, path, depth + 1));
                    continue;
                }
                EntryKind::Blob => TreeFileKind::File,
                EntryKind::BlobExecutable => TreeFileKind::Executable,
                EntryKind::Link => TreeFileKind::Symlink,
                EntryKind::Commit => TreeFileKind::Submodule,
            };
            if entries.len() >= max_entries {
                truncated = true;
                break 'walk;
            }
            let size = if kind == TreeFileKind::Submodule {
                0
            } else {
                repo.find_header(entry.oid())
                    .with_context(|| format!("failed to read size of '{path}'"))?
                    .size()
            };
            entries.push(TreeFileEntry {
                path,
                kind,
                blob_sha: entry.oid().to_string(),
                size,
            });
        }
    }
    entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    Ok(Some(TreeListing { entries, truncated }))
}

/// Read blobs by object id from one repository handle, in the order given.
/// An id that is not a blob is an error. Callers bound the total size using the
/// sizes from [`list_tree_files`] *before* calling this.
pub fn read_blobs(repo_path: &Path, blob_shas: &[String]) -> anyhow::Result<Vec<Vec<u8>>> {
    let repo = open_repo(repo_path)?;
    blob_shas
        .iter()
        .map(|sha| {
            let id = gix::ObjectId::from_hex(sha.as_bytes())
                .with_context(|| format!("'{sha}' is not an object id"))?;
            let object = repo
                .find_object(id)
                .with_context(|| format!("failed to read object {sha}"))?;
            if object.kind != gix::object::Kind::Blob {
                bail!("object {sha} is not a blob but {}", object.kind);
            }
            Ok(object.data.to_vec())
        })
        .collect()
}

/// Equivalent of `git update-ref <ref> <sha>` — create or move a reference to
/// `new_sha`, writing `log_message` into the reflog.
pub fn update_ref(
    repo_path: &Path,
    ref_name: &str,
    new_sha: &str,
    log_message: &str,
) -> anyhow::Result<()> {
    let repo = open_repo(repo_path)?;
    let id = repo
        .rev_parse_single(new_sha)
        .with_context(|| format!("failed to resolve new value '{new_sha}' for '{ref_name}'"))?;
    repo.reference(
        ref_name,
        id.detach(),
        gix::refs::transaction::PreviousValue::Any,
        log_message,
    )
    .with_context(|| format!("failed to update ref '{ref_name}' to {new_sha}"))?;
    Ok(())
}

/// Equivalent of `git update-ref -d <ref>` — delete a reference.
pub fn delete_ref(repo_path: &Path, ref_name: &str) -> anyhow::Result<()> {
    let repo = open_repo(repo_path)?;
    use gix::refs::transaction::{Change, PreviousValue, RefEdit, RefLog};

    let full_name: gix::refs::FullName = ref_name
        .try_into()
        .map_err(|e| anyhow::anyhow!("invalid ref name '{ref_name}': {e}"))?;

    repo.edit_reference(RefEdit {
        change: Change::Delete {
            expected: PreviousValue::Any,
            log: RefLog::AndReference,
        },
        name: full_name,
        deref: false,
    })
    .with_context(|| format!("failed to delete ref '{ref_name}'"))?;
    Ok(())
}

/// Delete a reference only if it still points at `expected_sha`.
///
/// The compare-and-swap form of [`delete_ref`]: when the ref moved (or is gone)
/// between the caller's read and this call, nothing is deleted and the error says
/// so. Without this a client that decided "this branch is merged, delete it" on a
/// stale tip could throw away newer commits.
pub fn delete_ref_if(repo_path: &Path, ref_name: &str, expected_sha: &str) -> anyhow::Result<()> {
    use gix::refs::transaction::{Change, PreviousValue, RefEdit, RefLog};
    use gix::refs::Target;

    let repo = open_repo(repo_path)?;
    let full_name: gix::refs::FullName = ref_name
        .try_into()
        .map_err(|e| anyhow::anyhow!("invalid ref name '{ref_name}': {e}"))?;
    let expected = gix::hash::ObjectId::from_hex(expected_sha.as_bytes())
        .map_err(|e| anyhow::anyhow!("invalid sha '{expected_sha}': {e}"))?;

    repo.edit_reference(RefEdit {
        change: Change::Delete {
            expected: PreviousValue::MustExistAndMatch(Target::Object(expected)),
            log: RefLog::AndReference,
        },
        name: full_name,
        deref: false,
    })
    .with_context(|| format!("failed to delete ref '{ref_name}' (it moved or no longer exists)"))?;
    Ok(())
}

/// Outcome of [`rebase_merge`].
#[derive(Debug)]
pub enum RebaseOutcome {
    /// The base ref was moved to the rebased head; carries the new base SHA.
    Rebased(String),
    /// A head commit conflicts while being replayed; carries a description.
    /// The base ref is left untouched.
    Conflict(String),
    /// The base ref advanced while commits were being replayed; the update
    /// was rejected (concurrency guard, equivalent to the non-fast-forward
    /// push rejection of the previous `git rebase` + `git push` flow).
    BaseAdvanced,
}

/// Rebase `head_rev` (any revspec: a branch ref, a fork ref, or a SHA) onto
/// `base_branch` (the PR "Rebase and merge" strategy) using only gix
/// primitives - the pure-Rust replacement for the previous
/// `git clone --no-checkout` / `fetch` / `checkout --detach` / `rebase` /
/// `push` worktree chain.
///
/// Semantics mirror `git rebase` defaults:
/// - commits are replayed along the head's first-parent chain since the
///   merge base, oldest first;
/// - merge commits are dropped (linearization);
/// - replays that would produce an empty commit are skipped;
/// - original author identity and message are preserved; the committer is
///   `IronForge <noreply@ironforge.local>`;
/// - the base ref is updated with an expected-value guard so a concurrently
///   advanced base is rejected instead of overwritten.
///
/// The implementation is deliberately a thin, single function so it can be
/// swapped for a future native gix rebase API without touching call sites;
/// the characterization tests in `ops::tests` pin the semantics for that day.
pub fn rebase_merge(
    repo_path: &Path,
    base_branch: &str,
    head_rev: &str,
) -> anyhow::Result<RebaseOutcome> {
    let repo = open_repo(repo_path)?;
    let base_ref: gix::refs::FullName = format!("refs/heads/{base_branch}")
        .try_into()
        .map_err(|e| anyhow::anyhow!("invalid base branch ref: {e}"))?;

    let base_id = repo
        .rev_parse_single(format!("refs/heads/{base_branch}").as_str())
        .with_context(|| format!("base branch '{base_branch}' not found"))?;
    let head_id = repo
        .rev_parse_single(head_rev)
        .with_context(|| format!("head revision '{head_rev}' not found"))?;
    let base_sha = base_id.detach();
    let head_sha = head_id.detach();

    match replay_onto(&repo, base_sha, head_sha)? {
        Replayed::Ready { sha, .. } if sha == base_sha => {
            Ok(RebaseOutcome::Rebased(sha.to_string()))
        }
        Replayed::Ready { sha, .. } => match update_base_ref(&repo, base_ref, base_sha, sha) {
            Ok(()) => Ok(RebaseOutcome::Rebased(sha.to_string())),
            Err(_) => Ok(RebaseOutcome::BaseAdvanced),
        },
        Replayed::Conflict { commit } => Ok(RebaseOutcome::Conflict(format!(
            "commit {commit} conflicts while rebasing onto {base_branch}"
        ))),
        Replayed::NoMergeBase => {
            anyhow::bail!("no merge base between '{base_branch}' and '{head_rev}'")
        }
    }
}

/// Result of replaying immutable tips. No references are edited.
#[derive(Debug)]
pub enum Replayed {
    Ready {
        sha: gix::ObjectId,
        created_commits: usize,
    },
    Conflict {
        commit: gix::ObjectId,
    },
    NoMergeBase,
}

/// Replay commits from `head` onto `base` with the same semantics as rebase
/// merge. A caller can pass a repository backed by in-memory object writes
/// to preview the result, or a disposable object store before updating a ref.
pub fn replay_onto(
    repo: &gix::Repository,
    base_sha: gix::ObjectId,
    head_sha: gix::ObjectId,
) -> anyhow::Result<Replayed> {
    let Some(merge_base) = repo.merge_base(base_sha, head_sha)? else {
        return Ok(Replayed::NoMergeBase);
    };
    if merge_base.detach() == base_sha {
        return Ok(Replayed::Ready {
            sha: head_sha,
            created_commits: 0,
        });
    }

    // Collect the commits to replay: everything reachable from head but not
    // from the base (i.e. `git rev-list base..head`), then order parents
    // before children (topological, oldest-first among ready commits) like
    // `git rev-list --topo-order --reverse`.
    let replay_set: Vec<gix::hash::ObjectId> = repo
        .rev_walk([head_sha])
        .with_hidden([base_sha])
        .all()
        .map_err(|error| anyhow::anyhow!("failed to walk head history: {error}"))?
        .map(|item| item.map(|info| info.id))
        .collect::<Result<_, _>>()?;

    struct Node {
        id: gix::hash::ObjectId,
        time: i64,
        is_merge: bool,
        parents_in_set: Vec<gix::hash::ObjectId>,
    }
    let mut nodes: Vec<Node> = Vec::with_capacity(replay_set.len());
    for id in &replay_set {
        let commit = repo
            .find_object(*id)
            .with_context(|| format!("failed to read commit {id}"))?
            .into_commit();
        let parents: Vec<gix::hash::ObjectId> = commit
            .parent_ids()
            .map(|parent| parent.detach())
            .filter(|parent| replay_set.contains(parent))
            .collect();
        let time = commit.time().map(|time| time.seconds).unwrap_or_default();
        nodes.push(Node {
            id: *id,
            time,
            is_merge: commit.parent_ids().count() > 1,
            parents_in_set: parents,
        });
    }

    // Kahn's algorithm, oldest-commit-time first among ready nodes.
    let mut chain: Vec<gix::hash::ObjectId> = Vec::with_capacity(nodes.len());
    let mut done: std::collections::HashSet<gix::hash::ObjectId> =
        std::collections::HashSet::with_capacity(nodes.len());
    while !nodes.is_empty() {
        let pick = nodes
            .iter()
            .position(|node| {
                node.parents_in_set
                    .iter()
                    .all(|parent| done.contains(parent))
            })
            .and_then(|first_ready| {
                nodes[first_ready..]
                    .iter()
                    .enumerate()
                    .filter(|(_, node)| {
                        node.parents_in_set
                            .iter()
                            .all(|parent| done.contains(parent))
                    })
                    .min_by_key(|(_, node)| node.time)
                    .map(|(offset, _)| first_ready + offset)
            });
        let Some(pick) = pick else {
            anyhow::bail!("cycle detected while ordering replay commits");
        };
        let node = nodes.swap_remove(pick);
        done.insert(node.id);
        if !node.is_merge {
            // `git rebase` drops merge commits (default linearization).
            chain.push(node.id);
        }
    }

    let options: gix::merge::tree::Options = repo
        .tree_merge_options()
        .map_err(|error| anyhow::anyhow!("failed to get tree merge options: {error}"))?;
    let now = gix::date::Time::now_utc();
    // `SignatureRef.time` is the raw git timestamp string (`<seconds> <offset>`).
    let committer_time = format!("{} +0000", now.seconds);
    let committer = gix::actor::SignatureRef {
        name: "IronForge".as_bytes().into(),
        email: "noreply@ironforge.local".as_bytes().into(),
        time: committer_time.as_str(),
    };

    let mut running_head = base_sha;
    let mut created_commits = 0;
    let mut running_tree = repo
        .find_object(running_head)?
        .into_commit()
        .tree_id()
        .with_context(|| format!("failed to resolve tree of base commit {running_head}"))?
        .detach();

    for commit_sha in chain {
        let commit = repo
            .find_object(commit_sha)
            .with_context(|| format!("failed to read commit {commit_sha}"))?
            .into_commit();

        // `git rebase` drops merge commits (default linearization).
        if commit.parent_ids().count() > 1 {
            continue;
        }

        let Some(first_parent) = commit.parent_ids().next() else {
            anyhow::bail!("commit {commit_sha} on the head chain has no parent");
        };
        let ancestor_tree = repo
            .find_object(first_parent)?
            .into_commit()
            .tree_id()
            .with_context(|| format!("failed to resolve parent tree for replay of {commit_sha}"))?
            .detach();

        let other_label = commit_sha.to_string();
        let labels = gix::merge::blob::builtin_driver::text::Labels {
            current: Some("base".into()),
            other: Some(other_label.as_str().into()),
            ancestor: None,
        };
        let mut outcome = repo
            .merge_trees(
                ancestor_tree,
                running_tree,
                commit.tree_id()?.detach(),
                labels,
                options.clone(),
            )
            .map_err(|error| {
                anyhow::anyhow!("failed to merge tree while replaying {commit_sha}: {error}")
            })?;
        if !outcome.conflicts.is_empty() {
            return Ok(Replayed::Conflict { commit: commit_sha });
        }
        let new_tree = outcome
            .tree
            .write()
            .map_err(|error| anyhow::anyhow!("failed to write replayed tree: {error}"))?
            .detach();

        // A replay that does not change the tree is an empty commit (already
        // applied to the base) - `git rebase` skips it.
        if new_tree == running_tree {
            continue;
        }

        // Preserve the original author identity and message verbatim.
        let author = commit
            .author()
            .with_context(|| format!("failed to read author of {commit_sha}"))?;
        let message = commit
            .message_raw()
            .with_context(|| format!("failed to read message of {commit_sha}"))?;
        let message = std::str::from_utf8(message)
            .with_context(|| format!("commit message of {commit_sha} is not UTF-8"))?;

        let rebased = repo
            .new_commit_as(committer, author, message, new_tree, [running_head])
            .map_err(|error| {
                anyhow::anyhow!("failed to create rebased commit for {commit_sha}: {error}")
            })?;
        running_head = rebased.id().detach();
        running_tree = new_tree;
        created_commits += 1;
    }

    Ok(Replayed::Ready {
        sha: running_head,
        created_commits,
    })
}

/// Move the base ref from `expected_old` to `new_sha`, rejecting the update
/// if the ref is no longer at `expected_old` (concurrent advance guard,
/// equivalent to a non-fast-forward push rejection).
fn update_base_ref(
    repo: &gix::Repository,
    base_ref: gix::refs::FullName,
    expected_old: gix::hash::ObjectId,
    new_sha: gix::hash::ObjectId,
) -> anyhow::Result<()> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "rebase merge".into(),
            },
            expected: PreviousValue::ExistingMustMatch(gix::refs::Target::Object(expected_old)),
            new: gix::refs::Target::Object(new_sha),
        },
        name: base_ref,
        deref: false,
    })
    .map_err(|error| anyhow::anyhow!("base ref update rejected: {error}"))?;
    Ok(())
}

/// Archive container formats, mirroring the `git archive --format=` values
/// the HTTP API exposes (`.tar`, `.tar.gz`/`.tgz`, `.zip`).
#[derive(Clone, Copy, Debug)]
pub enum ArchiveFormat {
    Tar,
    TarGz,
    Zip,
}

/// Equivalent of `git archive --format=<fmt> <commitish>` — returns the
/// archive bytes for the tree of `commitish`.
///
/// Uses gix's `worktree_stream` + `worktree_archive` (gix-archive), which
/// apply `export-ignore` attributes and checkout filters like the CLI does.
pub fn archive(
    repo_path: &Path,
    commitish: &str,
    format: ArchiveFormat,
) -> anyhow::Result<Vec<u8>> {
    use std::sync::atomic::AtomicBool;

    let repo = open_repo(repo_path)?;
    let commit = repo
        .rev_parse_single(commitish)
        .with_context(|| format!("failed to resolve revision '{commitish}'"))?
        .object()
        .with_context(|| format!("failed to read object for '{commitish}'"))?
        .peel_to_commit()
        .with_context(|| format!("'{commitish}' is not a commit"))?;
    let tree_id = commit
        .tree_id()
        .with_context(|| format!("failed to resolve tree of '{commitish}'"))?;
    let (stream, _index) = repo
        .worktree_stream(tree_id.detach())
        .map_err(|error| anyhow::anyhow!("failed to stream tree for archive: {error}"))?;

    let format = match format {
        ArchiveFormat::Tar => gix::worktree::archive::Format::Tar,
        ArchiveFormat::TarGz => gix::worktree::archive::Format::TarGz {
            compression_level: None,
        },
        ArchiveFormat::Zip => gix::worktree::archive::Format::Zip {
            compression_level: None,
        },
    };
    // Like `git archive`, stamp entries with the commit's timestamp.
    let modification_time = commit.time().map(|time| time.seconds).unwrap_or_default();
    let options = gix::worktree::archive::Options {
        format,
        tree_prefix: None,
        modification_time,
    };
    let should_interrupt = AtomicBool::new(false);
    let mut out = std::io::Cursor::new(Vec::new());
    repo.worktree_archive(
        stream,
        &mut out,
        gix::progress::Discard,
        &should_interrupt,
        options,
    )
    .map_err(|error| anyhow::anyhow!("failed to write archive: {error}"))?;
    Ok(out.into_inner())
}

/// Equivalent of `git verify-commit <sha>` — returns `true` when the commit
/// carries a cryptographically valid signature.
///
/// Requires the gix `command` feature: verification shells out to the
/// configured GPG program, exactly like the CLI does.
pub fn verify_commit(repo_path: &Path, sha: &str) -> anyhow::Result<bool> {
    let repo = open_repo(repo_path)?;
    verify_commit_with_repo(&repo, sha)
}

/// Same as [`verify_commit`] but takes an already-open `Repository`.
pub fn verify_commit_with_repo(repo: &gix::Repository, sha: &str) -> anyhow::Result<bool> {
    let commit = repo
        .rev_parse_single(sha)
        .with_context(|| format!("failed to resolve commit '{sha}'"))?
        .object()
        .with_context(|| format!("failed to read object for commit '{sha}'"))?
        .peel_to_commit()
        .with_context(|| format!("'{sha}' is not a commit"))?;
    let outcome = commit
        .verify_signature()
        .with_context(|| format!("signature verification failed for commit {sha}"))?;
    Ok(outcome.is_some_and(|signed| signed.is_valid()))
}

// ─── Final CLI coverage: graph walking, pack I/O, tree-edit commits ─────────

/// gix-native replacement for `git rev-list <include> [^<exclude>]`: returns
/// the hex SHAs of every commit reachable from `include`, minus those
/// reachable from `exclude` when given.
pub fn commits_between(
    repo: &gix::Repository,
    include: gix::hash::ObjectId,
    exclude: Option<gix::hash::ObjectId>,
) -> anyhow::Result<Vec<String>> {
    let mut walk = repo.rev_walk([include]);
    if let Some(hidden) = exclude {
        walk = walk.with_hidden([hidden]);
    }
    Ok(walk
        .all()
        .map_err(|error| anyhow::anyhow!("failed to walk commit graph from {include}: {error}"))?
        .filter_map(|item| item.ok().map(|info| info.id.to_string()))
        .collect())
}

/// gix-native replacement for
/// `git rev-list --parents [--max-age=<ts>] <starts> --not <excluded>`:
/// returns `(oid_hex, parent_hexes)` pairs for every commit reachable from
/// `starts` except those reachable from `excluded`, limited to commits newer
/// than `max_age` when given (traversal stops at the cutoff like the CLI).
pub fn commit_graph(
    repo: &gix::Repository,
    starts: &[gix::hash::ObjectId],
    max_age: Option<i64>,
    excluded: &[gix::hash::ObjectId],
) -> anyhow::Result<Vec<(String, Vec<String>)>> {
    use gix::revision::walk::Sorting;
    use gix::traverse::commit::simple::CommitTimeOrder;

    let mut walk = repo.rev_walk(starts.iter().copied());
    if let Some(cutoff) = max_age {
        walk = walk.sorting(Sorting::ByCommitTimeCutoff {
            order: CommitTimeOrder::NewestFirst,
            seconds: cutoff,
        });
    }
    if !excluded.is_empty() {
        walk = walk.with_hidden(excluded.iter().copied());
    }
    let mut graph = Vec::new();
    for item in walk
        .all()
        .map_err(|error| anyhow::anyhow!("failed to walk commit graph: {error}"))?
    {
        let info = item.map_err(|error| anyhow::anyhow!("commit graph walk failed: {error}"))?;
        let parents: Vec<String> = info
            .parent_ids
            .into_iter()
            .map(|parent| parent.to_string())
            .collect();
        graph.push((info.id.to_string(), parents));
    }
    Ok(graph)
}

/// Partial-clone object filter: the subset of `--filter=<spec>` that
/// `upload-pack` honours when building a pack.
///
/// Components are ANDed, matching git. Specs we do not implement
/// (`sparse:oid=`, `tree:<n>` for n > 0) parse to `None`, and the caller
/// then sends the full pack — always protocol-correct, just not bandwidth-optimal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectFilter {
    components: Vec<FilterComponent>,
}

impl ObjectFilter {
    /// Parse a protocol filter spec, or `None` when it is not one we apply.
    ///
    /// `combine:` nests and may contain empty components
    /// (`combine:blob:none+`); git ignores the empty ones, so we do too.
    pub fn parse(spec: &str) -> Option<Self> {
        let mut components = Vec::new();
        if !parse_filter_spec(spec, &mut components)? {
            return None;
        }
        Some(Self { components })
    }

    /// Whether an object of this kind and size belongs in the pack.
    fn keeps(&self, kind: gix::object::Kind, size: u64, tip: bool) -> bool {
        self.components
            .iter()
            .all(|component| component.keeps(kind, size, tip))
    }
}

/// One component of a partial-clone filter spec.
///
/// Semantics were verified against git 2.54 by feeding the same repository
/// through `git pack-objects --revs --filter=<spec>` and counting the objects
/// in the resulting pack:
///
/// * Components are **ANDed**: an object is kept only if every component keeps
///   it.
/// * The `blob:*` and `tree:0` families never prune commits or tags:
///   those carry the history and reach the refs the client asked for.
/// * `object:type=<type>` keeps only objects of that type, plus the **tip**
///   commits the client named (it must have somewhere to start walking).
///   Historical commits are dropped unless the type is `commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterComponent {
    /// `blob:none` — no blobs.
    BlobNone,
    /// `blob:limit=<n>[kmg]` — blobs above the limit are left out.
    BlobLimit(u64),
    /// `tree:0` — no trees either (commits and tags only).
    TreeNone,
    /// `object:type=blob` — blobs plus the tip commits.
    TypeBlob,
    /// `object:type=tree` — trees plus the tip commits.
    TypeTree,
    /// `object:type=commit` — commits only.
    TypeCommit,
    /// `object:type=tag` — only the tip commits; tag objects the client
    /// explicitly wants are kept by the `requested` set, not by this filter.
    TypeTag,
}

impl FilterComponent {
    fn parse(spec: &str) -> Option<Self> {
        match spec {
            "blob:none" => Some(Self::BlobNone),
            "tree:0" => Some(Self::TreeNone),
            "object:type=blob" => Some(Self::TypeBlob),
            "object:type=tree" => Some(Self::TypeTree),
            "object:type=commit" => Some(Self::TypeCommit),
            "object:type=tag" => Some(Self::TypeTag),
            _ => {
                let limit = spec.strip_prefix("blob:limit=")?;
                let (digits, unit) = match limit.chars().last()? {
                    'k' | 'K' => (&limit[..limit.len() - 1], 1024),
                    'm' | 'M' => (&limit[..limit.len() - 1], 1024 * 1024),
                    'g' | 'G' => (&limit[..limit.len() - 1], 1024 * 1024 * 1024),
                    _ => (limit, 1),
                };
                digits
                    .parse::<u64>()
                    .ok()?
                    .checked_mul(unit)
                    .map(Self::BlobLimit)
            }
        }
    }

    /// Whether this component keeps an object of the given kind and size.
    fn keeps(self, kind: gix::object::Kind, size: u64, tip: bool) -> bool {
        use gix::object::Kind;
        match self {
            // Commits and tags always survive these: they are the skeleton the
            // client walks, and tree:0 exists precisely to send just them.
            Self::BlobNone | Self::BlobLimit(_) | Self::TreeNone => match kind {
                Kind::Blob => match self {
                    // tree:0 means "commits only", so it drops blobs as well.
                    Self::BlobNone | Self::TreeNone => false,
                    Self::BlobLimit(limit) => size <= limit,
                    _ => true,
                },
                Kind::Tree => !matches!(self, Self::TreeNone),
                _ => true,
            },
            Self::TypeBlob => kind == Kind::Blob || (kind == Kind::Commit && tip),
            Self::TypeTree => kind == Kind::Tree || (kind == Kind::Commit && tip),
            Self::TypeCommit => kind == Kind::Commit,
            Self::TypeTag => kind == Kind::Commit && tip,
        }
    }
}

/// Recursively collect the components of the spec into the output list.
///
/// Returns `Some(false)` when the spec is a well-formed git filter we do not
/// implement (the caller falls back to a full pack), and `None` when the spec
/// is malformed. Git accepts an empty component inside `combine:` (for
/// example `combine:blob:none+`), meaning "no constraint", so those
/// contribute nothing.
fn parse_filter_spec(spec: &str, out: &mut Vec<FilterComponent>) -> Option<bool> {
    let Some(rest) = spec.strip_prefix("combine:") else {
        return match FilterComponent::parse(spec) {
            Some(component) => {
                out.push(component);
                Some(true)
            }
            // Well-formed but unimplemented: sparse:oid=<oid>, tree:<n> with
            // n > 0, a bad blob:limit= number, and so on.
            None => Some(false),
        };
    };
    if rest.is_empty() {
        return None;
    }
    let mut supported = true;
    for part in rest.split('+') {
        if part.is_empty() {
            continue;
        }
        supported &= parse_filter_spec(part, out)?;
    }
    Some(supported)
}

/// gix-native replacement for `git pack-objects` — generates a version-2
/// packfile containing `input_ids` plus every object they expand to.
///
/// Inputs are usually commits (expanded with `TreeContents`: the commit plus
/// its full tree contents) and tag objects, which are included verbatim.
/// Callers pre-compute the commit list via `rev_walk` negotiation, mirroring
/// `pack-objects --revs` with `^have` exclusions.
///
/// The pack is written into a `Vec` for callers that need the bytes in memory.
/// Protocol paths should use [`generate_pack_into`] and stream instead.
pub fn generate_pack(
    repo: &gix::Repository,
    input_ids: Vec<gix::hash::ObjectId>,
) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    generate_pack_into(repo, input_ids, &mut out)?;
    Ok(out)
}

/// [`generate_pack`] writing into any [`std::io::Write`] (T38).
///
/// Nothing is buffered here: gix' encoder hands each entry straight to `out`, so
/// peak memory is the encoder's per-object bookkeeping rather than the whole
/// pack. Returns the writer so callers can finish it (flush, `into_inner`, …).
pub fn generate_pack_into<W: std::io::Write>(
    repo: &gix::Repository,
    input_ids: Vec<gix::hash::ObjectId>,
    out: W,
) -> anyhow::Result<W> {
    generate_pack_filtered_into(repo, input_ids, None, &HashSet::new(), out)
}

/// [`generate_pack`] that leaves out the objects `filter` rejects.
///
/// `requested` are objects the client asked for by name; a filter only prunes
/// what traversal discovers, so these are always kept (a partial clone's lazy
/// fetch re-sends its filter together with `want <blob>`).
pub fn generate_pack_filtered(
    repo: &gix::Repository,
    input_ids: Vec<gix::hash::ObjectId>,
    filter: Option<ObjectFilter>,
    requested: &HashSet<gix::hash::ObjectId>,
) -> anyhow::Result<Vec<u8>> {
    // No tips: this entry point is used by callers that hand over a whole
    // object set (fork copies, archives), where "the commits the client asked
    // for" is not a meaningful notion. `pack_for_wants_filtered` passes the
    // real wants through the `_with_tips` variant below.
    generate_pack_filtered_with_tips(repo, input_ids, filter, requested, &HashSet::new())
}

/// [`generate_pack_filtered`] writing into any [`std::io::Write`] (T38); see
/// [`generate_pack_into`] for why protocol paths prefer this.
pub fn generate_pack_filtered_into<W: std::io::Write>(
    repo: &gix::Repository,
    input_ids: Vec<gix::hash::ObjectId>,
    filter: Option<ObjectFilter>,
    requested: &HashSet<gix::hash::ObjectId>,
    out: W,
) -> anyhow::Result<W> {
    generate_pack_filtered_with_tips_into(repo, input_ids, filter, requested, &HashSet::new(), out)
}

/// Same as the wrapper above, but the caller decides which inputs are tips.
///
/// `object:type` filters keep tip commits and drop the historical ones, so the
/// distinction matters for them; every other filter ignores `tips`.
pub fn generate_pack_filtered_with_tips(
    repo: &gix::Repository,
    input_ids: Vec<gix::hash::ObjectId>,
    filter: Option<ObjectFilter>,
    requested: &HashSet<gix::hash::ObjectId>,
    tips: &HashSet<gix::hash::ObjectId>,
) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    generate_pack_filtered_with_tips_into(repo, input_ids, filter, requested, tips, &mut out)?;
    Ok(out)
}

/// [`generate_pack_filtered_with_tips`] writing into any [`std::io::Write`].
pub fn generate_pack_filtered_with_tips_into<W: std::io::Write>(
    repo: &gix::Repository,
    input_ids: Vec<gix::hash::ObjectId>,
    filter: Option<ObjectFilter>,
    requested: &HashSet<gix::hash::ObjectId>,
    tips: &HashSet<gix::hash::ObjectId>,
    out: W,
) -> anyhow::Result<W> {
    generate_pack_with(
        repo,
        input_ids,
        filter,
        requested,
        tips,
        PackObjectExpansion::TreeContents,
        out,
    )
}

/// How the inputs handed to [`generate_pack_with`] become pack objects.
#[derive(Clone, Copy)]
enum PackObjectExpansion<'a> {
    /// Every input's full contents. Cloning semantics: the client owns
    /// nothing, so everything reachable from each commit is sent.
    TreeContents,
    /// Only what a client holding the walk's hidden tips (the `have` lines)
    /// cannot already have. Each commit is expanded as the diff against its
    /// parents instead of as its whole tree, so a one-file change ships a
    /// one-file delta rather than the entire work tree (T37).
    ///
    /// `conservative` inputs are expanded in full anyway: nothing in the walk
    /// proves the client already has their contents (annotated tag objects,
    /// trees a partial clone asked for by name).
    Incremental {
        conservative: &'a [gix::hash::ObjectId],
    },
}

/// Thread budget for the pack pipeline, from `IRONFORGE_PACK_THREADS`.
///
/// Unset — the default — leaves gix to use every core, which is the behaviour
/// this server has always had. The knob exists because the pipeline's working
/// set is roughly `threads x chunk of in-flight entries` (T38 measured ~208 MiB
/// at 16 threads and ~123 MiB at 8 for a 20 000-commit repository), and a small
/// host may prefer the slower, smaller setting. See `docs/performance.md`.
///
/// Read per call rather than cached: a pack takes seconds, one `getenv` does not
/// matter, and it keeps the value testable.
fn pack_thread_limit() -> Option<usize> {
    let limit = parse_pack_threads(std::env::var("IRONFORGE_PACK_THREADS").ok().as_deref());
    // Say once, at the first pack, what the pipeline is actually using: the
    // only other way to find out is to read RSS curves and time them.
    static ANNOUNCED: std::sync::Once = std::sync::Once::new();
    ANNOUNCED.call_once(|| {
        let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
        match limit {
            Some(threads) => tracing::info!(
                threads,
                cores,
                "pack pipeline thread budget set by IRONFORGE_PACK_THREADS"
            ),
            None => tracing::info!(
                cores,
                "pack pipeline uses every available core (IRONFORGE_PACK_THREADS unset)"
            ),
        }
    });
    limit
}

/// `None` means "let gix use every core".
///
/// `0`, an empty value and anything unparsable fall back to the default with a
/// warning instead of being taken literally: silently encoding a pack on one
/// thread would look like a mysterious 8x slowdown rather than a typo.
fn parse_pack_threads(raw: Option<&str>) -> Option<usize> {
    let raw = raw?;
    match raw.trim().parse::<usize>() {
        Ok(threads) if threads > 0 => Some(threads),
        _ => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    value = raw,
                    "IRONFORGE_PACK_THREADS must be a positive integer; using all cores"
                );
            });
            None
        }
    }
}

/// Count the pack objects for `input_ids` under `expansion`.
///
/// `db` must be an odb handle with pack unloading prevented; see
/// [`generate_pack_with`] for why.
fn count_pack_objects(
    db: &gix::odb::Handle,
    input_ids: Vec<gix::hash::ObjectId>,
    expansion: gix::odb::pack::data::output::count::objects::ObjectExpansion,
) -> anyhow::Result<Vec<gix::odb::pack::data::output::Count>> {
    use gix::odb::pack::data::output;
    use gix::progress::Discard;

    let should_interrupt = std::sync::atomic::AtomicBool::new(false);
    // gix-pack 0.77 narrowed the iterator item error to `gix::Error`
    // (gix-error), so the ids are boxed with that error type.
    let input: Box<dyn Iterator<Item = Result<gix::hash::ObjectId, gix::Error>> + Send> =
        Box::new(input_ids.into_iter().map(Ok));
    let (counts, _outcome) = output::count::objects(
        db.clone(),
        input,
        &Discard,
        &should_interrupt,
        output::count::objects::Options {
            thread_limit: pack_thread_limit(),
            chunk_size: 10,
            input_object_expansion: expansion,
        },
    )
    .map_err(|error| anyhow::anyhow!("failed to count pack objects: {error}"))?;
    Ok(counts)
}

/// `out` receives the pack stream as it is encoded; see [`generate_pack_into`].
fn generate_pack_with<W: std::io::Write>(
    repo: &gix::Repository,
    input_ids: Vec<gix::hash::ObjectId>,
    filter: Option<ObjectFilter>,
    requested: &HashSet<gix::hash::ObjectId>,
    tips: &HashSet<gix::hash::ObjectId>,
    expansion: PackObjectExpansion<'_>,
    out: W,
) -> anyhow::Result<W> {
    use gix::odb::pack::data::output;
    use gix::progress::Discard;

    // `repo.objects` is a memory `Proxy` which does not implement
    // `gix_pack::Find`; unwrap down to the `Cache` (which does) for the
    // pack pipeline while writes elsewhere keep using the proxy.
    let mut db = repo.objects.clone().into_inner();
    // `output::count::objects` hardcodes `allow_pack_lookups = true`, so it
    // always reaches `Find::location_by_oid`, which asserts the handle is in
    // `KeepDeletedPacksAvailable` mode. A freshly created handle defaults to
    // `DeletedPacksAreInaccessible`, so without this the gix worker thread
    // panics ("BUG: handle must be configured to `prevent_pack_unload()`")
    // and — with `panic = "abort"` — takes the whole server process down.
    db.prevent_pack_unload();

    let mut counts = match expansion {
        PackObjectExpansion::TreeContents => count_pack_objects(
            &db,
            input_ids,
            output::count::objects::ObjectExpansion::TreeContents,
        )?,
        PackObjectExpansion::Incremental { conservative } => {
            let incremental: Vec<gix::hash::ObjectId> = input_ids
                .into_iter()
                .filter(|id| !conservative.contains(id))
                .collect();
            // `TreeAdditionsComparedToAncestor` compares each input commit with
            // its parents (merges: with every parent, unioned) and fully
            // expands only parentless commits. It does not itself walk the
            // ancestor chain, so the walk being pruned by `haves` is exactly
            // the input it wants.
            let mut counts = count_pack_objects(
                &db,
                incremental,
                output::count::objects::ObjectExpansion::TreeAdditionsComparedToAncestor,
            )?;
            if !conservative.is_empty() {
                let anchored = count_pack_objects(
                    &db,
                    conservative.to_vec(),
                    output::count::objects::ObjectExpansion::TreeContents,
                )?;
                // Both passes can name the same object (a tag's target commit
                // may also be walk-reachable); a pack entry must appear once.
                let covered: HashSet<gix::hash::ObjectId> =
                    anchored.iter().map(|count| count.id).collect();
                counts.retain(|count| !covered.contains(&count.id));
                counts.extend(anchored);
            }
            counts
        }
    };

    if let Some(filter) = filter {
        // An object whose header cannot be read is kept: sending too much is
        // protocol-correct, dropping something the client needs is not.
        counts.retain(|count| {
            requested.contains(&count.id)
                || repo
                    .find_header(count.id)
                    .map(|header| {
                        filter.keeps(header.kind(), header.size(), tips.contains(&count.id))
                    })
                    .unwrap_or(true)
        });
    }

    let num_entries = counts.len() as u32;

    // gix-pack 0.77 made `iter_from_counts` fallible (it now resolves options
    // and can fail before any work starts) and it returns the iterator inside
    // a `Result`.
    let entries = output::entry::iter_from_counts(
        counts,
        db,
        Box::new(Discard),
        output::entry::iter_from_counts::Options {
            allow_thin_pack: false,
            thread_limit: pack_thread_limit(),
            ..Default::default()
        },
    )
    .map_err(|error| anyhow::anyhow!("failed to start pack entry iteration: {error}"))?;

    let mut pack = out;
    {
        use gix::parallel::InOrderIter;
        let in_order = InOrderIter::from(entries);
        // `W: Write` is all gix needs; the pack is emitted entry by entry, so a
        // network sink keeps peak memory flat instead of holding the whole pack.
        let mut writer = output::bytes::FromEntriesIter::new(
            in_order,
            &mut pack,
            num_entries,
            gix::odb::pack::data::Version::V2,
            repo.object_hash(),
        );
        for chunk in &mut writer {
            chunk.map_err(|error| anyhow::anyhow!("failed to write pack entry: {error}"))?;
        }
    }
    Ok(pack)
}

/// gix-native replacement for `git pack-objects --all --stdout`: packs every
/// object reachable from every ref. Callers: the V1 upload-pack empty-`want` fallback (`protocol/upload_pack.rs:371`) and `fork_repo` (`rg-core/src/repo/service.rs:1241`, non-protocol — shallow/filter/haves do not apply there).
pub fn pack_universe(repo_path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    pack_universe_into(repo_path, &mut out)?;
    Ok(out)
}

/// [`pack_universe`] writing into any [`std::io::Write`] (T38).
pub fn pack_universe_into<W: std::io::Write>(repo_path: &Path, out: W) -> anyhow::Result<W> {
    let repo = open_repo(repo_path)?;
    let mut inputs: Vec<gix::hash::ObjectId> = Vec::new();
    let mut walk_tips: Vec<gix::hash::ObjectId> = Vec::new();

    let platform = repo
        .references()
        .map_err(|error| anyhow::anyhow!("failed to list refs: {error}"))?;
    let refs = platform
        .all()
        .map_err(|error| anyhow::anyhow!("failed to iterate refs: {error}"))?;
    for reference in refs.flatten() {
        let target = reference.target();
        let Some(id) = target.try_id() else {
            continue;
        };
        let id = gix::hash::ObjectId::from(id);
        // Tag objects (and any other non-commit ref targets) go in verbatim.
        inputs.push(id);
        if let Some(commit) = repo
            .find_object(id)
            .ok()
            .and_then(|object| object.peel_to_commit().ok())
            .map(|commit| commit.id().detach())
        {
            walk_tips.push(commit);
        }
    }

    if !walk_tips.is_empty() {
        let commits: Vec<gix::hash::ObjectId> = repo
            .rev_walk(walk_tips)
            .all()
            .map_err(|error| anyhow::anyhow!("failed to walk all refs: {error}"))?
            .filter_map(|item| item.ok().map(|info| info.id))
            .collect();
        inputs.extend(commits);
    }
    generate_pack_into(&repo, inputs, out)
}

/// gix-native replacement for `git pack-objects --revs --stdout [--thin]`:
/// packs everything reachable from `wants` minus everything reachable from
/// `haves`.
///
/// Pruning happens at two levels. The commit walk stops at `haves`
/// (`rev_walk().with_hidden`), and each surviving commit contributes only the
/// tree/blob delta against its parents rather than its whole work tree — the
/// same object-level difference `pack-objects` computes (T37). See
/// [`PackObjectExpansion::Incremental`].
///
/// `shallow_boundaries` carries the **new** shallow boundary set when the
/// client is deepening (or unshallowing). In that mode the traversal stops at
/// those boundaries instead of at `haves`, and each boundary commit's tree
/// contents are added explicitly (the client owns the boundary commit but not
/// its trees), so this mode keeps the whole-tree expansion.
///
/// `shallow_mode` disambiguates an empty `shallow_boundaries`:
/// - `false` — ordinary fetch: `haves` prune the walk.
/// - `true`  — deepening request whose new boundary set is empty, i.e. a full
///   `--unshallow`. A shallow client's `have` lines only assert that it holds
///   those commits, **not** that it holds their ancestry, so pruning by
///   `haves` here would cut the very history the client is asking for. With
///   `want == have` (git sends the tip as both) the walk degenerates to empty
///   and the client fails with `remote did not send all necessary objects`.
///   So no pruning is applied and the full history from `wants` is sent.
///   (The tree deltas stay valid: a shallow client does own the full trees of
///   the commits it holds, so diffing against them is safe.)
pub fn pack_for_wants(
    repo_path: &Path,
    wants: &[String],
    haves: &[String],
    shallow_boundaries: &[String],
) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    pack_for_wants_into(repo_path, wants, haves, shallow_boundaries, &mut out)?;
    Ok(out)
}

/// [`pack_for_wants`] writing into any [`std::io::Write`] (T38).
///
/// This is the streaming entry point: the pack never exists in one buffer, so a
/// clone's peak memory does not scale with the repository. Errors raised here
/// (unresolvable want, unreadable object) can surface after the caller has
/// already started writing bytes, because that is the whole point — see
/// `protocol::upload_pack` for how the HTTP layer handles the resulting
/// truncated response.
pub fn pack_for_wants_into<W: std::io::Write>(
    repo_path: &Path,
    wants: &[String],
    haves: &[String],
    shallow_boundaries: &[String],
    out: W,
) -> anyhow::Result<W> {
    pack_for_wants_opts_into(repo_path, wants, haves, shallow_boundaries, false, out)
}

/// [`pack_for_wants`] with an explicit `shallow_mode` flag; see that function
/// for the meaning of each parameter.
pub fn pack_for_wants_opts(
    repo_path: &Path,
    wants: &[String],
    haves: &[String],
    shallow_boundaries: &[String],
    shallow_mode: bool,
) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    pack_for_wants_opts_into(
        repo_path,
        wants,
        haves,
        shallow_boundaries,
        shallow_mode,
        &mut out,
    )?;
    Ok(out)
}

/// [`pack_for_wants_opts`] writing into any [`std::io::Write`].
pub fn pack_for_wants_opts_into<W: std::io::Write>(
    repo_path: &Path,
    wants: &[String],
    haves: &[String],
    shallow_boundaries: &[String],
    shallow_mode: bool,
    out: W,
) -> anyhow::Result<W> {
    pack_for_wants_filtered_into(
        repo_path,
        wants,
        haves,
        shallow_boundaries,
        shallow_mode,
        None,
        out,
    )
}

/// [`pack_for_wants_opts`] with a partial-clone `filter`.
///
/// A `want` may name a blob or tree directly: that is how a partial clone
/// lazily fetches what it left out, and such a want is packed as-is rather
/// than walked as history. A blob stays exactly that one object; a tree (and an
/// annotated tag) is expanded in full, because the walk says nothing about
/// what the client already holds for it.
///
/// The filter runs after the object-level delta is computed, never before: the
/// delta says "these objects changed", the filter says "the client only wants
/// some kinds", and the second can only narrow the first.
pub fn pack_for_wants_filtered(
    repo_path: &Path,
    wants: &[String],
    haves: &[String],
    shallow_boundaries: &[String],
    shallow_mode: bool,
    filter: Option<ObjectFilter>,
) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    pack_for_wants_filtered_into(
        repo_path,
        wants,
        haves,
        shallow_boundaries,
        shallow_mode,
        filter,
        &mut out,
    )?;
    Ok(out)
}

/// [`pack_for_wants_filtered`] writing into any [`std::io::Write`] (T38).
pub fn pack_for_wants_filtered_into<W: std::io::Write>(
    repo_path: &Path,
    wants: &[String],
    haves: &[String],
    shallow_boundaries: &[String],
    shallow_mode: bool,
    filter: Option<ObjectFilter>,
    out: W,
) -> anyhow::Result<W> {
    let repo = open_repo(repo_path)?;
    let peel_to_commit = |spec: &str| -> anyhow::Result<gix::hash::ObjectId> {
        let id = repo
            .rev_parse_single(spec)
            .with_context(|| format!("failed to resolve '{spec}'"))?
            .detach();
        let commit = repo
            .find_object(id)
            .ok()
            .and_then(|object| object.peel_to_commit().ok())
            .map(|commit| commit.id().detach())
            .with_context(|| format!("'{spec}' is not a commit"))?;
        Ok(commit)
    };

    let mut starts = Vec::with_capacity(wants.len());
    // Inputs whose contents the walk does not vouch for: the client may not
    // have them, so they keep the full expansion (see
    // `PackObjectExpansion::Incremental`).
    let mut anchored_inputs = Vec::new();
    // A blob named by a want is the whole request; it expands to itself.
    let mut plain_inputs = Vec::new();
    let mut requested = HashSet::new();
    for want in wants {
        let id = repo
            .rev_parse_single(want.as_str())
            .with_context(|| format!("failed to resolve want '{want}'"))?
            .detach();
        match repo.find_object(id)?.kind {
            gix::object::Kind::Tag => anchored_inputs.push(id),
            gix::object::Kind::Tree => {
                anchored_inputs.push(id);
                requested.insert(id);
                continue;
            }
            gix::object::Kind::Blob => {
                plain_inputs.push(id);
                requested.insert(id);
                continue;
            }
            gix::object::Kind::Commit => {}
        }
        starts.push(peel_to_commit(want)?);
    }

    let peel_list = |specs: &[String]| -> anyhow::Result<Vec<gix::hash::ObjectId>> {
        specs.iter().map(|spec| peel_to_commit(spec)).collect()
    };
    let hidden = if !shallow_boundaries.is_empty() {
        peel_list(shallow_boundaries)?
    } else if shallow_mode {
        // Deepening with an empty boundary set == full unshallow; see the doc
        // comment. Pruning by `haves` would drop the history being requested.
        Vec::new()
    } else {
        peel_list(haves)?
    };

    let mut inputs: Vec<gix::hash::ObjectId> = if starts.is_empty() {
        Vec::new()
    } else {
        let mut walk = repo.rev_walk(starts.iter().copied());
        if !hidden.is_empty() {
            walk = walk.with_hidden(hidden);
        }
        walk.all()
            .map_err(|error| anyhow::anyhow!("failed to walk want history: {error}"))?
            .filter_map(|item| item.ok().map(|info| info.id))
            .collect()
    };
    if !shallow_boundaries.is_empty() {
        // Shallow clients own the boundary commits but not their trees —
        // TreeContents expansion of the boundary commit supplies exactly that.
        for boundary in shallow_boundaries {
            inputs.push(peel_to_commit(boundary)?);
        }
    }
    inputs.extend(anchored_inputs.iter().copied());
    inputs.extend(plain_inputs);
    // Only the commits the client asked for are tips. Everything else in
    // `inputs` came from walking their history, and `object:type` filters drop
    // those (git keeps exactly the wanted commit plus the objects of its type).
    let tips: HashSet<gix::hash::ObjectId> = starts.into_iter().collect();
    // A shallow client owns the boundary commits but not their trees, and its
    // `have` lines do not bound what it holds, so the tree-diff path cannot
    // reason about it. Keep the previous whole-tree expansion for that mode.
    let expansion = if shallow_boundaries.is_empty() {
        PackObjectExpansion::Incremental {
            conservative: &anchored_inputs,
        }
    } else {
        PackObjectExpansion::TreeContents
    };
    generate_pack_with(&repo, inputs, filter, &requested, &tips, expansion, out)
}

/// gix-native replacement for `git index-pack --fix-thin --stdin`: ingests a
/// pack byte stream into the repository object database, resolving thin-pack
/// deltas against objects already present, and writes pack + index into
/// `objects/pack`. Any `.keep` file left behind is removed so the pack
/// participates in future repacks.
pub fn index_pack_bytes(repo_path: &Path, pack: &[u8]) -> anyhow::Result<()> {
    use gix::odb::pack::Bundle;
    use gix::progress::Discard;

    let repo = open_repo(repo_path)?;
    let pack_dir = repo.objects.store().path().join("pack");
    std::fs::create_dir_all(&pack_dir)
        .with_context(|| format!("failed to ensure pack dir: {}", pack_dir.display()))?;

    let mut reader = std::io::Cursor::new(pack);
    let should_interrupt = std::sync::atomic::AtomicBool::new(false);
    let outcome = Bundle::write_to_directory(
        &mut reader,
        Some(&pack_dir),
        &mut Discard,
        &should_interrupt,
        Some(repo.objects.clone()),
        repo.object_hash(),
        gix::odb::pack::bundle::write::Options::default(),
    )
    .map_err(|error| anyhow::anyhow!("failed to index pack: {error}"))?;
    if let Some(keep) = outcome.keep_path {
        let _ = std::fs::remove_file(keep);
    }
    Ok(())
}

/// gix-native replacement for `git fetch <source-path> <tip>` between two
/// local bare repositories: copies every object reachable from `tip` (a
/// revspec in the source repo) that is not already reachable in the target
/// repo, and returns the hex SHA of `tip`.
///
/// Pruning happens at commit level (`rev_walk` with the target's refs as
/// hidden tips) plus per-commit tree deltas
/// (`TreeAdditionsComparedToAncestor`), so shared history is not re-copied.
pub fn copy_objects_from_source(
    source_repo_path: &Path,
    tip: &str,
    target_repo_path: &Path,
) -> anyhow::Result<String> {
    use gix::progress::Discard;

    let src = open_repo(source_repo_path)?;
    let dst = open_repo(target_repo_path)?;
    let tip_commit = src
        .rev_parse_single(tip)
        .with_context(|| format!("failed to resolve tip '{tip}' in source repository"))?
        .object()
        .ok()
        .and_then(|object| object.peel_to_commit().ok())
        .map(|commit| commit.id().detach())
        .with_context(|| format!("tip '{tip}' is not a commit"))?;

    // Commits already reachable in the target repository prune the walk.
    let platform = dst
        .references()
        .map_err(|error| anyhow::anyhow!("failed to list target refs: {error}"))?;
    let refs = platform
        .all()
        .map_err(|error| anyhow::anyhow!("failed to iterate target refs: {error}"))?;
    let dst_tips: Vec<gix::hash::ObjectId> = refs
        .filter_map(|reference| {
            reference.ok().and_then(|reference| {
                let target = reference.target();
                let commit_id = target
                    .try_id()
                    .and_then(|id| dst.find_object(gix::hash::ObjectId::from(id)).ok())
                    .and_then(|object| object.peel_to_commit().ok())
                    .map(|commit| commit.id().detach());
                commit_id
            })
        })
        .collect();

    let mut walk = src.rev_walk([tip_commit]);
    if !dst_tips.is_empty() {
        // Hidden tips missing from the source (commits the target has but
        // the source lost, e.g. force-push) cannot be reached from `tip`
        // anyway; skip them instead of failing the walk.
        let hidden: Vec<gix::hash::ObjectId> = dst_tips
            .into_iter()
            .filter(|id| src.find_object(*id).is_ok())
            .collect();
        if !hidden.is_empty() {
            walk = walk.with_hidden(hidden);
        }
    }
    let new_commits: Vec<gix::hash::ObjectId> = walk
        .all()
        .map_err(|error| anyhow::anyhow!("failed to walk source history: {error}"))?
        .filter_map(|item| item.ok().map(|info| info.id))
        .collect();
    if new_commits.is_empty() {
        return Ok(tip_commit.to_string());
    }

    let should_interrupt = std::sync::atomic::AtomicBool::new(false);
    // Same error-type narrowing as `generate_pack`: gix-pack 0.77 wants
    // `gix::Error` in the iterator item.
    let input: Box<dyn Iterator<Item = Result<gix::hash::ObjectId, gix::Error>> + Send> =
        Box::new(new_commits.into_iter().map(Ok));
    // Same `location_by_oid` assertion as in `generate_pack`: the handle used
    // for `count::objects` must have pack unloading prevented. This path is
    // exercised by fork / cross-repo pull-request object copying.
    let mut src_db = src.objects.clone().into_inner();
    src_db.prevent_pack_unload();
    let (counts, _outcome) = gix::odb::pack::data::output::count::objects(
        src_db,
        input,
        &Discard,
        &should_interrupt,
        gix::odb::pack::data::output::count::objects::Options {
            thread_limit: None,
            chunk_size: 10,
            input_object_expansion:
                gix::odb::pack::data::output::count::objects::ObjectExpansion::TreeAdditionsComparedToAncestor,
        },
    )
    .map_err(|error| anyhow::anyhow!("failed to expand source objects: {error}"))?;

    for count in counts {
        let object = src.find_object(count.id).with_context(|| {
            format!("failed to read object {} from source repository", count.id)
        })?;
        // Re-writing an object that already exists is a no-op on all
        // platforms (persist succeeds or the existing file is kept).
        use gix::prelude::Write as _;
        dst.objects
            .write_buf_with_known_id(object.kind, &object.data, count.id)
            .map_err(|error| {
                anyhow::anyhow!(
                    "failed to copy object {} into target repository: {error}",
                    count.id
                )
            })?;
    }
    Ok(tip_commit.to_string())
}

/// A single path-level edit applied to the tip tree of a branch, replacing
/// the previous `clone` → `add`/`rm` → `commit` → `push` CLI chains.
#[derive(Debug, Clone)]
pub enum TreeEdit {
    /// Create or replace a file. When `expected_blob_sha` is given the
    /// current blob must match (optimistic concurrency).
    SetFile {
        path: String,
        content: Vec<u8>,
        expected_blob_sha: Option<String>,
    },
    /// Remove an existing file.
    RemoveFile { path: String },
    /// Move a file (`git mv`), keeping its content and mode. The source may be
    /// any existing entry in the tree; the destination must not exist.
    MoveFile { from: String, to: String },
}

impl TreeEdit {
    /// The paths this edit writes to.
    pub fn written_paths(&self) -> impl Iterator<Item = &str> {
        let (first, second) = match self {
            TreeEdit::SetFile { path, .. } | TreeEdit::RemoveFile { path } => {
                (Some(path.as_str()), None)
            }
            TreeEdit::MoveFile { from, to } => (Some(from.as_str()), Some(to.as_str())),
        };
        first.into_iter().chain(second)
    }

    /// Reject a batch whose edits would land on the same path twice, or would
    /// read a path another edit writes.
    ///
    /// A single commit cannot express "remove a.txt then set a.txt" — the tree
    /// only holds the end state — so a batch that overlaps itself is refused
    /// rather than applied in an order the caller did not ask for.
    pub fn validate_batch(edits: &[TreeEdit]) -> anyhow::Result<()> {
        use std::collections::HashMap;

        // Destinations: each may be claimed once.
        let mut destination: HashMap<&str, usize> = HashMap::new();
        for (index, edit) in edits.iter().enumerate() {
            let target = match edit {
                TreeEdit::SetFile { path, .. } => path.as_str(),
                TreeEdit::RemoveFile { path } => path.as_str(),
                TreeEdit::MoveFile { to, .. } => to.as_str(),
            };
            if let Some(previous) = destination.insert(target, index) {
                bail!(
                    "edits #{} and #{} both write to '{target}'",
                    previous + 1,
                    index + 1
                );
            }
        }
        // Sources: a path cannot be written and read in the same commit.
        for (index, edit) in edits.iter().enumerate() {
            let TreeEdit::MoveFile { from, .. } = edit else {
                continue;
            };
            if destination
                .get(from.as_str())
                .is_some_and(|at| *at != index)
            {
                bail!(
                    "edit #{} moves '{from}', which the same batch writes to",
                    index + 1
                );
            }
        }
        Ok(())
    }
}

/// Outcome of [`commit_tree_edits`].
#[derive(Debug)]
pub enum CommitTreeOutcome {
    /// A new commit was written and the branch ref advanced; carries the SHA.
    Committed(String),
    /// The branch ref is no longer at the expected tip (concurrent advance);
    /// carries the actual tip when it could be resolved.
    TipAdvanced { actual: Option<String> },
}

/// Look up a path in `tip_tree` (`None` for a branch with no commits yet).
fn lookup_in_tree(
    tip_tree: &Option<gix::Tree<'_>>,
    path: &str,
    tip_display: &str,
) -> anyhow::Result<Option<gix::ObjectId>> {
    let Some(tree) = tip_tree else {
        return Ok(None);
    };
    Ok(tree
        .lookup_entry_by_path(path)
        .with_context(|| format!("failed to look up '{path}' in tree of {tip_display}"))?
        .map(|entry| entry.id().detach()))
}

/// Check every edit against the tip tree, writing no objects: a missing file to
/// update or remove, a file that already exists at a create destination, a
/// stale `expected_blob_sha`, an unreadable move source, a destination that is
/// already taken, a symlink in the way.
///
/// [`commit_tree_edits`] runs this before it writes anything, and
/// [`plan_tree_edits`] exposes it on its own so a dry run can report without
/// touching the object database.
pub fn validate_tree_edits(
    repo_path: &Path,
    branch: &str,
    expected_tip: Option<&str>,
    edits: &[TreeEdit],
    create_branch_if_missing: bool,
) -> anyhow::Result<()> {
    let repo = open_repo(repo_path)?;
    TreeEdit::validate_batch(edits)?;
    let tip = resolve_tip(&repo, branch, expected_tip, create_branch_if_missing)?;
    let tip_tree = find_tip_tree(&repo, tip)?;
    let tip_display = display_tip(tip);
    for (index, edit) in edits.iter().enumerate() {
        check_edit(&repo, &tip_tree, &tip_display, edit)
            .with_context(|| format!("edit #{}", index + 1))?;
    }
    Ok(())
}

/// The result of [`plan_tree_edits`]: the tree the edits would produce and the
/// commit it would sit on. Nothing has been written.
#[derive(Debug, Clone)]
pub struct TreeEditPlan {
    /// Tree id the batch would commit.
    pub tree: String,
    /// Tip the commit would have as a parent; `None` for the first commit.
    pub parent: Option<String>,
}

/// Build the tree a batch of edits would produce, without writing the commit or
/// moving any ref. The edited tree object itself has to be written (there is no
/// in-memory tree type to hand back), but a dry run's tree is unreferenced and
/// is collected by the next `git gc`.
pub fn plan_tree_edits(
    repo_path: &Path,
    branch: &str,
    expected_tip: Option<&str>,
    edits: &[TreeEdit],
    create_branch_if_missing: bool,
) -> anyhow::Result<TreeEditPlan> {
    let repo = open_repo(repo_path)?;
    TreeEdit::validate_batch(edits)?;
    let tip = resolve_tip(&repo, branch, expected_tip, create_branch_if_missing)?;
    let tip_tree = find_tip_tree(&repo, tip)?;
    let tip_display = display_tip(tip);
    let new_tree = edit_tree(&repo, &tip_tree, &tip_display, edits)?;
    Ok(TreeEditPlan {
        tree: new_tree.to_string(),
        parent: tip.map(|tip| tip.to_string()),
    })
}

/// The current commit `branch` points at, or `None` when the branch does not
/// exist. `expected_tip`, when given, must match — otherwise the branch moved
/// and the caller's read is stale.
///
/// Comparison is on parsed ids, so hex case differences cannot spuriously
/// report an advance; an unparseable expected tip defers to the ref-transaction
/// guard in [`commit_tree_edits`].
fn resolve_tip(
    repo: &gix::Repository,
    branch: &str,
    expected_tip: Option<&str>,
    create_branch_if_missing: bool,
) -> anyhow::Result<Option<gix::hash::ObjectId>> {
    let tip = match repo.rev_parse_single(format!("refs/heads/{branch}").as_str()) {
        Ok(id) => Some(id.detach()),
        Err(_) => None,
    };
    match (tip, expected_tip) {
        (Some(actual), Some(expected))
            if actual != gix::hash::ObjectId::from_hex(expected.as_bytes()).unwrap_or(actual) =>
        {
            // Reported by the caller as `TipAdvanced`; see `commit_tree_edits`.
            bail!("branch '{branch}' is at {actual}, not at the expected {expected}");
        }
        // Fresh branch on an empty repository: commit with no parent and
        // create the ref (guarded by MustNotExist).
        (None, None) if create_branch_if_missing => {}
        (None, _) => bail!("branch '{branch}' not found"),
        _ => {}
    }
    Ok(tip)
}

/// Read the tree of a branch tip, if there is one.
fn find_tip_tree<'repo>(
    repo: &'repo gix::Repository,
    tip: Option<gix::hash::ObjectId>,
) -> anyhow::Result<Option<gix::Tree<'repo>>> {
    let Some(tip) = tip else {
        return Ok(None);
    };
    Ok(Some(repo.find_object(tip)?.peel_to_tree().with_context(
        || format!("failed to read tree of branch tip {tip}"),
    )?))
}

fn display_tip(tip: Option<gix::hash::ObjectId>) -> String {
    tip.map(|tip| tip.to_string())
        .unwrap_or_else(|| "<new branch>".to_string())
}

/// Verify one edit against the tip tree without writing objects.
fn check_edit(
    repo: &gix::Repository,
    tip_tree: &Option<gix::Tree<'_>>,
    tip_display: &str,
    edit: &TreeEdit,
) -> anyhow::Result<()> {
    match edit {
        TreeEdit::SetFile {
            path,
            expected_blob_sha,
            ..
        } => {
            let existing = lookup_in_tree(tip_tree, path, tip_display)?;
            match (existing, expected_blob_sha) {
                (None, Some(_)) => bail!("file {path} is missing at HEAD"),
                (Some(oid), Some(expected)) => {
                    let actual = oid.to_string();
                    if actual != *expected {
                        bail!("file SHA mismatch for {path}: expected {expected}, got {actual}");
                    }
                }
                // (None, None): plain create, nothing to verify.
                // (Some, None): the caller replaces the file wholesale.
                _ => {}
            }
            // A symlink is stored as a blob holding its target; writing file
            // content over it would silently turn the link into a plain file.
            if let Some(tree) = tip_tree {
                if let Some(entry) = tree.lookup_entry_by_path(path)? {
                    if entry.mode().is_link() {
                        bail!("refusing to update symlink path: {path}");
                    }
                }
            }
            Ok(())
        }
        TreeEdit::RemoveFile { path } => {
            if lookup_in_tree(tip_tree, path, tip_display)?.is_none() {
                bail!("file {path} does not exist at HEAD");
            }
            Ok(())
        }
        TreeEdit::MoveFile { from, to } => {
            let Some(source) = lookup_in_tree(tip_tree, from, tip_display)? else {
                bail!("cannot move '{from}': it does not exist at HEAD");
            };
            if lookup_in_tree(tip_tree, to, tip_display)?.is_some() {
                bail!("cannot move '{from}' to '{to}': the destination already exists");
            }
            // Fail on a source that cannot be read into the destination tree
            // (e.g. a submodule, which has no blob) before writing anything.
            repo.find_object(source)
                .with_context(|| format!("failed to read object moved from '{from}'"))?;
            Ok(())
        }
    }
}

/// Apply the edits to the tip tree and write the resulting tree object.
fn edit_tree(
    repo: &gix::Repository,
    tip_tree: &Option<gix::Tree<'_>>,
    tip_display: &str,
    edits: &[TreeEdit],
) -> anyhow::Result<gix::hash::ObjectId> {
    use gix::objs::tree::EntryKind;

    let base_tree_id = match tip_tree {
        Some(tree) => tree.id().detach(),
        None => gix::hash::ObjectId::empty_tree(repo.object_hash()),
    };
    let mut editor = repo.edit_tree(base_tree_id)?;
    for edit in edits {
        match edit {
            TreeEdit::SetFile { path, content, .. } => {
                let blob = repo.write_blob(content.as_slice())?;
                editor
                    .upsert(path.as_str(), EntryKind::Blob, blob.detach())
                    .with_context(|| format!("failed to stage '{path}'"))?;
            }
            TreeEdit::RemoveFile { path } => {
                editor
                    .remove(path.as_str())
                    .with_context(|| format!("failed to remove '{path}'"))?;
            }
            TreeEdit::MoveFile { from, to } => {
                let moved = move_entry(tip_tree, tip_display, from)
                    .with_context(|| format!("failed to move '{from}' to '{to}'"))?;
                editor
                    .upsert(to.as_str(), moved.mode, moved.oid)
                    .with_context(|| format!("failed to stage '{to}'"))?;
                editor
                    .remove(from.as_str())
                    .with_context(|| format!("failed to remove '{from}'"))?;
            }
        }
    }
    editor
        .write()
        .map(|id| id.detach())
        .map_err(|error| anyhow::anyhow!("failed to write edited tree: {error}"))
}

/// A tree entry carried over by a move.
struct MovedEntry {
    mode: gix::objs::tree::EntryKind,
    oid: gix::hash::ObjectId,
}

/// The entry a move carries over: the id and git mode of `from`.
///
/// Read from the tip tree, so a move preserves the exact object (content and
/// mode, including an executable bit) without re-hashing it. `git mv` never
/// carries a move of a file the same batch created, which
/// [`TreeEdit::validate_batch`] enforces, so the tip tree is the only place the
/// source can come from.
fn move_entry(
    tip_tree: &Option<gix::Tree<'_>>,
    tip_display: &str,
    from: &str,
) -> anyhow::Result<MovedEntry> {
    let Some(tree) = tip_tree else {
        bail!("cannot move '{from}': the branch has no commits");
    };
    let entry = tree
        .lookup_entry_by_path(from)
        .with_context(|| format!("failed to look up '{from}' in tree of {tip_display}"))?
        .ok_or_else(|| anyhow::anyhow!("cannot move '{from}': it does not exist at HEAD"))?;
    Ok(MovedEntry {
        mode: entry.mode().kind(),
        oid: entry.id().detach(),
    })
}

/// Commit direct tree edits onto a bare repository branch — the pure-gix
/// replacement for the clone/add/commit/push file-editing chains.
///
/// The branch ref is updated with an expected-value guard: when it moved
/// between the caller's read and this commit, [`CommitTreeOutcome::TipAdvanced`]
/// is returned and nothing is written. `expected_tip == None` skips that check
/// (used together with `create_branch_if_missing` for first commits on empty
/// repositories, where the ref is guarded by `MustNotExist` instead).
#[allow(clippy::too_many_arguments)]
pub fn commit_tree_edits(
    repo_path: &Path,
    branch: &str,
    expected_tip: Option<&str>,
    edits: &[TreeEdit],
    message: &str,
    author_name: &str,
    author_email: &str,
    create_branch_if_missing: bool,
) -> anyhow::Result<CommitTreeOutcome> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

    let repo = open_repo(repo_path)?;
    let branch_ref: gix::refs::FullName = format!("refs/heads/{branch}")
        .try_into()
        .map_err(|error| anyhow::anyhow!("invalid branch ref: {error}"))?;
    TreeEdit::validate_batch(edits)?;
    let tip = match resolve_tip(&repo, branch, expected_tip, create_branch_if_missing) {
        Ok(tip) => tip,
        // The branch moved between the caller's read and this call: report it as
        // an advance (with the tip it is at now) rather than as a plain failure,
        // so the caller can answer 409 and the client can retry.
        Err(error) => {
            let current = repo
                .rev_parse_single(format!("refs/heads/{branch}").as_str())
                .ok()
                .map(|id| id.detach().to_string());
            if expected_tip.is_some() {
                return Ok(CommitTreeOutcome::TipAdvanced { actual: current });
            }
            return Err(error);
        }
    };

    let tip_tree = find_tip_tree(&repo, tip)?;
    let tip_display = display_tip(tip);
    // Every edit is checked against the tip tree before the first object is
    // written, so a batch that fails at edit N leaves no blobs behind.
    for (index, edit) in edits.iter().enumerate() {
        check_edit(&repo, &tip_tree, &tip_display, edit)
            .with_context(|| format!("edit #{}", index + 1))?;
    }
    let new_tree = edit_tree(&repo, &tip_tree, &tip_display, edits)?;

    let now = gix::date::Time::now_utc();
    let stamp = format!("{} +0000", now.seconds);
    let signature = gix::actor::SignatureRef {
        name: author_name.as_bytes().into(),
        email: author_email.as_bytes().into(),
        time: stamp.as_str(),
    };
    let parents: Vec<gix::hash::ObjectId> = tip.into_iter().collect();
    let commit = repo
        .new_commit_as(signature, signature, message, new_tree, parents)
        .map_err(|error| anyhow::anyhow!("failed to create commit: {error}"))?;
    let new_sha = commit.id().detach();

    let expected = match tip {
        Some(tip) => PreviousValue::ExistingMustMatch(gix::refs::Target::Object(tip)),
        None => PreviousValue::MustNotExist,
    };
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
            expected,
            new: gix::refs::Target::Object(new_sha),
        },
        name: branch_ref,
        deref: false,
    })
    .map_err(|error| anyhow::anyhow!("branch ref update rejected: {error}"))?;
    Ok(CommitTreeOutcome::Committed(new_sha.to_string()))
}

/// Same as [`verify_commit_with_repo`] but returns the full verification
/// outcome so callers can surface signer identity and failure reasons.
/// `Ok(None)` means the commit carries no signature at all.
pub fn verify_commit_details_with_repo(
    repo: &gix::Repository,
    sha: &str,
) -> anyhow::Result<Option<gix::commit::verify::Outcome>> {
    let commit = repo
        .rev_parse_single(sha)
        .with_context(|| format!("failed to resolve commit '{sha}'"))?
        .object()
        .with_context(|| format!("failed to read object for commit '{sha}'"))?
        .peel_to_commit()
        .with_context(|| format!("'{sha}' is not a commit"))?;
    commit
        .verify_signature()
        .map_err(|error| anyhow::anyhow!("signature verification failed for commit {sha}: {error}"))
}

#[cfg(test)]
mod rebase_tests {
    //! Characterization tests for [`rebase_merge`]. These pin the semantics
    //! of the self-built rebase so a future swap to a native gix rebase API
    //! can be validated against the exact same expectations.

    use super::*;
    use crate::cli_gateway::GitCommandGateway;

    fn run_git(git: &GitCommandGateway, args: &[&str], cwd: &Path) {
        git.run(args, Some(cwd))
            .expect("git runs")
            .ensure_success()
            .expect("git succeeds");
    }

    fn git_out(git: &GitCommandGateway, args: &[&str], cwd: &Path) -> String {
        git.run(args, Some(cwd))
            .expect("git runs")
            .stdout_str()
            .trim()
            .to_string()
    }

    fn init_repo(dir: &Path) -> GitCommandGateway {
        std::fs::create_dir_all(dir).expect("create repo dir");
        let git = GitCommandGateway::new().expect("git CLI available");
        run_git(&git, &["init", "-b", "main"], dir);
        run_git(&git, &["config", "user.email", "tester@example.com"], dir);
        run_git(&git, &["config", "user.name", "Tester"], dir);
        git
    }

    fn commit(git: &GitCommandGateway, dir: &Path, file: &str, content: &str, message: &str) {
        std::fs::write(dir.join(file), content).expect("write file");
        run_git(git, &["add", "-A"], dir);
        run_git(git, &["commit", "-m", message], dir);
    }

    #[test]
    fn rebase_replays_linear_commits_preserving_authors() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        run_git(&git, &["checkout", "-b", "feature"], dir);
        commit(&git, dir, "b.txt", "b\n", "b");
        commit(&git, dir, "c.txt", "c\n", "c");
        run_git(&git, &["checkout", "main"], dir);
        commit(&git, dir, "d.txt", "d\n", "d");
        let main_before = git_out(&git, &["rev-parse", "refs/heads/main"], dir);
        let feature_head = git_out(&git, &["rev-parse", "refs/heads/feature"], dir);

        let outcome = rebase_merge(dir, "main", "feature").expect("rebase runs");
        let RebaseOutcome::Rebased(new_base) = outcome else {
            panic!("expected Rebased, got {outcome:?}");
        };

        // The base moved to a fresh chain; the head ref stays untouched.
        assert_ne!(new_base, main_before);
        assert_ne!(new_base, feature_head);
        assert_eq!(
            git_out(&git, &["rev-parse", "refs/heads/main"], dir),
            new_base
        );
        assert_eq!(
            git_out(&git, &["rev-parse", "refs/heads/feature"], dir),
            feature_head
        );

        // Final tree merges both sides.
        for (file, content) in [
            ("a.txt", "one\n"),
            ("b.txt", "b\n"),
            ("c.txt", "c\n"),
            ("d.txt", "d\n"),
        ] {
            assert_eq!(
                git_out(&git, &["show", &format!("refs/heads/main:{file}")], dir),
                content.trim_end()
            );
        }
        // Newest two commits on main are the replayed b and c.
        assert_eq!(git_out(&git, &["log", "--format=%s", "-2"], dir), "c\nb");
        // Authors preserved, committer is IronForge.
        assert_eq!(
            git_out(&git, &["log", "--format=%ae", "-2"], dir),
            "tester@example.com\ntester@example.com"
        );
        assert_eq!(
            git_out(&git, &["log", "--format=%ce", "-2"], dir),
            "noreply@ironforge.local\nnoreply@ironforge.local"
        );
    }

    #[test]
    fn rebase_skips_already_applied_commits() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        run_git(&git, &["checkout", "-b", "feature"], dir);
        commit(&git, dir, "x.txt", "x\n", "x");
        let x_sha = git_out(&git, &["rev-parse", "refs/heads/feature"], dir);
        run_git(&git, &["checkout", "main"], dir);
        run_git(&git, &["cherry-pick", &x_sha], dir);
        let main_before = git_out(&git, &["rev-parse", "refs/heads/main"], dir);

        let outcome = rebase_merge(dir, "main", "feature").expect("rebase runs");
        let RebaseOutcome::Rebased(new_base) = outcome else {
            panic!("expected Rebased, got {outcome:?}");
        };

        // The replayed commit is empty, so the base does not move.
        assert_eq!(new_base, main_before);
        assert_eq!(
            git_out(&git, &["rev-parse", "refs/heads/main"], dir),
            main_before
        );
    }

    #[test]
    fn rebase_drops_merge_commits_and_replays_side_branch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        run_git(&git, &["checkout", "-b", "feature"], dir);
        commit(&git, dir, "b.txt", "b\n", "b");
        run_git(&git, &["checkout", "-b", "side"], dir);
        commit(&git, dir, "s.txt", "s\n", "s");
        run_git(&git, &["checkout", "feature"], dir);
        run_git(&git, &["merge", "--no-ff", "-m", "merge side", "side"], dir);
        run_git(&git, &["checkout", "main"], dir);
        commit(&git, dir, "d.txt", "d\n", "d");

        let outcome = rebase_merge(dir, "main", "feature").expect("rebase runs");
        let RebaseOutcome::Rebased(new_base) = outcome else {
            panic!("expected Rebased, got {outcome:?}");
        };

        // Like `git rev-list --no-merges main..feature` + rebase: both b and
        // the side-branch commit s are replayed, the merge commit is dropped.
        assert_eq!(git_out(&git, &["show", "refs/heads/main:s.txt"], dir), "s");
        assert_eq!(git_out(&git, &["show", "refs/heads/main:b.txt"], dir), "b");
        assert_eq!(git_out(&git, &["show", "refs/heads/main:d.txt"], dir), "d");
        let subjects = git_out(&git, &["log", "--format=%s", "-3"], dir);
        // Newest first: s, b, then d (the base tip).
        assert_eq!(subjects, "s\nb\nd");
        assert_ne!(new_base, "");
    }

    #[test]
    fn rebase_conflict_leaves_base_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        run_git(&git, &["checkout", "-b", "feature"], dir);
        commit(&git, dir, "a.txt", "feature\n", "c");
        run_git(&git, &["checkout", "main"], dir);
        commit(&git, dir, "a.txt", "main\n", "d");
        let main_before = git_out(&git, &["rev-parse", "refs/heads/main"], dir);

        let outcome = rebase_merge(dir, "main", "feature").expect("rebase runs");
        let RebaseOutcome::Conflict(message) = outcome else {
            panic!("expected Conflict, got {outcome:?}");
        };
        assert!(message.contains("conflicts while rebasing onto main"));

        // Base ref untouched; no partial replay state is visible.
        assert_eq!(
            git_out(&git, &["rev-parse", "refs/heads/main"], dir),
            main_before
        );
    }

    #[test]
    fn rebase_fast_forwards_when_head_descends_from_base() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        run_git(&git, &["checkout", "-b", "feature"], dir);
        commit(&git, dir, "b.txt", "b\n", "b");
        let feature_head = git_out(&git, &["rev-parse", "refs/heads/feature"], dir);

        let outcome = rebase_merge(dir, "main", "feature").expect("rebase runs");
        let RebaseOutcome::Rebased(new_base) = outcome else {
            panic!("expected Rebased, got {outcome:?}");
        };

        // Head is a strict descendant: plain fast-forward, no rewriting.
        assert_eq!(new_base, feature_head);
        assert_eq!(
            git_out(&git, &["rev-parse", "refs/heads/main"], dir),
            feature_head
        );
        assert_eq!(git_out(&git, &["log", "--format=%s", "-1"], dir), "b");
    }

    /// Regression: `generate_pack` must call `prevent_pack_unload()` on the odb
    /// handle it hands to `count::objects`. Without it the gix worker thread
    /// panics with "BUG: handle must be configured to `prevent_pack_unload()`"
    /// and — because release builds set `panic = "abort"` — the whole server
    /// process dies, making `git clone` an unauthenticated remote DoS.
    #[test]
    fn generate_pack_succeeds_for_clone_and_incremental_fetch() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        commit(&git, dir, "b.txt", "two\n", "b");
        let head = git_out(&git, &["rev-parse", "refs/heads/main"], dir);

        // Clone path (`pack_universe` -> `generate_pack`, TreeContents).
        let pack = pack_universe(dir).expect("pack_universe must not panic");
        assert!(pack.len() > 12, "pack should contain a header plus objects");

        // Incremental-fetch path (`pack_for_wants` -> `generate_pack`).
        let pack = pack_for_wants(dir, std::slice::from_ref(&head), &[], &[])
            .expect("pack_for_wants must not panic");
        assert!(pack.len() > 12, "incremental pack should not be empty");

        // Fetch with everything already present still yields a valid pack.
        pack_for_wants(
            dir,
            std::slice::from_ref(&head),
            std::slice::from_ref(&head),
            &[],
        )
        .expect("up-to-date fetch must not panic");
    }

    fn pack_object_count(pack: &[u8]) -> u32 {
        // Pack header: "PACK", version (4 bytes), object count (4 bytes, BE).
        u32::from_be_bytes(pack[8..12].try_into().unwrap())
    }

    /// Flatten a parsed filter back to its components, for readable assertions.
    fn components(filter: &ObjectFilter) -> Vec<FilterComponent> {
        filter.components.clone()
    }

    fn parsed(spec: &str) -> Option<Vec<FilterComponent>> {
        ObjectFilter::parse(spec).map(|filter| components(&filter))
    }

    #[test]
    fn object_filter_parses_every_supported_spec() {
        assert_eq!(parsed("blob:none"), Some(vec![FilterComponent::BlobNone]));
        assert_eq!(parsed("tree:0"), Some(vec![FilterComponent::TreeNone]));
        assert_eq!(
            parsed("blob:limit=100"),
            Some(vec![FilterComponent::BlobLimit(100)])
        );
        assert_eq!(
            parsed("blob:limit=2k"),
            Some(vec![FilterComponent::BlobLimit(2048)])
        );
        assert_eq!(
            parsed("blob:limit=1M"),
            Some(vec![FilterComponent::BlobLimit(1 << 20)])
        );
        assert_eq!(
            parsed("blob:limit=1g"),
            Some(vec![FilterComponent::BlobLimit(1 << 30)])
        );

        // object:type=<type>, all four types git accepts.
        assert_eq!(
            parsed("object:type=blob"),
            Some(vec![FilterComponent::TypeBlob])
        );
        assert_eq!(
            parsed("object:type=tree"),
            Some(vec![FilterComponent::TypeTree])
        );
        assert_eq!(
            parsed("object:type=commit"),
            Some(vec![FilterComponent::TypeCommit])
        );
        assert_eq!(
            parsed("object:type=tag"),
            Some(vec![FilterComponent::TypeTag])
        );

        // combine: flattens into one ANDed component list.
        assert_eq!(
            parsed("combine:blob:none+tree:0"),
            Some(vec![FilterComponent::BlobNone, FilterComponent::TreeNone])
        );
        assert_eq!(
            parsed("combine:object:type=tree+blob:limit=1k"),
            Some(vec![
                FilterComponent::TypeTree,
                FilterComponent::BlobLimit(1024)
            ])
        );
        // Nested combine: is accepted too.
        assert_eq!(
            parsed("combine:combine:blob:none+tree:0"),
            Some(vec![FilterComponent::BlobNone, FilterComponent::TreeNone])
        );
        // Empty components mean "no constraint" and are dropped, like git.
        assert_eq!(
            parsed("combine:blob:none+"),
            Some(vec![FilterComponent::BlobNone])
        );
        assert_eq!(
            parsed("combine:+blob:none"),
            Some(vec![FilterComponent::BlobNone])
        );
    }

    #[test]
    fn object_filter_falls_back_for_unimplemented_and_malformed_specs() {
        // Well-formed git filters we do not implement: parse returns None and
        // the caller sends a full pack. Protocol-correct, never an error.
        for spec in [
            "sparse:oid=abc",
            "tree:1",
            "tree:2",
            "combine:tree:1+blob:none",
        ] {
            assert_eq!(ObjectFilter::parse(spec), None, "{spec}");
        }
        // Malformed specs also yield None; the distinction only affects the log
        // message, and both fall back to a full pack.
        for spec in [
            "",
            "combine:",
            "blob:limit=",
            "blob:limit=x",
            "object:type=bogus",
        ] {
            assert_eq!(ObjectFilter::parse(spec), None, "{spec}");
        }
    }

    #[test]
    fn blob_filters_keep_commits_and_tags() {
        use gix::object::Kind;
        for component in [
            FilterComponent::BlobNone,
            FilterComponent::BlobLimit(0),
            FilterComponent::TreeNone,
        ] {
            // Commits and tags carry the history and reach the client refs, so
            // the blob/tree filters never drop them.
            assert!(component.keeps(Kind::Commit, 0, false), "{component:?}");
            assert!(component.keeps(Kind::Tag, 0, false), "{component:?}");
        }
    }

    #[test]
    fn object_type_filters_keep_their_type_and_tip_commits_only() {
        use gix::object::Kind;
        // Verified against git: object:type=blob over a 5-commit history ships
        // exactly 1 commit (the tip) plus every blob.
        assert!(FilterComponent::TypeBlob.keeps(Kind::Blob, 0, false));
        assert!(FilterComponent::TypeBlob.keeps(Kind::Commit, 0, true));
        assert!(!FilterComponent::TypeBlob.keeps(Kind::Commit, 0, false));
        assert!(!FilterComponent::TypeBlob.keeps(Kind::Tree, 0, false));

        assert!(FilterComponent::TypeTree.keeps(Kind::Tree, 0, false));
        assert!(FilterComponent::TypeTree.keeps(Kind::Commit, 0, true));
        assert!(!FilterComponent::TypeTree.keeps(Kind::Blob, 0, false));

        // object:type=commit keeps every commit, tip or not.
        assert!(FilterComponent::TypeCommit.keeps(Kind::Commit, 0, false));
        assert!(FilterComponent::TypeCommit.keeps(Kind::Commit, 0, true));
        assert!(!FilterComponent::TypeCommit.keeps(Kind::Tree, 0, false));

        // object:type=tag keeps only the tip commit.
        assert!(FilterComponent::TypeTag.keeps(Kind::Commit, 0, true));
        assert!(!FilterComponent::TypeTag.keeps(Kind::Commit, 0, false));
    }

    #[test]
    fn filtered_packs_leave_out_blobs_and_trees_but_keep_requested_objects() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        commit(&git, dir, "big.txt", &"x".repeat(5000), "b");
        let head = git_out(&git, &["rev-parse", "refs/heads/main"], dir);
        let wants = std::slice::from_ref(&head);
        let count = |spec: Option<&str>| {
            let filter = spec.map(|spec| ObjectFilter::parse(spec).expect("supported filter"));
            pack_object_count(
                &pack_for_wants_filtered(dir, wants, &[], &[], false, filter).unwrap(),
            )
        };

        // 2 commits + 2 trees (one per commit) + 2 distinct blobs (a.txt is
        // shared between the commits). These counts match what git itself
        // produces for the same spec (see the comment on FilterComponent).
        assert_eq!(count(None), 6);
        assert_eq!(count(Some("blob:none")), 4);
        assert_eq!(count(Some("tree:0")), 2);
        // Only the 5000-byte blob exceeds the limit.
        assert_eq!(count(Some("blob:limit=1000")), 5);
        assert_eq!(count(Some("blob:limit=10k")), 6);

        // object:type keeps its type plus the tip commit only: 1 commit + 2
        // blobs / 1 commit + 2 trees.
        assert_eq!(count(Some("object:type=blob")), 3);
        assert_eq!(count(Some("object:type=tree")), 3);
        // object:type=commit keeps both commits and nothing else.
        assert_eq!(count(Some("object:type=commit")), 2);

        // combine: is an intersection. tree:0 already leaves only commits, so
        // adding blob:none cannot widen it.
        assert_eq!(count(Some("combine:blob:none+tree:0")), 2);
        // Both components keep trees; neither keeps blobs.
        assert_eq!(count(Some("combine:object:type=tree+blob:none")), 3);
        // object:type=blob drops trees and blob:none drops blobs: tip commit only.
        assert_eq!(count(Some("combine:object:type=blob+blob:none")), 1);

        // A blob named directly is sent even though the filter would drop it.
        let blob = git_out(&git, &["rev-parse", "HEAD:big.txt"], dir);
        for spec in [
            "blob:none",
            "tree:0",
            "object:type=tree",
            "combine:blob:none+tree:0",
        ] {
            let filter = ObjectFilter::parse(spec);
            let lazy =
                pack_for_wants_filtered(dir, std::slice::from_ref(&blob), &[], &[], false, filter)
                    .unwrap();
            assert_eq!(pack_object_count(&lazy), 1, "lazy fetch under {spec}");
        }
    }

    /// Regression: `copy_objects_from_source` (fork / cross-repo PR object
    /// copying) builds its own odb handle for `count::objects`, so it needs the
    /// same `prevent_pack_unload()` treatment as `generate_pack`. This path had
    /// no test coverage at all, which is why it survived the first fix.
    #[test]
    fn copy_objects_from_source_succeeds_for_fork() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();

        let git = init_repo(&source);
        commit(&git, &source, "a.txt", "one\n", "a");
        commit(&git, &source, "b.txt", "two\n", "b");
        let tip = git_out(&git, &["rev-parse", "refs/heads/main"], &source);

        // Bare target, like a fork destination.
        run_git(&git, &["init", "--bare", "-b", "main"], &target);

        let copied =
            copy_objects_from_source(&source, &tip, &target).expect("object copy must not panic");
        assert_eq!(copied, tip);

        // The objects really landed in the target repository.
        assert_eq!(
            git_out(&git, &["cat-file", "-t", &tip], &target),
            "commit",
            "copied tip commit must be readable in the target"
        );
        assert_eq!(
            git_out(&git, &["show", &format!("{tip}:b.txt")], &target),
            "two"
        );
    }

    /// Regression: `git fetch --unshallow` must transfer the full history.
    ///
    /// For an unshallow the client sends `want == have == tip` plus
    /// `deepen 2147483647`, and the computed new boundary set is empty (the
    /// whole history is included, so no commit has an excluded parent).
    /// Treating an empty boundary set as "ordinary fetch" made `haves` prune
    /// the walk; with `want == have` the commit set degenerated to empty and
    /// the client failed with `remote did not send all necessary objects`.
    #[test]
    fn pack_for_wants_unshallow_sends_full_history() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let git = init_repo(dir);
        commit(&git, dir, "a.txt", "one\n", "a");
        commit(&git, dir, "b.txt", "two\n", "b");
        commit(&git, dir, "c.txt", "three\n", "c");
        let tip = git_out(&git, &["rev-parse", "refs/heads/main"], dir);

        // `shallow_mode = true` with no boundaries: the unshallow case.
        let pack = pack_for_wants_opts(
            dir,
            std::slice::from_ref(&tip),
            std::slice::from_ref(&tip),
            &[],
            true,
        )
        .expect("unshallow pack generation must succeed");

        // Every commit must be reachable in the produced pack. A pack that
        // omitted them would be far smaller than the full-history pack.
        let shallow_pack = pack_for_wants(
            dir,
            std::slice::from_ref(&tip),
            std::slice::from_ref(&tip),
            &[],
        )
        .expect("ordinary up-to-date fetch must not panic");
        assert!(
            pack.len() > shallow_pack.len(),
            "unshallow pack ({} bytes) must be larger than an empty up-to-date \
             pack ({} bytes), proving history was not pruned",
            pack.len(),
            shallow_pack.len()
        );

        // The pack must be consumable: index it into a bare clone and confirm
        // the root commit is present. `index-pack` writes the `.idx` next to
        // the pack, so both go into the target's `objects/pack/` directory.
        let target = temp.path().join("target.git");
        std::fs::create_dir_all(&target).unwrap();
        run_git(&git, &["init", "--bare", "-b", "main"], &target);
        let pack_dir = target.join("objects").join("pack");
        std::fs::create_dir_all(&pack_dir).unwrap();
        let pack_file = pack_dir.join("pack-under-test.pack");
        let idx_file = pack_dir.join("pack-under-test.idx");
        std::fs::write(&pack_file, &pack).unwrap();
        run_git(
            &git,
            &[
                "index-pack",
                "-o",
                idx_file.to_str().unwrap(),
                pack_file.to_str().unwrap(),
            ],
            &target,
        );
        let root = git_out(
            &git,
            &["rev-list", "--max-parents=0", "refs/heads/main"],
            dir,
        );
        assert_eq!(
            git_out(&git, &["cat-file", "-t", &root], &target),
            "commit",
            "the unshallow pack must contain the root commit"
        );
    }
}

#[cfg(test)]
mod tree_listing_tests {
    //! [`list_tree_files`] and [`read_blobs`]: the object database's content,
    //! listed without a checkout and without any filter.

    use super::*;
    use crate::cli_gateway::GitCommandGateway;

    fn run_git(git: &GitCommandGateway, args: &[&str], cwd: &Path) {
        git.run(args, Some(cwd))
            .expect("git runs")
            .ensure_success()
            .expect("git succeeds");
    }

    /// A repository with this tree committed: a file, an executable, a symlink,
    /// nested directories and a name that sorts differently in git's tree order
    /// than in plain byte order.
    fn seeded(dir: &Path) -> GitCommandGateway {
        let git = GitCommandGateway::new().expect("git CLI available");
        run_git(&git, &["init", "-b", "main"], dir);
        run_git(&git, &["config", "user.email", "tester@example.com"], dir);
        run_git(&git, &["config", "user.name", "Tester"], dir);
        run_git(&git, &["config", "core.autocrlf", "true"], dir);
        let write = |path: &str, content: &[u8]| {
            let full = dir.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        };
        write("skill/SKILL.md", b"---\r\nname: a\r\n---\r\n");
        write("skill/run.sh", b"#!/bin/sh\n");
        write("skill/a.b", b"dot");
        write("skill/a/inner.txt", b"inner");
        write("skill/deep/er/file.txt", b"deep");
        write("other/x.txt", b"x");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let run = dir.join("skill/run.sh");
            std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("SKILL.md", dir.join("skill/link")).unwrap();
        }
        run_git(&git, &["add", "-A"], dir);
        run_git(&git, &["commit", "-m", "seed"], dir);
        git
    }

    #[test]
    fn lists_recursively_sorted_by_path_with_kinds_and_sizes() {
        let temp = tempfile::tempdir().unwrap();
        seeded(temp.path());

        let listing = list_tree_files(temp.path(), "main", "skill", 100)
            .unwrap()
            .expect("the directory exists");
        assert!(!listing.truncated);
        let paths: Vec<&str> = listing.entries.iter().map(|e| e.path.as_str()).collect();
        // Plain byte order: "a.b" < "a/inner.txt" ('.' is 0x2e, '/' is 0x2f),
        // which is not git's own tree order.
        let mut expected = vec![
            "SKILL.md",
            "a.b",
            "a/inner.txt",
            "deep/er/file.txt",
            "run.sh",
        ];
        #[cfg(unix)]
        {
            expected.push("link");
            expected.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        }
        assert_eq!(paths, expected);

        let by_path = |p: &str| listing.entries.iter().find(|e| e.path == p).unwrap();
        // The blob is stored as committed, not as checked out: the CRLF file
        // was committed with line-ending conversion on, so its size is whatever
        // the object database holds. What matters is that size matches the blob.
        let md = by_path("SKILL.md");
        let blobs = read_blobs(temp.path(), std::slice::from_ref(&md.blob_sha)).unwrap();
        assert_eq!(blobs[0].len() as u64, md.size);
        assert_eq!(by_path("a.b").kind, TreeFileKind::File);
        #[cfg(unix)]
        {
            assert_eq!(by_path("run.sh").kind, TreeFileKind::Executable);
            assert_eq!(by_path("link").kind, TreeFileKind::Symlink);
        }
    }

    #[test]
    fn the_root_can_be_listed_and_a_missing_or_file_path_is_none() {
        let temp = tempfile::tempdir().unwrap();
        seeded(temp.path());

        let root = list_tree_files(temp.path(), "main", "", 100)
            .unwrap()
            .unwrap();
        assert!(root.entries.iter().any(|e| e.path == "other/x.txt"));
        assert!(root.entries.iter().any(|e| e.path == "skill/SKILL.md"));
        let dot = list_tree_files(temp.path(), "main", ".", 100)
            .unwrap()
            .unwrap();
        assert_eq!(dot, root);

        assert!(list_tree_files(temp.path(), "main", "nope", 100)
            .unwrap()
            .is_none());
        assert!(list_tree_files(temp.path(), "main", "skill/SKILL.md", 100)
            .unwrap()
            .is_none());
        assert!(list_tree_files(temp.path(), "no-such-ref", "skill", 100).is_err());
    }

    #[test]
    fn the_walk_stops_at_the_entry_limit() {
        let temp = tempfile::tempdir().unwrap();
        seeded(temp.path());
        let listing = list_tree_files(temp.path(), "main", "", 3)
            .unwrap()
            .unwrap();
        assert!(listing.truncated);
        assert_eq!(listing.entries.len(), 3);
    }

    #[test]
    fn read_blobs_refuses_a_non_blob_and_a_bad_id() {
        let temp = tempfile::tempdir().unwrap();
        let git = seeded(temp.path());
        let tree = git
            .run(&["rev-parse", "main^{tree}"], Some(temp.path()))
            .unwrap()
            .stdout_str()
            .trim()
            .to_string();
        assert!(read_blobs(temp.path(), &[tree]).is_err());
        assert!(read_blobs(temp.path(), &["not-an-id".to_string()]).is_err());
        assert!(read_blobs(
            temp.path(),
            &["0000000000000000000000000000000000000001".to_string()]
        )
        .is_err());
        assert!(read_blobs(temp.path(), &[]).unwrap().is_empty());
    }
}

/// T38: `IRONFORGE_PACK_THREADS` parsing. The variable only trades speed for
/// memory, so the contract that matters is that a bad value never silently
/// degrades into a one-thread pack.
#[cfg(test)]
mod pack_threads_tests {
    use super::parse_pack_threads;

    #[test]
    fn unset_keeps_the_historical_behaviour() {
        assert_eq!(parse_pack_threads(None), None);
    }

    #[test]
    fn positive_values_are_forwarded() {
        assert_eq!(parse_pack_threads(Some("1")), Some(1));
        assert_eq!(parse_pack_threads(Some("8")), Some(8));
        assert_eq!(parse_pack_threads(Some(" 16 ")), Some(16));
    }

    #[test]
    fn zero_empty_and_garbage_fall_back_to_all_cores() {
        // Not `Some(0)`: gix reads 0 as "all cores" too, but going through the
        // warning path is what makes a typo visible in the logs.
        assert_eq!(parse_pack_threads(Some("0")), None);
        assert_eq!(parse_pack_threads(Some("")), None);
        assert_eq!(parse_pack_threads(Some("   ")), None);
        assert_eq!(parse_pack_threads(Some("eight")), None);
        assert_eq!(parse_pack_threads(Some("-2")), None);
    }
}
