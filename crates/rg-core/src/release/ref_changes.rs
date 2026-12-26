//! Commit selection and proof checks for conditional release mutations.

use crate::error::{CoreError, CoreResult};
use gix::ObjectId;
use rg_db::entities::{release_asset, release_asset_provenance, release_attestation};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect,
};

/// Reject changes to any release with stored publisher or build evidence,
/// including records that are already stale.
pub async fn require_no_proofs<C: ConnectionTrait>(db: &C, release_id: i64) -> CoreResult<()> {
    let publisher = release_attestation::Entity::find()
        .filter(release_attestation::Column::ReleaseId.eq(release_id))
        .limit(1)
        .count(db)
        .await?;
    let assets = release_asset::Entity::find()
        .select_only()
        .column(release_asset::Column::Id)
        .filter(release_asset::Column::ReleaseId.eq(release_id));
    use sea_orm::QueryTrait;
    let build = release_asset_provenance::Entity::find()
        .filter(release_asset_provenance::Column::AssetId.in_subquery(assets.into_query()))
        .limit(1)
        .count(db)
        .await?;
    if publisher != 0 || build != 0 {
        return Err(CoreError::conflict(
            "release has stored proof; keep this release and tag, or create a new release with a different tag",
        ));
    }
    Ok(())
}

/// Select an exact branch or a full commit object. A commit must be reachable
/// from branches or tags in this repository, irrespective of loose or packed
/// objects that Git may still retain after a ref is deleted.
pub fn resolve_edit_target(repo: &gix::Repository, input: &str) -> CoreResult<ObjectId> {
    if let Ok(id) = ObjectId::from_hex(input.as_bytes()) {
        if repo.find_commit(id).is_err() {
            return Err(CoreError::invalid_input(
                "target must identify a commit in this repository",
            ));
        }
        return require_reachable(repo, id);
    }

    let name = input.strip_prefix("refs/heads/").unwrap_or(input);
    if name.is_empty() || (input.starts_with("refs/") && !input.starts_with("refs/heads/")) {
        return Err(CoreError::invalid_input(
            "select a branch or full commit ID",
        ));
    }
    let full = gix::refs::FullName::try_from(format!("refs/heads/{name}"))
        .map_err(|_| CoreError::invalid_input("select a branch or full commit ID"))?;
    let mut branch = repo
        .try_find_reference(full.as_ref())
        .map_err(CoreError::internal)?
        .ok_or_else(|| {
            CoreError::invalid_input("target branch does not exist; use a branch or full commit ID")
        })?;
    branch
        .peel_to_commit()
        .map(|commit| commit.id)
        .map_err(|_| CoreError::invalid_input("target branch does not point to a commit"))
}

fn require_reachable(repo: &gix::Repository, id: ObjectId) -> CoreResult<ObjectId> {
    let refs = repo.references().map_err(CoreError::internal)?;
    let mut tips = Vec::new();
    for prefix in [b"refs/heads/".as_slice(), b"refs/tags/"] {
        for reference in refs.prefixed(prefix).map_err(CoreError::internal)? {
            let mut reference = reference.map_err(CoreError::internal)?;
            // Tags can legally point at a tree or blob.
            if let Ok(commit) = reference.peel_to_commit() {
                if commit.id == id {
                    return Ok(id);
                }
                tips.push(commit.id);
            }
        }
    }
    let walk = repo.rev_walk(tips).all().map_err(CoreError::internal)?;
    for commit in walk {
        if commit.map_err(CoreError::internal)?.id == id {
            return Ok(id);
        }
    }
    Err(CoreError::invalid_input(
        "target commit is unreachable from repository branches and tags; push a branch containing it",
    ))
}
