//! Database operations for repositories.

use anyhow::{Context, Result};
use chrono::Utc;
use sea_orm::{
    sea_query::{Expr, Func, LikeExpr, Query, SimpleExpr},
    ActiveValue::Set,
    *,
};

use crate::entities::repository::{
    self, ActiveModel as RepoActiveModel, Entity as RepoEntity, Model as Repo,
};
use crate::entities::{organization, user};

/// Templates this viewer may start from.
///
/// Public templates plus the viewer's own. A private template belonging to an
/// organization is deliberately absent: resolving organization membership here
/// would duplicate the permission model, and offering a repository the viewer
/// cannot read would only fail later, at the copy.
pub async fn list_available_templates(
    db: &DatabaseConnection,
    viewer_id: i64,
) -> Result<Vec<Repo>> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

    RepoEntity::find()
        .filter(repository::Column::IsTemplate.eq(true))
        .filter(repository::Column::DeletedAt.is_null())
        .filter(
            sea_orm::Condition::any()
                .add(repository::Column::IsPrivate.eq(false))
                .add(repository::Column::OwnerId.eq(viewer_id)),
        )
        .order_by_asc(repository::Column::Id)
        .all(db)
        .await
        .context("db: list available templates")
}

/// Mark a repository as (or cease to be) a template.
///
/// Touches only the flag and `updated_at`: everything else about a template is
/// an ordinary repository.
pub async fn set_template(
    db: &DatabaseConnection,
    repo_id: i64,
    is_template: bool,
) -> Result<Repo> {
    use sea_orm::{EntityTrait, QueryFilter};

    let result = RepoEntity::update_many()
        .col_expr(
            repository::Column::IsTemplate,
            sea_query::Expr::value(is_template),
        )
        .col_expr(
            repository::Column::UpdatedAt,
            sea_query::Expr::value(chrono::Utc::now()),
        )
        .filter(repository::Column::Id.eq(repo_id))
        .exec(db)
        .await
        .context("db: set repository template flag")?;
    if result.rows_affected == 0 {
        anyhow::bail!("repository {} not found", repo_id);
    }
    RepoEntity::find_by_id(repo_id)
        .one(db)
        .await
        .context("db: reload repository after template flag")?
        .ok_or_else(|| anyhow::anyhow!("repository {} disappeared", repo_id))
}

/// Find a non-deleted repository by ID.
pub async fn find_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<Repo>> {
    RepoEntity::find_by_id(id)
        .filter(repository::Column::DeletedAt.is_null())
        .one(db)
        .await
        .context("db: find repo by id")
}

/// Read every repository that would otherwise cascade when deleting this account.
pub async fn list_repositories_referencing_owner<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
) -> Result<Vec<Repo>> {
    RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(user_id))
        .order_by_asc(repository::Column::Id)
        .all(db)
        .await
        .context("db: list repositories referencing user")
}

/// Reparent an organization's repositories, including retained tombstone rows.
/// On account deletion, only rows referencing the departing creator need repair.
pub async fn reparent_org_repositories(
    tx: &DatabaseTransaction,
    org_id: i64,
    previous_owner: Option<i64>,
    new_owner: i64,
) -> Result<()> {
    let mut query = RepoEntity::update_many()
        .col_expr(repository::Column::OwnerId, Expr::value(new_owner))
        .col_expr(repository::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(repository::Column::OrgId.eq(org_id))
        .filter(repository::Column::OwnerId.ne(new_owner));
    if let Some(id) = previous_owner {
        query = query.filter(repository::Column::OwnerId.eq(id));
    }
    query
        .exec(tx)
        .await
        .context("db: reparent organization repositories")?;
    Ok(())
}

/// Find a *personal* repo by (owner_id, name). Excludes soft-deleted repos.
///
/// "Personal" means `org_id IS NULL`. For an organization repository
/// `owner_id` is merely the member who created it, so matching on `owner_id`
/// alone made `/repos/<creator>/<name>` resolve to the organization's
/// repository (and made one user's personal and org repos collide). Use
/// [`find_by_org_and_name`] for the organization namespace, or
/// `repo::service::find_repo_by_owner_name` to resolve either from a URL.
pub async fn find_by_owner_and_name<C: ConnectionTrait>(
    db: &C,
    owner_id: i64,
    name: &str,
) -> Result<Option<Repo>> {
    RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(owner_id))
        .filter(repository::Column::OrgId.is_null())
        .filter(repository::Column::Name.eq(name))
        .filter(repository::Column::DeletedAt.is_null())
        .one(db)
        .await
        .context("db: find repo by owner and name")
}

