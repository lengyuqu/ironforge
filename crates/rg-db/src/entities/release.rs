//! Release entity — maps to the `releases` table.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize, Serializer};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Deserialize)]
#[sea_orm(table_name = "releases")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub repo_id: i64,
    pub tag_name: String,
    pub target_commitish: String,
    pub title: String,
    pub body: Option<String>,
    pub is_draft: bool,
    pub is_prerelease: bool,
    pub author_id: i64,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    /// Repository id when this release is the explicit default stable release,
    /// NULL otherwise. Unique across rows, so at most one per repository.
    #[serde(default)]
    pub latest_repo_id: Option<i64>,
}

/// The API exposes `is_latest` rather than the internal marker column.
impl Serialize for Model {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Release", 12)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("repo_id", &self.repo_id)?;
        state.serialize_field("tag_name", &self.tag_name)?;
        state.serialize_field("target_commitish", &self.target_commitish)?;
        state.serialize_field("title", &self.title)?;
        state.serialize_field("body", &self.body)?;
        state.serialize_field("is_draft", &self.is_draft)?;
        state.serialize_field("is_prerelease", &self.is_prerelease)?;
        state.serialize_field("author_id", &self.author_id)?;
        state.serialize_field("created_at", &self.created_at)?;
        state.serialize_field("updated_at", &self.updated_at)?;
        state.serialize_field("is_latest", &self.latest_repo_id.is_some())?;
        state.end()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::repository::Entity",
        from = "Column::RepoId",
        to = "super::repository::Column::Id"
    )]
    Repository,
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::AuthorId",
        to = "super::user::Column::Id"
    )]
    Author,
    #[sea_orm(has_many = "super::release_asset::Entity")]
    ReleaseAsset,
}

impl Related<super::repository::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Repository.def()
    }
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Author.def()
    }
}

impl Related<super::release_asset::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ReleaseAsset.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
