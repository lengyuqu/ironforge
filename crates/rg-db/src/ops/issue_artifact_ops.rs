//! Artifact queries pinned to a stable issue and its current coordinate.

use crate::entities::{issue, issue_artifact as artifact, issue_artifact_version as version};
use sea_orm::*;

fn scoped(issue: &issue::Model) -> Select<artifact::Entity> {
    // Keep the coordinate check in the same statement as the artifact lookup.
    // An issue can move to a private repository between separate queries.
    let current = issue::Entity::find()
        .select_only()
        .column(issue::Column::Id)
        .filter(issue::Column::Id.eq(issue.id))
        .filter(issue::Column::RepoId.eq(issue.repo_id))
        .filter(issue::Column::Number.eq(issue.number))
        .filter(issue::Column::DeletedAt.is_null())
        .into_query();
    artifact::Entity::find().filter(artifact::Column::IssueId.in_subquery(current))
}

pub async fn list(
    db: &impl ConnectionTrait,
    issue: &issue::Model,
    kind: Option<&str>,
    deleted: bool,
    offset: u64,
    limit: u64,
) -> Result<(Vec<artifact::Model>, u64), DbErr> {
    let mut query = scoped(issue).filter(artifact::Column::Deleted.eq(deleted));
    if let Some(kind) = kind {
        query = query.filter(artifact::Column::Kind.eq(kind));
    }
    let total = query.clone().count(db).await?;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let rows = query
        .order_by_asc(artifact::Column::Id)
        .offset(offset)
        .limit(limit)
        .all(db)
        .await?;
    Ok((rows, total))
}

pub async fn find(
    db: &impl ConnectionTrait,
    issue: &issue::Model,
    id: i64,
) -> Result<Option<artifact::Model>, DbErr> {
    scoped(issue)
        .filter(artifact::Column::Id.eq(id))
        .one(db)
        .await
}

pub async fn history(
    db: &impl ConnectionTrait,
    issue: &issue::Model,
    artifact: &artifact::Model,
    offset: u64,
    limit: u64,
) -> Result<(Vec<version::Model>, u64), DbErr> {
    let coordinate = scoped(issue)
        .select_only()
        .column(artifact::Column::Id)
        .filter(artifact::Column::Id.eq(artifact.id))
        .into_query();
    let query = version::Entity::find()
        .filter(version::Column::ArtifactId.in_subquery(coordinate))
        .filter(version::Column::Version.lte(artifact.version));
    let total = query.clone().count(db).await?;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let rows = query
        .order_by_desc(version::Column::Version)
        .offset(offset)
        .limit(limit)
        .all(db)
        .await?;
    Ok((rows, total))
}

pub async fn version(
    db: &impl ConnectionTrait,
    id: i64,
    version: i64,
) -> Result<Option<version::Model>, DbErr> {
    version::Entity::find_by_id((id, version)).one(db).await
}

pub async fn receipt(
    db: &impl ConnectionTrait,
    key_hash: &str,
) -> Result<Option<version::Model>, DbErr> {
    version::Entity::find()
        .filter(version::Column::KeyHash.eq(key_hash))
        .one(db)
        .await
}