/// Newest soft-deleted repository with this name in the given namespace.
///
/// `org_id = None` means a personal repository. Used to label a directory that
/// a pre-tombstone `delete_repo` left behind under its live path.
pub async fn find_latest_deleted(
    db: &DatabaseConnection,
    owner_id: i64,
    org_id: Option<i64>,
    name: &str,
) -> Result<Option<Repo>> {
    let mut query = RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(owner_id))
        .filter(repository::Column::Name.eq(name))
        .filter(repository::Column::DeletedAt.is_not_null());
    query = match org_id {
        Some(org_id) => query.filter(repository::Column::OrgId.eq(org_id)),
        None => query.filter(repository::Column::OrgId.is_null()),
    };
    query
        .order_by_desc(repository::Column::Id)
        .one(db)
        .await
        .context("db: find latest deleted repo")
}

/// Soft-deleted repositories deleted at or before `cutoff`, oldest first.
pub async fn list_deleted_before(
    db: &DatabaseConnection,
    cutoff: chrono::DateTime<Utc>,
) -> Result<Vec<Repo>> {
    RepoEntity::find()
        .filter(repository::Column::DeletedAt.is_not_null())
        .filter(repository::Column::DeletedAt.lte(cutoff))
        .order_by_asc(repository::Column::DeletedAt)
        .all(db)
        .await
        .context("db: list deleted repos")
}

/// List all non-deleted repos owned by a user.
pub async fn list_by_owner(db: &DatabaseConnection, owner_id: i64) -> Result<Vec<Repo>> {
    RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(owner_id))
        .filter(repository::Column::OrgId.is_null())
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name)
        .all(db)
        .await
        .context("db: list repos by owner")
}

/// Paginated list of non-deleted *personal* repos owned by a user.
pub async fn list_by_owner_paginated(
    db: &DatabaseConnection,
    owner_id: i64,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(owner_id))
        .filter(repository::Column::OrgId.is_null())
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);

    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count repos by owner")? as i64;
    let repos = base
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list repos by owner (paginated)")?;

    Ok((repos, total))
}

/// Find a repo by (org_id, name). Excludes soft-deleted repos.
pub async fn find_by_org_and_name<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    name: &str,
) -> Result<Option<Repo>> {
    RepoEntity::find()
        .filter(repository::Column::OrgId.eq(org_id))
        .filter(repository::Column::Name.eq(name))
        .filter(repository::Column::DeletedAt.is_null())
        .one(db)
        .await
        .context("db: find repo by org and name")
}

/// List all non-deleted repos belonging to an organization.
pub async fn list_by_org(db: &DatabaseConnection, org_id: i64) -> Result<Vec<Repo>> {
    RepoEntity::find()
        .filter(repository::Column::OrgId.eq(org_id))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name)
        .all(db)
        .await
        .context("db: list repos by org")
}

/// Paginated list of non-deleted repos belonging to an organization.
pub async fn list_by_org_paginated<C: ConnectionTrait>(
    db: &C,
    org_id: i64,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OrgId.eq(org_id))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);

    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count repos by org")? as i64;
    let repos = base
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list repos by org (paginated)")?;

    Ok((repos, total))
}

/// Paginated list of public, non-deleted repos — ordered by recently updated.
pub async fn list_public_paginated(
    db: &DatabaseConnection,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::IsPrivate.eq(false))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_desc(repository::Column::UpdatedAt);

    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count public repos")? as i64;
    let repos = base
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list public repos (paginated)")?;

    Ok((repos, total))
}

#[derive(Debug, FromQueryResult, serde::Serialize)]
pub struct RepositoryInventoryEntry {
    pub id: i64,
    pub name: String,
    pub namespace: Option<String>,
    pub owner_id: i64,
    pub org_id: Option<i64>,
    pub is_private: bool,
    pub default_branch: String,
    pub updated_at: chrono::DateTime<Utc>,
}

