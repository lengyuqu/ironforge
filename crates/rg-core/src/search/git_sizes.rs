//! Refresh repository size metadata away from the search request path.
//!
//! Sizes are a snapshot of the default-branch tree. No history, checkout,
//! compressed pack accounting or external object storage is involved.

use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, TimeDelta, Timelike, Utc};
use rg_db::entities::{repository, repository_git_size_observation as observation};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseBackend, DatabaseConnection, EntityTrait,
    ExprTrait, JoinType, QueryFilter, QueryOrder, QuerySelect, RelationTrait, Set,
};

const BATCH_SIZE: u64 = 8;
const INTERVAL: Duration = Duration::from_secs(3);
const REFRESH_AFTER: TimeDelta = TimeDelta::minutes(5);
const EXPIRE_AFTER: TimeDelta = TimeDelta::minutes(15);
const MAX_ENTRIES: usize = 25_000;
const WALK_TIME: Duration = Duration::from_secs(2);
// MySQL stores these timestamps with whole-second precision.
static STARTED_AT: LazyLock<DateTime<Utc>> =
    LazyLock::new(|| Utc::now().with_nanosecond(0).expect("zero nanos"));

pub(super) fn oldest_usable_observation() -> DateTime<Utc> {
    std::cmp::max(Utc::now() - EXPIRE_AFTER, *STARTED_AT)
}

/// One low-concurrency sampler handles both first-time backfill and refresh.
pub async fn run(db: DatabaseConnection, repo_root: std::path::PathBuf) {
    let mut ticks = tokio::time::interval(INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        if let Err(error) = refresh_due(&db, &repo_root).await {
            tracing::warn!(%error, "repository size sampler failed to fetch work");
        }
    }
}

pub async fn refresh_due(db: &DatabaseConnection, root: &Path) -> Result<()> {
    use observation::Column as Size;
    use repository::Column as Repo;
    let refresh_before = std::cmp::max(Utc::now() - REFRESH_AFTER, *STARTED_AT);
    let branch_changed = if db.get_database_backend() == DatabaseBackend::MySql {
        "BINARY repository_git_size_observations.default_branch <> BINARY repositories.default_branch"
    } else {
        "repository_git_size_observations.default_branch <> repositories.default_branch"
    };
    let rows = repository::Entity::find()
        .join(
            JoinType::LeftJoin,
            observation::Relation::Repository.def().rev(),
        )
        .filter(Repo::DeletedAt.is_null())
        .filter(
            Condition::any()
                .add(Size::RepoId.is_null())
                .add(Size::ObservedAt.lt(refresh_before))
                .add(Expr::cust(branch_changed))
                .add(
                    Expr::col((observation::Entity, Size::ObservedAt))
                        .lt(Expr::col((repository::Entity, Repo::UpdatedAt))),
                ),
        )
        .order_by_asc(Expr::cust(
            "CASE WHEN repository_git_size_observations.observed_at IS NULL THEN 0 ELSE 1 END",
        ))
        .order_by_asc(Size::ObservedAt)
        .order_by_asc(Repo::Id)
        .limit(BATCH_SIZE)
        .all(db)
        .await?;
    for repo in rows {
        if let Err(error) = refresh(db, root, &repo).await {
            tracing::debug!(repo_id = repo.id, %error, "repository size observation unavailable");
        }
    }
    Ok(())
}

/// Remove a known-outdated observation before other post-push work. If a
/// sampler already observed this very revision, it remains usable.
pub async fn invalidate_default_ref(
    db: &DatabaseConnection,
    repo_id: i64,
    branch: &str,
    new_oid: &str,
) -> Result<()> {
    use observation::Column as Size;
    observation::Entity::update_many()
        .col_expr(Size::Bytes, Expr::val(None::<i64>))
        .col_expr(Size::ObservedAt, Expr::val(Utc::now() - EXPIRE_AFTER))
        .filter(Size::RepoId.eq(repo_id))
        .filter(Size::DefaultBranch.eq(branch))
        .filter(
            Condition::any()
                .add(Size::DefaultRefOid.is_null())
                .add(Size::DefaultRefOid.ne(new_oid)),
        )
        .exec(db)
        .await?;
    Ok(())
}

