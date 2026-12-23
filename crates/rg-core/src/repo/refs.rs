//! Resolve Git references consistently across browsing and releases.

use crate::error::{CoreError, CoreResult};

/// Resolve a caller-supplied ref to the commit it names.
///
/// `refs/...` is looked up verbatim, a full 40/64-hex object ID exactly, and a
/// plain name as a branch first, then a tag. A name that exists as both a
/// branch and a tag pointing at different commits is refused instead of
/// silently picking one; clients disambiguate with `refs/heads/...` or
/// `refs/tags/...`. Anything else (HEAD, expressions, short ids) falls back to
/// Git revision parsing, so existing callers keep working.
pub fn resolve_ref_commit(repo: &gix::Repository, requested: &str) -> CoreResult<gix::ObjectId> {
    let raw = requested.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(CoreError::not_found("ref not found"));
    }
    if raw.starts_with("refs/") {
        return find_ref_commit(repo, raw)?
            .ok_or_else(|| CoreError::not_found(format!("ref '{raw}' not found")));
    }
    if (raw.len() == 40 || raw.len() == 64) && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        if let Ok(id) = gix::ObjectId::from_hex(raw.as_bytes()) {
            if let Ok(commit) = repo.find_commit(id) {
                return Ok(commit.id);
            }
            return Err(CoreError::not_found(format!("commit '{raw}' not found")));
        }
    }
    let branch = find_ref_commit(repo, &format!("refs/heads/{raw}"))?;
    let tag = find_ref_commit(repo, &format!("refs/tags/{raw}"))?;
    match (branch, tag) {
        (Some(branch), Some(tag)) if branch != tag => Err(CoreError::invalid_input(format!(
            "ref '{raw}' is ambiguous: both a branch and a tag exist; \
             pass refs/heads/{raw} or refs/tags/{raw}"
        ))),
        (Some(id), _) | (None, Some(id)) => Ok(id),
        (None, None) => {
            let revision = format!("{raw}^{{commit}}");
            repo.rev_parse_single(revision.as_str())
                .map(|id| id.detach())
                .map_err(|error| {
                    tracing::debug!(error = %error, git_ref = raw, "ref did not resolve");
                    CoreError::not_found(format!("ref '{raw}' not found"))
                })
        }
    }
}

fn find_ref_commit(repo: &gix::Repository, full_name: &str) -> CoreResult<Option<gix::ObjectId>> {
    let Ok(name) = gix::refs::FullName::try_from(full_name) else {
        return Ok(None);
    };
    let Some(mut reference) = repo
        .try_find_reference(name.as_ref())
        .map_err(|error| CoreError::internal(format!("failed to read reference: {error}")))?
    else {
        return Ok(None);
    };
    let commit = reference.peel_to_commit().map_err(|_| {
        CoreError::invalid_input(format!("ref '{full_name}' does not point to a commit"))
    })?;
    Ok(Some(commit.id))
}