pub(super) fn repository_namespace() -> SimpleExpr {
    Expr::case(
        repository::Column::OrgId.is_not_null(),
        Expr::col((organization::Entity, organization::Column::Name)),
    )
    .finally(Expr::col((user::Entity, user::Column::Username)))
    .into()
}

fn repository_name_matches(namespace: SimpleExpr, text: &str) -> Condition {
    let contains = |expr: SimpleExpr, value: &str| {
        Expr::expr(Func::lower(expr)).like(LikeExpr::new(super::like_pattern(value)).escape('!'))
    };
    let name = Expr::col((RepoEntity, repository::Column::Name));
    match text.split_once('/') {
        Some((owner, repo)) => Condition::all()
            .add(contains(namespace, owner.trim()))
            .add(contains(name, repo.trim())),
        None => Condition::any()
            .add(contains(namespace, text))
            .add(contains(name, text)),
    }
}

/// List live repositories for the site administrator's inventory.
/// `namespace` comes from the organization for its repos, even when a different
/// user created the repository. Unresolved owners still have an inventory row.
pub async fn list_inventory(
    db: &DatabaseConnection,
    query: Option<&str>,
    is_private: Option<bool>,
    offset: u64,
    limit: u64,
) -> Result<(Vec<RepositoryInventoryEntry>, u64)> {
    let namespace = repository_namespace();
    let mut base = RepoEntity::find()
        .join(JoinType::LeftJoin, repository::Relation::Owner.def())
        .join(JoinType::LeftJoin, repository::Relation::Organization.def())
        .filter(repository::Column::DeletedAt.is_null());
    if let Some(is_private) = is_private {
        base = base.filter(repository::Column::IsPrivate.eq(is_private));
    }
    if let Some(query) = query {
        base = base.filter(repository_name_matches(namespace.clone(), query));
    }

    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count repository inventory")?;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let rows = base
        .select_only()
        .columns([
            repository::Column::Id,
            repository::Column::Name,
            repository::Column::OwnerId,
            repository::Column::OrgId,
            repository::Column::IsPrivate,
            repository::Column::DefaultBranch,
            repository::Column::UpdatedAt,
        ])
        .column_as(namespace, "namespace")
        .order_by_desc(repository::Column::UpdatedAt)
        .order_by_desc(repository::Column::Id)
        .offset(offset)
        .limit(limit)
        .into_model::<RepositoryInventoryEntry>()
        .all(db)
        .await
        .context("db: list repository inventory")?;
    Ok((rows, total))
}

/// Paginated list of public, non-deleted repos owned by a specific user.
pub async fn list_public_by_owner_paginated(
    db: &DatabaseConnection,
    owner_id: i64,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(owner_id))
        .filter(repository::Column::OrgId.is_null())
        .filter(repository::Column::IsPrivate.eq(false))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);

    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count public repos by owner")? as i64;
    let repos = base
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list public repos by owner (paginated)")?;

    Ok((repos, total))
}

/// Paginated list of public, non-deleted repos belonging to a specific organization.
pub async fn list_public_by_org_paginated(
    db: &DatabaseConnection,
    org_id: i64,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OrgId.eq(org_id))
        .filter(repository::Column::IsPrivate.eq(false))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);

    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count public repos by org")? as i64;
    let repos = base
        .offset(offset)
        .limit(limit)
        .all(db)
        .await
        .context("db: list public repos by org (paginated)")?;

    Ok((repos, total))
}

/// Create a new repo.
pub async fn create(db: &DatabaseConnection, model: RepoActiveModel) -> Result<Repo> {
    let (tx, repo) = crate::insert_in_transaction(db, model)
        .await
        .context("db: create repo")?;
    super::scoped_webhook_ops::copy_defaults(&tx, repo.id).await?;
    if let Some(source) = repo.origin_repo_id {
        update_forks_count(&tx, source).await?;
    }
    tx.commit()
        .await
        .context("db: commit repository creation")?;
    Ok(repo)
}

/// Delete a repo by id.
pub async fn delete_by_id(db: &DatabaseConnection, id: i64) -> Result<()> {
    RepoEntity::delete_by_id(id)
        .exec(db)
        .await
        .context("db: delete repo")?;
    Ok(())
}

