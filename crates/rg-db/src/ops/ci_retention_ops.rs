use crate::entities::{ci_cache_entry, ci_retention_policy};
use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use sea_orm::*;

pub const DEFAULT_ARTIFACT_RETENTION_DAYS: i32 = 30;
pub const DEFAULT_CACHE_RETENTION_DAYS: i32 = 7;

pub async fn get_policy(
    db: &DatabaseConnection,
    repo_id: i64,
) -> Result<ci_retention_policy::Model> {
    Ok(ci_retention_policy::Entity::find_by_id(repo_id)
        .one(db)
        .await
        .context("db: get CI retention policy")?
        .unwrap_or(ci_retention_policy::Model {
            repo_id,
            artifact_retention_days: DEFAULT_ARTIFACT_RETENTION_DAYS,
            cache_retention_days: DEFAULT_CACHE_RETENTION_DAYS,
            updated_at: Utc::now(),
        }))
}

pub async fn upsert_policy(
    db: &DatabaseConnection,
    repo_id: i64,
    artifact_days: i32,
    cache_days: i32,
) -> Result<ci_retention_policy::Model> {
    if let Some(model) = ci_retention_policy::Entity::find_by_id(repo_id)
        .one(db)
        .await?
    {
        let mut active: ci_retention_policy::ActiveModel = model.into();
        active.artifact_retention_days = Set(artifact_days);
        active.cache_retention_days = Set(cache_days);
        active.updated_at = Set(Utc::now());
        return active
            .update(db)
            .await
            .context("db: update CI retention policy");
    }
    ci_retention_policy::ActiveModel {
        repo_id: Set(repo_id),
        artifact_retention_days: Set(artifact_days),
        cache_retention_days: Set(cache_days),
        updated_at: Set(Utc::now()),
    }
    .insert(db)
    .await
    .context("db: create CI retention policy")
}

pub fn expires_after(days: i32) -> chrono::DateTime<Utc> {
    Utc::now() + Duration::days(days as i64)
}

pub async fn upsert_cache_entry(
    db: &DatabaseConnection,
    repo_id: i64,
    key_hash: &str,
    file_path: &str,
    size: i64,
    retention_days: i32,
) -> Result<ci_cache_entry::Model> {
    let now = Utc::now();
    let expires_at = now + Duration::days(retention_days as i64);
    if let Some(model) = ci_cache_entry::Entity::find()
        .filter(ci_cache_entry::Column::RepoId.eq(repo_id))
        .filter(ci_cache_entry::Column::KeyHash.eq(key_hash))
        .one(db)
        .await?
    {
        let mut active: ci_cache_entry::ActiveModel = model.into();
        active.file_path = Set(file_path.to_string());
        active.size = Set(size);
        active.last_accessed_at = Set(now);
        active.expires_at = Set(expires_at);
        return active.update(db).await.context("db: update CI cache entry");
    }
    ci_cache_entry::ActiveModel {
        repo_id: Set(repo_id),
        key_hash: Set(key_hash.to_string()),
        file_path: Set(file_path.to_string()),
        size: Set(size),
        created_at: Set(now),
        last_accessed_at: Set(now),
        expires_at: Set(expires_at),
        ..Default::default()
    }
    .insert(db)
    .await
    .context("db: create CI cache entry")
}

pub async fn touch_cache_entry(
    db: &DatabaseConnection,
    repo_id: i64,
    key_hash: &str,
    retention_days: i32,
) -> Result<()> {
    if let Some(model) = ci_cache_entry::Entity::find()
        .filter(ci_cache_entry::Column::RepoId.eq(repo_id))
        .filter(ci_cache_entry::Column::KeyHash.eq(key_hash))
        .one(db)
        .await?
    {
        let mut active: ci_cache_entry::ActiveModel = model.into();
        let now = Utc::now();
        active.last_accessed_at = Set(now);
        active.expires_at = Set(now + Duration::days(retention_days as i64));
        active.update(db).await?;
    }
    Ok(())
}
pub async fn list_expired_cache(db: &DatabaseConnection) -> Result<Vec<ci_cache_entry::Model>> {
    ci_cache_entry::Entity::find()
        .filter(ci_cache_entry::Column::ExpiresAt.lte(Utc::now()))
        .all(db)
        .await
        .context("db: list expired CI caches")
}
pub async fn find_cache_entry(
    db: &DatabaseConnection,
    repo_id: i64,
    key_hash: &str,
) -> Result<Option<ci_cache_entry::Model>> {
    ci_cache_entry::Entity::find()
        .filter(ci_cache_entry::Column::RepoId.eq(repo_id))
        .filter(ci_cache_entry::Column::KeyHash.eq(key_hash))
        .one(db)
        .await
        .context("db: find CI cache entry")
}
pub async fn delete_cache_entry(db: &DatabaseConnection, id: i64) -> Result<()> {
    ci_cache_entry::Entity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete CI cache entry")?;
    Ok(())
}

