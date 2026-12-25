//! Database operations for releases and release assets.

use anyhow::{Context, Result};
use sea_orm::*;

use crate::entities::release::{
    self, ActiveModel as ReleaseActiveModel, Entity as ReleaseEntity, Model as ReleaseModel,
};
use crate::entities::release_asset::{
    self, ActiveModel as AssetActiveModel, Entity as AssetEntity, Model as AssetModel,
};

/// Find a release by ID.
pub async fn find_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<ReleaseModel>> {
    ReleaseEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find release by id")
}

/// Find a release by repo_id and tag_name.
pub async fn find_by_repo_and_tag<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    tag_name: &str,
) -> Result<Option<ReleaseModel>> {
    ReleaseEntity::find()
        .filter(release::Column::RepoId.eq(repo_id))
        .filter(release::Column::TagName.eq(tag_name))
        .one(db)
        .await
        .context("db: find release by repo and tag")
}

/// List releases for a repo with pagination.
pub async fn list_by_repo(
    db: &DatabaseConnection,
    repo_id: i64,
    offset: u64,
    limit: u64,
) -> Result<(Vec<ReleaseModel>, i64)> {
    let base = ReleaseEntity::find()
        .filter(release::Column::RepoId.eq(repo_id))
        .order_by_desc(release::Column::CreatedAt)
        .order_by_desc(release::Column::Id);

    let total = base.clone().count(db).await.context("db: count releases")? as i64;

    let releases = base
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list releases")?;

    Ok((releases, total))
}

/// Resolve the default across the entire repository, independently of the
/// requested page. The explicit marker wins, with stable ordering for ties.
pub async fn effective_latest_id(db: &DatabaseConnection, repo_id: i64) -> Result<Option<i64>> {
    ReleaseEntity::find()
        .select_only()
        .column(release::Column::Id)
        .filter(release::Column::RepoId.eq(repo_id))
        .filter(release::Column::IsDraft.eq(false))
        .filter(release::Column::IsPrerelease.eq(false))
        .order_by_desc(release::Column::LatestRepoId.is_not_null())
        .order_by_desc(release::Column::CreatedAt)
        .order_by_desc(release::Column::Id)
        .into_tuple::<i64>()
        .one(db)
        .await
        .context("db: select default stable release")
}

/// Create a new release.
///
/// Generic over the connection so the caller can pass a transaction and write
/// the release together with its `release.created` event (#15, step 5).
pub async fn create<C: ConnectionTrait>(db: &C, model: ReleaseActiveModel) -> Result<ReleaseModel> {
    model.insert(db).await.context("db: create release")
}

/// Update a release. Generic over the connection so conditional latest
/// changes share the transaction that holds the repository lock.
pub async fn update<C: ConnectionTrait>(db: &C, model: ReleaseActiveModel) -> Result<ReleaseModel> {
    model.update(db).await.context("db: update release")
}

/// Delete a release by ID.
pub async fn delete_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<()> {
    ReleaseEntity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete release")?;
    Ok(())
}

/// Create a release asset.
pub async fn create_asset<C: ConnectionTrait>(
    db: &C,
    model: AssetActiveModel,
) -> Result<AssetModel> {
    model.insert(db).await.context("db: create asset")
}

/// List assets for a release.
pub async fn list_assets<C: ConnectionTrait>(db: &C, release_id: i64) -> Result<Vec<AssetModel>> {
    AssetEntity::find()
        .filter(release_asset::Column::ReleaseId.eq(release_id))
        .order_by_asc(release_asset::Column::CreatedAt)
        .all(db)
        .await
        .context("db: list assets")
}

/// Find an asset by ID.
pub async fn find_asset_by_id(db: &DatabaseConnection, id: i64) -> Result<Option<AssetModel>> {
    AssetEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find asset by id")
}

/// Delete an asset by ID.
pub async fn delete_asset_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<()> {
    AssetEntity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete asset")?;
    Ok(())
}