/// Soft-delete a repository (set deleted_at timestamp).
pub async fn soft_delete(db: &DatabaseConnection, id: i64) -> Result<()> {
    let repo = RepoEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find repo for soft delete")?
        .ok_or_else(|| anyhow::anyhow!("repository not found"))?;

    let mut model: RepoActiveModel = repo.into();
    model.deleted_at = Set(Some(Utc::now()));
    model.update(db).await.context("db: soft delete repo")?;

    Ok(())
}

/// Update stars_count for a repository based on actual star count (atomic).
pub async fn update_stars_count(db: &DatabaseConnection, id: i64) -> Result<()> {
    let count = crate::ops::repo_star_ops::count_by_repo(db, id).await?;
    let backend = db.get_database_backend();
    db.execute_raw(Statement::from_sql_and_values(
        backend,
        crate::prepare_sql(
            backend,
            "UPDATE repositories SET stars_count = ? WHERE id = ?",
        ),
        [count.into(), id.into()],
    ))
    .await
    .context("db: update stars count")?;
    Ok(())
}

/// Update forks_count for a repository based on actual fork count (atomic).
pub async fn update_forks_count(db: &impl ConnectionTrait, id: i64) -> Result<()> {
    use crate::entities::repository::Column;
    let count = RepoEntity::find()
        .filter(Column::OriginRepoId.eq(Some(id)))
        .filter(Column::DeletedAt.is_null())
        .count(db)
        .await
        .context("db: count forks")? as i64;
    let backend = db.get_database_backend();
    db.execute_raw(Statement::from_sql_and_values(
        backend,
        crate::prepare_sql(
            backend,
            "UPDATE repositories SET forks_count = ? WHERE id = ?",
        ),
        [count.into(), id.into()],
    ))
    .await
    .context("db: update forks count")?;
    Ok(())
}

#[derive(Debug, FromQueryResult, serde::Serialize)]
pub struct ForkListEntry {
    #[sea_orm(nested)]
    #[serde(flatten)]
    pub repository: Repo,
    pub owner_name: Option<String>,
}

/// The direct grants on a private repository. Read access follows org membership
/// and does not depend on team write mappings.
pub(super) fn private_repo_read_grant(user_id: i64) -> Condition {
    use crate::entities::{organization_member, repo_collaborator};

    let collaborations = Query::select()
        .column(repo_collaborator::Column::RepoId)
        .from(repo_collaborator::Entity)
        .and_where(repo_collaborator::Column::UserId.eq(user_id))
        .to_owned();
    let organizations = Query::select()
        .column(organization_member::Column::OrgId)
        .from(organization_member::Entity)
        .and_where(organization_member::Column::UserId.eq(user_id))
        .to_owned();
    Condition::any()
        .add(repository::Column::OwnerId.eq(user_id))
        .add(repository::Column::Id.in_subquery(collaborations))
        .add(repository::Column::OrgId.in_subquery(organizations))
}

pub(super) fn repository_read_visibility(readers: &[i64]) -> Condition {
    let mut visible = Condition::any().add(repository::Column::IsPrivate.eq(false));
    if !readers.is_empty() {
        let mut grants = Condition::all();
        for &reader in readers {
            grants = grants.add(private_repo_read_grant(reader));
        }
        visible = visible.add(grants);
    }
    visible
}

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepositoryCollection {
    #[default]
    Starred,
    Watching,
}

#[derive(Debug, FromQueryResult, serde::Serialize)]
pub struct SavedRepository {
    pub id: i64,
    pub namespace: String,
    pub name: String,
    pub description: Option<String>,
    pub is_private: bool,
    pub created_at: chrono::DateTime<Utc>,
}

