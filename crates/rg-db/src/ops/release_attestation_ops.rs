//! Database operations for detached release attestations.

use anyhow::{Context, Result};
use sea_orm::*;

use crate::entities::release_attestation::{
    self, ActiveModel as AttestationActiveModel, Entity as AttestationEntity,
    Model as AttestationModel,
};

/// Rows for one release, oldest first (stable output order).
pub async fn list_by_release<C: ConnectionTrait>(
    db: &C,
    release_id: i64,
) -> Result<Vec<AttestationModel>> {
    AttestationEntity::find()
        .filter(release_attestation::Column::ReleaseId.eq(release_id))
        .order_by_asc(release_attestation::Column::CreatedAt)
        .order_by_asc(release_attestation::Column::Id)
        .all(db)
        .await
        .context("db: list release attestations")
}

/// One stored signature for the exact `(release, manifest digest, public key)`.
pub async fn find_identity<C: ConnectionTrait>(
    db: &C,
    release_id: i64,
    manifest_sha256: &str,
    public_key: &str,
) -> Result<Option<AttestationModel>> {
    AttestationEntity::find()
        .filter(release_attestation::Column::ReleaseId.eq(release_id))
        .filter(release_attestation::Column::ManifestSha256.eq(manifest_sha256))
        .filter(release_attestation::Column::PublicKey.eq(public_key))
        .one(db)
        .await
        .context("db: find release attestation")
}

pub async fn create<C: ConnectionTrait>(
    db: &C,
    model: AttestationActiveModel,
) -> Result<AttestationModel> {
    model
        .insert(db)
        .await
        .context("db: create release attestation")
}

pub async fn delete_by_release<C: ConnectionTrait>(db: &C, release_id: i64) -> Result<()> {
    AttestationEntity::delete_many()
        .filter(release_attestation::Column::ReleaseId.eq(release_id))
        .exec(db)
        .await
        .context("db: delete release attestations")?;
    Ok(())
}
