//! Release attestation entity — maps to `release_attestations`.
//!
//! `manifest_json` stores the exact manifest object the signature covers. A
//! row is never edited: a new manifest gets a new row and old rows stop
//! matching the release.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "release_attestations")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub repo_id: i64,
    pub release_id: i64,
    pub manifest_sha256: String,
    pub manifest_json: String,
    pub algorithm: String,
    pub public_key: String,
    pub signature: String,
    pub submitted_by: i64,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