/// Only page repositories that still belong to the collection and can be read.
pub async fn list_repository_collection(
    db: &DatabaseConnection,
    actor: i64,
    readers: &[i64],
    collection: RepositoryCollection,
    search: Option<&str>,
    offset: u64,
    limit: u64,
) -> Result<(Vec<SavedRepository>, u64)> {
    use crate::entities::{repo_star, repo_watch};
    use repository::Column;

    let selected = match collection {
        RepositoryCollection::Starred => Query::select()
            .column(repo_star::Column::RepoId)
            .from(repo_star::Entity)
            .and_where(repo_star::Column::UserId.eq(actor))
            .to_owned(),
        RepositoryCollection::Watching => Query::select()
            .column(repo_watch::Column::RepoId)
            .from(repo_watch::Entity)
            .and_where(repo_watch::Column::UserId.eq(actor))
            .and_where(repo_watch::Column::WatchState.eq("watching"))
            .to_owned(),
    };
    let namespace = repository_namespace();
    let mut base = RepoEntity::find()
        .join(JoinType::LeftJoin, repository::Relation::Owner.def())
        .join(JoinType::LeftJoin, repository::Relation::Organization.def())
        .filter(Column::DeletedAt.is_null())
        .filter(Expr::expr(namespace.clone()).is_not_null())
        .filter(repository_read_visibility(readers))
        .filter(Column::Id.in_subquery(selected));
    if let Some(search) = search {
        base = base.filter(repository_name_matches(namespace.clone(), search));
    }
    let total = base
        .clone()
        .count(db)
        .await
        .context("db: count saved repositories")?;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let repositories = base
        .select_only()
        .columns([
            Column::Id,
            Column::Name,
            Column::Description,
            Column::IsPrivate,
            Column::CreatedAt,
        ])
        .column_as(namespace, "namespace")
        .order_by_desc(Column::UpdatedAt)
        .order_by_desc(Column::Id)
        .offset(offset)
        .limit(limit)
        .into_model::<SavedRepository>()
        .all(db)
        .await
        .context("db: list saved repositories")?;
    Ok((repositories, total))
}

/// List forks readable by the viewer. For a private fork all supplied readers
/// must have a direct grant (the viewer and, for an agent, its owner).
/// An empty slice limits discovery to public forks.
pub async fn list_forks(
    db: &DatabaseConnection,
    origin_repo_id: i64,
    readers: &[i64],
    offset: u64,
    limit: u64,
) -> Result<(Vec<ForkListEntry>, u64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OriginRepoId.eq(Some(origin_repo_id)))
        .filter(repository::Column::DeletedAt.is_null())
        .filter(repository_read_visibility(readers));
    let total = base.clone().count(db).await.context("db: count forks")?;
    if offset >= total {
        return Ok((Vec::new(), total));
    }
    let repos = base
        .join(JoinType::LeftJoin, repository::Relation::Owner.def())
        .join(JoinType::LeftJoin, repository::Relation::Organization.def())
        .column_as(repository_namespace(), "owner_name")
        .order_by_asc(repository::Column::CreatedAt)
        .order_by_asc(repository::Column::Id)
        .offset(offset)
        .limit(limit)
        .into_model::<ForkListEntry>()
        .all(db)
        .await
        .context("db: list forks")?;
    Ok((repos, total))
}

/// Server-side filters for repository listings. Applied in SQL before
/// counting and pagination so a filtered list can never be a truncated
/// page of unfiltered rows.
#[derive(Debug, Clone, Default)]
pub struct RepoListFilter {
    /// `Some(true)` = private only, `Some(false)` = public only.
    pub is_private: Option<bool>,
    pub archived: Option<bool>,
    /// `Some(true)` = forks only, `Some(false)` = non-forks only.
    pub fork: Option<bool>,
    /// Exact topic to match (case-insensitive), applied after the SQL filters
    /// and before counting/pagination.
    pub topic: Option<String>,
    /// Language matched against indexed files (case-insensitive).
    pub language: Option<String>,
}

fn filtered_repo_query(
    base: sea_orm::Select<RepoEntity>,
    filter: RepoListFilter,
) -> sea_orm::Select<RepoEntity> {
    let mut base = base;
    if let Some(is_private) = filter.is_private {
        base = base.filter(repository::Column::IsPrivate.eq(is_private));
    }
    if let Some(archived) = filter.archived {
        base = base.filter(repository::Column::Archived.eq(archived));
    }
    if let Some(language) = filter.language {
        let index = Query::select()
            .column(sea_query::Alias::new("repo_id"))
            .from(sea_query::Alias::new("code_fts"))
            .and_where(
                Expr::expr(Func::lower(Expr::col(sea_query::Alias::new("language")))).eq(language),
            )
            .to_owned();
        base = base.filter(repository::Column::Id.in_subquery(index));
    }
    match filter.fork {
        Some(true) => {
            base = base.filter(
                Condition::any()
                    .add(repository::Column::ForkId.is_not_null())
                    .add(repository::Column::OriginRepoId.is_not_null()),
            );
        }
        Some(false) => {
            base = base.filter(
                Condition::all()
                    .add(repository::Column::ForkId.is_null())
                    .add(repository::Column::OriginRepoId.is_null()),
            );
        }
        None => {}
    }
    base
}

