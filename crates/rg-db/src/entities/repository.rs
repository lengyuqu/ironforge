//! Repository entity — maps to the `repositories` table.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "repositories")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// Repository owner (user id)
    pub owner_id: i64,
    /// Repository slug / name (e.g. "myrepo")
    pub name: String,
    pub description: Option<String>,
    pub is_private: bool,
    pub default_branch: String,
    pub fork_id: Option<i64>,
    pub stars_count: i64,
    pub forks_count: i64,
    /// Organization ID (if repo belongs to an org instead of a user)
    pub org_id: Option<i64>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    pub deleted_at: Option<DateTimeUtc>,
    pub origin_repo_id: Option<i64>,
    /// Offering this repository as a starting point for new ones.
    pub is_template: bool,
    /// Read-only state: reads stay open, every write is refused.
    pub archived: bool,
    /// Repository topics, stored as a JSON array string (SQLite/Postgres/MySQL
    /// share one text representation). Exposed to clients as a JSON array.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_topics",
        deserialize_with = "deserialize_topics"
    )]
    pub topics: Option<String>,
    /// Project homepage / site URL.
    pub site: Option<String>,
    /// License identifier (SPDX key where the source provides one).
    pub license: Option<String>,
}

fn serialize_topics<S>(topics: &Option<String>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match topics {
        Some(raw) => topic_list(raw).serialize(serializer),
        None => serializer.serialize_none(),
    }
}

fn deserialize_topics<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(raw)) => Ok(Some(raw)),
        Some(serde_json::Value::Array(items)) => {
            let topics = items
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect::<Vec<_>>();
            serde_json::to_string(&topics)
                .map(Some)
                .map_err(serde::de::Error::custom)
        }
        Some(_) => Err(serde::de::Error::custom("topics must be a string or array")),
    }
}

/// Read topics from their stored form, tolerating a legacy comma-separated
/// string as well as the JSON array written by the importer.
pub fn topic_list(raw: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<String>>(raw) {
        Ok(topics) => topics,
        Err(_) => raw
            .split(',')
            .map(str::trim)
            .filter(|topic| !topic.is_empty())
            .map(str::to_string)
            .collect(),
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::OwnerId",
        to = "super::user::Column::Id"
    )]
    Owner,
    #[sea_orm(
        belongs_to = "super::organization::Entity",
        from = "Column::OrgId",
        to = "super::organization::Column::Id"
    )]
    Organization,
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Owner.def()
    }
}

impl Related<super::organization::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Organization.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
