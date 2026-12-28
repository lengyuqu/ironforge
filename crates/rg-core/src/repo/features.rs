//! Feature preferences are effective for existing and new repository data.

use rg_db::entities::repository_features as entity;
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};

use crate::error::{CoreError, CoreResult};

#[derive(Clone, Copy)]
pub enum Feature {
    Issues,
    Wiki,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Features {
    pub version: i64,
    pub issues_enabled: bool,
    pub wiki_enabled: bool,
}

impl Default for Features {
    fn default() -> Self {
        Self {
            version: 0,
            issues_enabled: true,
            wiki_enabled: true,
        }
    }
}

pub async fn get(db: &impl ConnectionTrait, repo_id: i64) -> CoreResult<Features> {
    Ok(entity::Entity::find_by_id(repo_id)
        .one(db)
        .await?
        .map(|row| Features {
            version: row.version,
            issues_enabled: row.issues_enabled,
            wiki_enabled: row.wiki_enabled,
        })
        .unwrap_or_default())
}

pub async fn require(db: &impl ConnectionTrait, repo_id: i64, feature: Feature) -> CoreResult<()> {
    let current = get(db, repo_id).await?;
    match feature {
        Feature::Issues if !current.issues_enabled => Err(CoreError::coded(
            403,
            "ISSUES_DISABLED",
            "issues are disabled for this repository",
        )),
        Feature::Wiki if !current.wiki_enabled => Err(CoreError::coded(
            403,
            "WIKI_DISABLED",
            "wiki is disabled for this repository",
        )),
        _ => Ok(()),
    }
}

/// Call while holding the repository row lock in the settings transaction.
pub async fn update_locked(
    txn: &sea_orm::DatabaseTransaction,
    repo_id: i64,
    expected: i64,
    issues_enabled: Option<bool>,
    wiki_enabled: Option<bool>,
) -> CoreResult<Features> {
    let current = get(txn, repo_id).await?;
    if current.version != expected {
        return Err(CoreError::coded(
            409,
            "REPOSITORY_FEATURES_CHANGED",
            "repository feature settings changed; reload before saving",
        ));
    }
    let mut updated = Features {
        version: current.version,
        issues_enabled: issues_enabled.unwrap_or(current.issues_enabled),
        wiki_enabled: wiki_enabled.unwrap_or(current.wiki_enabled),
    };
    if current == updated {
        return Ok(current);
    }
    updated.version += 1;
    let row = entity::ActiveModel {
        repo_id: Set(repo_id),
        version: Set(updated.version),
        issues_enabled: Set(updated.issues_enabled),
        wiki_enabled: Set(updated.wiki_enabled),
    };
    if current.version == 0 {
        row.insert(txn).await?;
    } else {
        row.update(txn).await?;
    }
    Ok(updated)
}