/// Cache entries of one repository, newest first. Callers filter expired
/// rows after reconciling their archive files.
pub async fn list_by_repo(
    db: &DatabaseConnection,
    repo_id: i64,
) -> Result<Vec<ci_cache_entry::Model>> {
    ci_cache_entry::Entity::find()
        .filter(ci_cache_entry::Column::RepoId.eq(repo_id))
        .order_by_desc(ci_cache_entry::Column::CreatedAt)
        .order_by_desc(ci_cache_entry::Column::Id)
        .all(db)
        .await
        .context("db: list CI cache entries by repo")
}

pub async fn find_cache_entry_by_id(
    db: &DatabaseConnection,
    id: i64,
) -> Result<Option<ci_cache_entry::Model>> {
    ci_cache_entry::Entity::find_by_id(id)
        .one(db)
        .await
        .context("db: find CI cache entry by id")
}

pub async fn delete_cache_entry_by_key(
    db: &DatabaseConnection,
    repo_id: i64,
    key_hash: &str,
) -> Result<()> {
    ci_cache_entry::Entity::delete_many()
        .filter(ci_cache_entry::Column::RepoId.eq(repo_id))
        .filter(ci_cache_entry::Column::KeyHash.eq(key_hash))
        .exec(db)
        .await
        .context("db: delete CI cache entry by key")?;
    Ok(())
}

pub async fn update_cache_size(db: &DatabaseConnection, id: i64, size: i64) -> Result<()> {
    if let Some(model) = ci_cache_entry::Entity::find_by_id(id).one(db).await? {
        let mut active: ci_cache_entry::ActiveModel = model.into();
        active.size = Set(size);
        active
            .update(db)
            .await
            .context("db: update CI cache size")?;
    }
    Ok(())
}

type CacheKey = (i64, String);
type CacheLocks =
    std::sync::Mutex<std::collections::HashMap<CacheKey, std::sync::Weak<tokio::sync::Mutex<()>>>>;

static CACHE_LOCKS: std::sync::OnceLock<CacheLocks> = std::sync::OnceLock::new();

fn cache_lock_for(repo_id: i64, key_hash: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let locks = CACHE_LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = locks.lock().unwrap_or_else(|error| error.into_inner());
    guard.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = guard
        .get(&(repo_id, key_hash.to_string()))
        .and_then(std::sync::Weak::upgrade)
    {
        return lock;
    }
    let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    guard.insert(
        (repo_id, key_hash.to_string()),
        std::sync::Arc::downgrade(&lock),
    );
    lock
}

/// Serialize mutations and reads of one repository cache key inside this
/// process: runner restore/upload, user delete and retention cleanup all go
/// through this lock so metadata and the archive file cannot disagree after a
/// race.
pub async fn lock_cache_key(repo_id: i64, key_hash: &str) -> tokio::sync::OwnedMutexGuard<()> {
    cache_lock_for(repo_id, key_hash).lock_owned().await
}

fn cache_ref_epoch() -> &'static str {
    static EPOCH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    EPOCH.get_or_init(|| format!("!epoch:{}", uuid::Uuid::new_v4()))
}

async fn raw_cache_refs(db: &DatabaseConnection, cache_id: i64) -> Result<Vec<String>> {
    use crate::entities::ci_cache_entry_ref as refs;
    Ok(refs::Entity::find()
        .filter(refs::Column::CacheId.eq(cache_id))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.ref_name)
        .collect())
}

/// Empty means unknown. On process restart old provenance is conservatively
/// invalidated: an older binary might have used the cache while downgraded.
pub async fn cache_refs(db: &DatabaseConnection, cache_id: i64) -> Result<Vec<String>> {
    let refs = raw_cache_refs(db, cache_id).await?;
    if !refs.iter().any(|value| value == cache_ref_epoch()) || refs.iter().any(String::is_empty) {
        return Ok(Vec::new());
    }
    Ok(refs
        .into_iter()
        .filter(|value| !value.starts_with("!epoch:"))
        .collect())
}

/// Must be called while holding the cache-key lock. `new_entry` is true only
/// when neither a row nor an archive existed before the current write.
pub async fn observe_cache_ref(
    db: &DatabaseConnection,
    cache_id: i64,
    reference: &str,
    new_entry: bool,
) -> Result<()> {
    use crate::entities::ci_cache_entry_ref as refs;
    let existing = cache_refs(db, cache_id).await?;
    if existing.is_empty() && !new_entry {
        return Ok(());
    }
    let valid = reference.len() <= 255
        && (reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/"))
        && !reference.chars().any(char::is_control);
    let value = if valid { reference } else { "" };
    if existing.iter().any(|item| item == value) {
        return Ok(());
    }
    if new_entry {
        refs::ActiveModel {
            id: NotSet,
            cache_id: Set(cache_id),
            ref_name: Set(cache_ref_epoch().to_owned()),
        }
        .insert(db)
        .await?;
    }
    refs::ActiveModel {
        id: NotSet,
        cache_id: Set(cache_id),
        ref_name: Set(value.to_owned()),
    }
    .insert(db)
    .await?;
    Ok(())
}