async fn refresh(db: &DatabaseConnection, root: &Path, repo: &repository::Model) -> Result<()> {
    let namespace = crate::repo::service::repo_namespace(db, repo).await?;
    let path = root.join(&namespace).join(format!("{}.git", repo.name));
    let reference = format!("refs/heads/{}", repo.default_branch);
    let cached = observation::Entity::find_by_id(repo.id).one(db).await?;
    let work_path = path.clone();
    let work_ref = reference.clone();
    let measured =
        tokio::task::spawn_blocking(move || measure(&work_path, &work_ref, cached)).await?;
    if let Err(error) = &measured {
        tracing::debug!(repo_id = repo.id, %error, "repository tree size observation incomplete");
    }

    // Publish only after checking the current path identity and ref again.
    // The lifecycle and ref locks cover the short recheck, not the tree walk.
    tokio::time::timeout(Duration::from_secs(3), async {
        let _lifecycle = crate::repo::service::lock_repository_lifecycle().await;
        let _ref_order = rg_git::ref_updates::RefUpdateGuard::acquire(&path).await;
        let Some(current) = repository::Entity::find_by_id(repo.id).one(db).await? else {
            return Ok(());
        };
        if current.deleted_at.is_some()
            || current.name != repo.name
            || current.org_id != repo.org_id
            || current.owner_id != repo.owner_id
            || current.default_branch != repo.default_branch
            || crate::repo::service::repo_namespace(db, &current).await? != namespace
        {
            return Ok(());
        }
        // A fresh successful observation must still identify exactly this ref.
        let tested_path = path.clone();
        let tip = tokio::task::spawn_blocking(move || {
            rg_git::ops::try_rev_parse(&tested_path, &reference)
        })
        .await?
        .ok()
        .flatten();
        let (oid, bytes) = match measured {
            Ok((oid, bytes)) if tip == oid => (oid, bytes),
            Ok(_) => return Ok(()),
            Err(_) => (tip, None),
        };
        use observation::Column as Size;
        observation::Entity::insert(observation::ActiveModel {
            repo_id: Set(repo.id),
            default_branch: Set(repo.default_branch.clone()),
            default_ref_oid: Set(oid),
            observed_at: Set(Utc::now()),
            bytes: Set(bytes),
        })
        .on_conflict(
            OnConflict::column(Size::RepoId)
                .update_columns([
                    Size::DefaultBranch,
                    Size::DefaultRefOid,
                    Size::ObservedAt,
                    Size::Bytes,
                ])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;
        Ok(())
    })
    .await
    .context("repository size publication exceeded its deadline")?
}

fn measure(
    path: &Path,
    reference: &str,
    cached: Option<observation::Model>,
) -> Result<(Option<String>, Option<i64>)> {
    let deadline = Instant::now() + WALK_TIME;
    let repo = gix::open(path)?;
    let Some(reference) = repo.try_find_reference(reference)? else {
        return Ok((None, None));
    };
    let commit = reference
        .into_fully_peeled_id()?
        .object()?
        .try_into_commit()?;
    let oid = commit.id.to_string();
    if let Some(cached) = cached {
        if cached.default_ref_oid.as_deref() == Some(oid.as_str()) && cached.bytes.is_some() {
            return Ok((Some(oid), cached.bytes));
        }
    }
    use gix::object::tree::EntryKind;
    let mut stack = vec![commit.tree_id()?.detach()];
    let mut examined = 0;
    let mut bytes = 0_i64;
    while let Some(tree) = stack.pop() {
        ensure!(Instant::now() < deadline, "tree time limit reached");
        let tree = repo.find_tree(tree)?;
        for entry in tree.iter() {
            examined += 1;
            if examined > MAX_ENTRIES || Instant::now() >= deadline {
                bail!("tree observation limit reached");
            }
            let entry = entry?;
            match entry.mode().kind() {
                EntryKind::Tree => stack.push(entry.id().detach()),
                EntryKind::Blob | EntryKind::BlobExecutable => {
                    let header = repo.find_header(entry.oid())?;
                    ensure!(
                        header.kind() == gix::object::Kind::Blob,
                        "expected a file blob"
                    );
                    bytes = bytes
                        .checked_add(i64::try_from(header.size())?)
                        .context("tree byte count overflow")?;
                }
                EntryKind::Link | EntryKind::Commit => {}
            }
        }
    }
    ensure!(Instant::now() < deadline, "tree time limit reached");
    Ok((Some(oid), Some(bytes)))
}
