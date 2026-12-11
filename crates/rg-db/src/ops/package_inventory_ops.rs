use anyhow::{Context, Result};
use sea_orm::{
    sea_query::{
        Alias, Asterisk, Expr, ExprTrait, Func, LikeExpr, Query, SelectStatement, SimpleExpr,
        UnionType,
    },
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, FromQueryResult, JoinType, Order,
};

use crate::entities::{
    oci_manifest, oci_repository, organization, package, package_registry, package_version,
    repository, user,
};

/// Site inventory metadata. A container version is a tag on an OCI manifest.
#[derive(Debug, FromQueryResult, serde::Serialize)]
pub struct PackageInventoryEntry {
    pub kind: String,
    pub id: i64,
    pub name: String,
    pub version: String,
    pub format: String,
    pub namespace: Option<String>,
    pub repository: String,
    pub is_private: bool,
    pub registry_enabled: bool,
    pub is_yanked: bool,
    pub published_at: chrono::DateTime<chrono::Utc>,
}

fn add_repository_metadata(query: &mut SelectStatement) {
    use repository::{Column as Repo, Entity as R};

    query
        .join(
            JoinType::LeftJoin,
            organization::Entity,
            Expr::col((R, Repo::OrgId)).equals((organization::Entity, organization::Column::Id)),
        )
        .join(
            JoinType::LeftJoin,
            user::Entity,
            Expr::col((R, Repo::OwnerId)).equals((user::Entity, user::Column::Id)),
        )
        .and_where(Repo::DeletedAt.is_null())
        .expr_as(
            super::repo_ops::repository_namespace(),
            Alias::new("namespace"),
        )
        .expr_as(Expr::col((R, Repo::Name)), Alias::new("repository"))
        .expr_as(Expr::col((R, Repo::IsPrivate)), Alias::new("is_private"));
}

fn published_versions() -> SelectStatement {
    use package::{Column as Package, Entity as P};
    use package_registry::{Column as Registry, Entity as G};
    use package_version::{Column as Version, Entity as V};
    use repository::{Column as Repo, Entity as R};

    let mut query = Query::select();
    query
        .from(V)
        .inner_join(
            P,
            Expr::col((V, Version::PackageId)).equals((P, Package::Id)),
        )
        .inner_join(
            G,
            Expr::col((P, Package::PackageRegistryId)).equals((G, Registry::Id)),
        )
        .inner_join(R, Expr::col((G, Registry::RepoId)).equals((R, Repo::Id)))
        .expr_as(Expr::val("package"), Alias::new("kind"))
        .expr_as(Expr::col((V, Version::Id)), Alias::new("id"))
        .expr_as(Expr::col((P, Package::Name)), Alias::new("name"))
        .expr_as(Expr::col((V, Version::Version)), Alias::new("version"))
        .expr_as(Expr::col((G, Registry::PackageType)), Alias::new("format"))
        .expr_as(
            Expr::col((G, Registry::Enabled)),
            Alias::new("registry_enabled"),
        )
        .expr_as(Expr::col((V, Version::IsYanked)), Alias::new("is_yanked"))
        .expr_as(
            Expr::col((V, Version::CreatedAt)),
            Alias::new("published_at"),
        );
    add_repository_metadata(&mut query);
    query
}

fn container_tags() -> SelectStatement {
    use oci_manifest::{Column as Manifest, Entity as M};
    use oci_repository::{Column as Image, Entity as I};
    use repository::{Column as Repo, Entity as R};

    let mut query = Query::select();
    query
        .from(M)
        .inner_join(
            I,
            Expr::col((M, Manifest::OciRepositoryId)).equals((I, Image::Id)),
        )
        .inner_join(R, Expr::col((I, Image::RepoId)).equals((R, Repo::Id)))
        .and_where(Manifest::Tag.is_not_null())
        .expr_as(Expr::val("container"), Alias::new("kind"))
        .expr_as(Expr::col((M, Manifest::Id)), Alias::new("id"))
        .expr_as(Expr::col((I, Image::Namespace)), Alias::new("name"))
        .expr_as(Expr::col((M, Manifest::Tag)), Alias::new("version"))
        .expr_as(Expr::val("docker"), Alias::new("format"))
        // MySQL widens bound booleans to DECIMAL when unioned with stored flags.
        .expr_as(Expr::cust("TRUE"), Alias::new("registry_enabled"))
        .expr_as(Expr::cust("FALSE"), Alias::new("is_yanked"))
        .expr_as(
            Expr::col((M, Manifest::UpdatedAt)),
            Alias::new("published_at"),
        );
    add_repository_metadata(&mut query);
    query
}

fn contains(column: &str, search: &str) -> SimpleExpr {
    Expr::expr(Func::lower(Expr::col(Alias::new(column))))
        .like(LikeExpr::new(super::like_pattern(search)).escape('!'))
}

pub async fn list_inventory(
    db: &DatabaseConnection,
    search: Option<&str>,
    format: Option<&str>,
    offset: u64,
    limit: u64,
) -> Result<(Vec<PackageInventoryEntry>, u64)> {
    let mut versions = published_versions();
    versions.union(UnionType::All, container_tags());
    let mut query = Query::select();
    query.from_subquery(versions, Alias::new("package_inventory"));
    if let Some(search) = search {
        let mut matches = Condition::any()
            .add(contains("name", search))
            .add(contains("repository", search))
            .add(contains("namespace", search));
        if let Some((namespace, repository)) = search.split_once('/') {
            let (namespace, repository) = (namespace.trim(), repository.trim());
            if !namespace.is_empty() && !repository.is_empty() {
                matches = matches.add(
                    Condition::all()
                        .add(contains("namespace", namespace))
                        .add(contains("repository", repository)),
                );
            }
        }
        query.cond_where(matches);
    }
    if let Some(format) = format {
        query.and_where(Expr::col(Alias::new("format")).eq(format));
    }

    let backend = db.get_database_backend();
    let mut count = query.clone();
    count.expr_as(Func::count(Expr::col(Asterisk)), Alias::new("total"));
    let total = db
        .query_one_raw(backend.build(&count))
        .await
        .context("db: count package inventory")?
        .context("db: package inventory count missing")?
        .try_get::<i64>("", "total")? as u64;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    query
        .column(Asterisk)
        .order_by(Alias::new("published_at"), Order::Desc)
        .order_by(Alias::new("kind"), Order::Asc)
        .order_by(Alias::new("id"), Order::Desc)
        .offset(offset)
        .limit(limit);
    let records = PackageInventoryEntry::find_by_statement(backend.build(&query))
        .all(db)
        .await
        .context("db: list package inventory")?;
    Ok((records, total))
}