async fn paginate_filtered_repos(
    base: sea_orm::Select<RepoEntity>,
    db: &DatabaseConnection,
    offset: u64,
    limit: u64,
    context: &'static str,
    topic: Option<String>,
) -> Result<(Vec<Repo>, i64)> {
    let Some(topic) = topic else {
        let total = base.clone().count(db).await.context(context)? as i64;
        let repos = base
            .offset(offset)
            .limit(limit)
            .all(db)
            .await
            .context(context)?;
        return Ok((repos, total));
    };
    // Topics are a JSON array in one text column shared by SQLite/PostgreSQL/
    // MySQL, so exact matching is done on the parsed list. Other filters have
    // already run in SQL; pagination and the total then follow the matched set.
    let needle = topic.trim().to_ascii_lowercase();
    let matching: Vec<Repo> = base
        .all(db)
        .await
        .context(context)?
        .into_iter()
        .filter(|repo| {
            repo.topics
                .as_deref()
                .map(repository::topic_list)
                .unwrap_or_default()
                .iter()
                .any(|value| value.trim().to_ascii_lowercase() == needle)
        })
        .collect();
    let total = matching.len() as i64;
    let repos = matching
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    Ok((repos, total))
}

/// Personal repositories owned by `owner_id`, filtered before pagination.
pub async fn list_by_owner_filtered_paginated(
    db: &DatabaseConnection,
    owner_id: i64,
    filter: RepoListFilter,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(owner_id))
        .filter(repository::Column::OrgId.is_null())
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);
    let topic = filter.topic.clone();
    paginate_filtered_repos(
        filtered_repo_query(base, filter),
        db,
        offset,
        limit,
        "db: list filtered repos by owner",
        topic,
    )
    .await
}

/// Public personal repositories owned by `owner_id`, filtered before pagination.
pub async fn list_public_by_owner_filtered_paginated(
    db: &DatabaseConnection,
    owner_id: i64,
    filter: RepoListFilter,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OwnerId.eq(owner_id))
        .filter(repository::Column::OrgId.is_null())
        .filter(repository::Column::IsPrivate.eq(false))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);
    let topic = filter.topic.clone();
    paginate_filtered_repos(
        filtered_repo_query(base, filter),
        db,
        offset,
        limit,
        "db: list filtered public repos by owner",
        topic,
    )
    .await
}

/// Organization repositories, filtered before pagination.
pub async fn list_by_org_filtered_paginated(
    db: &DatabaseConnection,
    org_id: i64,
    filter: RepoListFilter,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OrgId.eq(org_id))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);
    let topic = filter.topic.clone();
    paginate_filtered_repos(
        filtered_repo_query(base, filter),
        db,
        offset,
        limit,
        "db: list filtered repos by org",
        topic,
    )
    .await
}

/// Public organization repositories, filtered before pagination.
pub async fn list_public_by_org_filtered_paginated(
    db: &DatabaseConnection,
    org_id: i64,
    filter: RepoListFilter,
    offset: u64,
    limit: u64,
) -> Result<(Vec<Repo>, i64)> {
    let base = RepoEntity::find()
        .filter(repository::Column::OrgId.eq(org_id))
        .filter(repository::Column::IsPrivate.eq(false))
        .filter(repository::Column::DeletedAt.is_null())
        .order_by_asc(repository::Column::Name);
    let topic = filter.topic.clone();
    paginate_filtered_repos(
        filtered_repo_query(base, filter),
        db,
        offset,
        limit,
        "db: list filtered public repos by org",
        topic,
    )
    .await
}

/// Update repo owner (for transfer).
pub async fn update_owner(
    db: &DatabaseConnection,
    repo_id: i64,
    owner_id: i64,
    org_id: Option<i64>,
) -> Result<()> {
    let repo = RepoEntity::find_by_id(repo_id)
        .one(db)
        .await?
        .context("repo not found")?;
    let mut active: RepoActiveModel = repo.into();
    active.owner_id = Set(owner_id);
    active.org_id = Set(org_id);
    active.updated_at = Set(Utc::now());
    active.update(db).await.context("db: update repo owner")?;
    Ok(())
}