/// Serialize explicit-latest changes for one repository before reading or
/// clearing the previous marker. The first statement is a write, which takes
/// the SQLite write lock and a row lock on PostgreSQL/MySQL.
pub async fn lock_repository(tx: &DatabaseTransaction, repo_id: i64) -> Result<bool> {
    use crate::entities::repository::{Column as RepoColumn, Entity as RepositoryEntity};
    RepositoryEntity::update_many()
        .col_expr(RepoColumn::Id, sea_query::Expr::col(RepoColumn::Id))
        .filter(RepoColumn::Id.eq(repo_id))
        .exec(tx)
        .await?;
    Ok(RepositoryEntity::find_by_id(repo_id)
        .one(tx)
        .await?
        .is_some())
}

/// Clear the explicit default marker in `repo_id`, optionally sparing one
/// release (the one about to take the marker).
pub async fn clear_latest_in_repo<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    except_release_id: Option<i64>,
) -> Result<()> {
    let mut change = ReleaseEntity::update_many()
        .col_expr(
            release::Column::LatestRepoId,
            sea_query::Expr::value(Option::<i64>::None),
        )
        .filter(release::Column::RepoId.eq(repo_id))
        .filter(release::Column::LatestRepoId.is_not_null());
    if let Some(except) = except_release_id {
        change = change.filter(release::Column::Id.ne(except));
    }
    change
        .exec(db)
        .await
        .context("db: clear explicit latest marker")?;
    Ok(())
}

/// Take a write lock before looking up a name. The first statement must be
/// a write on SQLite. Different servers sharing a SQL database also serialize
/// through the release row on PostgreSQL/MySQL.
pub async fn lock_release(tx: &DatabaseTransaction, repo_id: i64, id: i64) -> Result<bool> {
    ReleaseEntity::update_many()
        .col_expr(
            release::Column::Id,
            sea_query::Expr::col(release::Column::Id),
        )
        .filter(release::Column::Id.eq(id))
        .filter(release::Column::RepoId.eq(repo_id))
        .exec(tx)
        .await?;
    // MySQL can report zero affected rows for an unchanged value.
    Ok(ReleaseEntity::find_by_id(id)
        .filter(release::Column::RepoId.eq(repo_id))
        .one(tx)
        .await?
        .is_some())
}

pub async fn assets_named(
    tx: &DatabaseTransaction,
    release_id: i64,
    filename: &str,
) -> Result<Vec<AssetModel>> {
    let rows = AssetEntity::find()
        .filter(release_asset::Column::ReleaseId.eq(release_id))
        .filter(release_asset::Column::Filename.eq(filename))
        .all(tx)
        .await?;
    // MySQL collations may compare differently cased filenames as equal.
    Ok(rows
        .into_iter()
        .filter(|a| a.filename == filename)
        .collect())
}

pub async fn pin_recovered_key(
    db: &DatabaseConnection,
    asset: &AssetModel,
    key: &str,
) -> Result<()> {
    let mut change = AssetEntity::update_many()
        .col_expr(
            release_asset::Column::StorageKey,
            sea_query::Expr::value(key.to_owned()),
        )
        .filter(release_asset::Column::Id.eq(asset.id))
        .filter(release_asset::Column::ReleaseId.eq(asset.release_id));
    change = match &asset.storage_key {
        Some(old) => change.filter(release_asset::Column::StorageKey.eq(old.as_str())),
        None => change.filter(release_asset::Column::StorageKey.is_null()),
    };
    change.exec(db).await?;
    Ok(())
}

/// Only successful content downloads count. Do not write stale metadata from
/// a preceding read back over a concurrent update.
pub async fn increment_download_count(db: &DatabaseConnection, id: i64) -> Result<()> {
    AssetEntity::update_many()
        .col_expr(
            release_asset::Column::DownloadCount,
            sea_query::Expr::col(release_asset::Column::DownloadCount).add(1),
        )
        .filter(release_asset::Column::Id.eq(id))
        .exec(db)
        .await
        .context("db: increment download count")?;
    Ok(())
}
