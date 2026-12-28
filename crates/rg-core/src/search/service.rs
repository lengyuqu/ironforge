//! Global search service — cross-backend full-text search.
//!
//! One request may cover several result types. The types are queried
//! independently and stitched into one ordered page, which is why the paging
//! is computed here rather than pushed into each query: a page boundary can
//! fall in the middle of one type's rows.
//!
//! # Paging
//!
//! Each type is asked for its **own** first `offset + per_page` rows; the
//! merged list is then sliced to `[offset, offset + per_page)`. The earlier
//! implementation passed the page offset into every per-type query *and*
//! skipped the same offset over the concatenation, so page 2 started at row
//! `2 * offset` of each type and the rows in between were unreachable. Every
//! per-type query is capped by [`MAX_ROWS_PER_TYPE`], so a deep page cannot
//! make the server materialise a whole index.
//!
//! # Ordering
//!
//! Within one type, rows are ordered by `(relevance, id)` — or by the caller's
//! `sort:` key, then `id`. The `id` tie-breaker is what makes the order total:
//! without it two rows of equal relevance (or equal timestamp, which MySQL
//! stores at whole-second precision) could swap between requests, and a row
//! could repeat on one page and vanish from the next.
//!
//! Across types the order is the type order the caller asked for: every
//! repository, then every issue, then every wiki page. That is the shape the
//! combined search has always had, and a single global relevance ranking across
//! three independent FTS implementations is not comparable anyway.
//!
//! # Visibility
//!
//! Every query joins `repositories` and applies the same predicate as
//! [`crate::repo::service::can_read_repo`], and the count is computed from that
//! same filtered query. `total` is therefore the number of rows the caller may
//! see, not the number of rows that matched.

mod refinements;

use anyhow::{Context, Result};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement, Value};
use serde::Serialize;

use crate::search::dialect::{fts_match, ISSUES_FTS_COLS, REPOS_FTS_COLS, WIKI_FTS_COLS};
use crate::search::filters::{
    Kind, MilestoneFilter, Order, SearchFilters, SortKey, StateFilter, Visibility,
};

/// Most rows one result type may contribute to a single request.
///
/// A page of 100 is the documented maximum; the cap leaves room for a deep
/// page without letting `page=100000` pull an entire index into memory.
pub const MAX_ROWS_PER_TYPE: u64 = 1_000;

/// A unified search result.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct SearchResult {
    pub result_type: String,
    pub id: i64,
    pub title: String,
    pub excerpt: Option<String>,
    pub repo_owner: Option<String>,
    pub repo_name: Option<String>,
    /// For issues and pull requests: `open` / `closed` / `merged`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// For issues and pull requests: the number within the repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    #[serde(skip)]
    sort_time: Option<chrono::DateTime<chrono::Utc>>,
}

/// One result type's contribution: its rows and its post-visibility count.
struct TypeRows {
    rows: Vec<SearchResult>,
    total: i64,
}

/// Search across the requested types, returning one page and the total.
///
/// `kinds` is the ordered set of types to search; the order is the tie-break
/// order used when relevance is equal, so it is stable across requests.
pub async fn search(
    db: &DatabaseConnection,
    filters: &SearchFilters,
    kinds: &[Kind],
    actor_id: Option<i64>,
    page: u64,
    per_page: u64,
) -> Result<(Vec<SearchResult>, i64)> {
    let per_page = per_page.clamp(1, 100);
    let offset = page.saturating_sub(1).saturating_mul(per_page);
    // Every type is asked for its own first `offset + per_page` rows, then the
    // merged list is sliced. `want` is capped so a deep page cannot load an
    // unbounded number of rows.
    let want = offset.saturating_add(per_page).min(MAX_ROWS_PER_TYPE);
    let readers = if filters.repository_id.is_some() {
        Vec::new()
    } else {
        crate::repo::service::private_repo_readers(db, actor_id).await?
    };

    let project_ids = refinements::project_ids(db, filters.refinements.project, actor_id).await?;
    let mut merged: Vec<SearchResult> = Vec::new();
    let mut total = 0i64;
    // In the legacy "all" search visibility has always selected repository
    // rows only. Issue/PR scopes, including their union, opt into item facets.
    let legacy_items = (kinds.contains(&Kind::Repos) && filters.visibility.is_some()).then(|| {
        let mut items = filters.clone();
        items.visibility = None;
        items
    });
    for kind in kinds {
        let filters = if kind.has_state() {
            legacy_items.as_ref().unwrap_or(filters)
        } else {
            filters
        };
        let TypeRows { rows, total: count } =
            search_one(db, *kind, filters, &readers, &project_ids, want).await?;
        total += count;
        merged.extend(rows);
    }

    if filters.mixed_items {
        let direction = filters.order.unwrap_or(Order::Desc);
        merged.sort_unstable_by(|a, b| {
            let ordering =
                (a.sort_time, &a.result_type, a.id).cmp(&(b.sort_time, &b.result_type, b.id));
            if direction == Order::Asc {
                ordering
            } else {
                ordering.reverse()
            }
        });
    }
    // The page is a window over the concatenation of the per-type rows, each
    // already ordered and each fetched deeply enough to cover this page — which
    // is exactly what the `want` calculation above made complete.
    if (filters.mixed_items || filters.repository_id.is_some())
        && offset.saturating_add(per_page).min(total as u64) > MAX_ROWS_PER_TYPE
    {
        anyhow::bail!("search result window exceeds {MAX_ROWS_PER_TYPE}; narrow the query");
    }
    let start = offset as usize;
    let page_rows = if start >= merged.len() {
        Vec::new()
    } else {
        merged
            .into_iter()
            .skip(start)
            .take(per_page as usize)
            .collect()
    };
    Ok((page_rows, total))
}

/// Search a repository already authorized by its list endpoint.
pub async fn search_repository(
    db: &DatabaseConnection,
    mut filters: SearchFilters,
    kind: Kind,
    actor: Option<i64>,
    repository_id: i64,
    page: u64,
    per_page: u64,
) -> Result<(Vec<SearchResult>, i64)> {
    anyhow::ensure!(
        kind.has_state(),
        "only issue and PR lists support advanced queries"
    );
    filters.repository_id = Some(repository_id);
    search(db, &filters, &[kind], actor, page, per_page).await
}

/// Search one result type.
async fn search_one(
    db: &DatabaseConnection,
    kind: Kind,
    filters: &SearchFilters,
    readers: &[i64],
    project_ids: &[i64],
    want: u64,
) -> Result<TypeRows> {
    match kind {
        Kind::Repos => search_repos(db, filters, readers, want).await,
        Kind::Issues => search_issues(db, filters, readers, project_ids, want).await,
        Kind::Pulls => search_pulls(db, filters, readers, project_ids, want).await,
        Kind::Wiki => search_wiki(db, filters, readers, want).await,
        Kind::Code | Kind::Commits => Err(anyhow::anyhow!(
            "{} search is repository-scoped: pass a repository",
            kind.result_type()
        )),
    }
}

/// SQL for lists joining repositories as `r`, including the dashboard.
/// Pass the complete result of `private_repo_readers`: a private row needs
/// every grant (agent AND owner). An empty set means public rows only.
pub fn visibility_clause(readers: &[i64]) -> (String, Vec<Value>) {
    const GRANT: &str = "(r.owner_id = ? \
        OR EXISTS (SELECT 1 FROM repo_collaborators rc WHERE rc.repo_id = r.id AND rc.user_id = ?) \
        OR EXISTS (SELECT 1 FROM organization_members om WHERE om.org_id = r.org_id AND om.user_id = ?))";
    if readers.is_empty() {
        return ("(r.deleted_at IS NULL AND NOT r.is_private)".into(), vec![]);
    }
    let grants = vec![GRANT; readers.len()].join(" AND ");
    let values = readers
        .iter()
        .flat_map(|id| [*id; 3].map(Value::from))
        .collect();
    (
        format!("(r.deleted_at IS NULL AND (NOT r.is_private OR ({grants})))"),
        values,
    )
}

/// Bind values in the order their placeholders appear in the generated SQL:
/// FTS predicate, ordinary filters, then the repeated FTS ranking expression.
fn search_params(
    query_values: &[String],
    filter_params: &[Value],
    include_order_value: bool,
) -> Vec<Value> {
    query_values
        .first()
        .cloned()
        .map(Value::from)
        .into_iter()
        .chain(filter_params.iter().cloned())
        .chain(
            include_order_value
                .then(|| query_values.get(1).cloned().map(Value::from))
                .flatten(),
        )
        .collect()
}

/// Accumulates the WHERE clauses and their parameters in placeholder order.
#[derive(Default)]
struct Where {
    clauses: Vec<String>,
    params: Vec<Value>,
}

impl Where {
    fn push(&mut self, clause: impl Into<String>) {
        self.clauses.push(clause.into());
    }

    fn bind(&mut self, clause: impl Into<String>, param: Value) {
        self.clauses.push(clause.into());
        self.params.push(param);
    }

    fn bind_many(&mut self, clause: impl Into<String>, params: Vec<Value>) {
        if params.is_empty() {
            return;
        }
        self.clauses.push(clause.into());
        self.params.extend(params);
    }

    fn sql(&self) -> String {
        if self.clauses.is_empty() {
            "1=1".to_string()
        } else {
            self.clauses.join(" AND ")
        }
    }
}

/// Add the filters every type shares (repository selector, dates).
fn common_filters(
    where_: &mut Where,
    backend: sea_orm::DatabaseBackend,
    filters: &SearchFilters,
    repo_join: &mut Vec<String>,
    repo_id_col: &str,
    created_col: &str,
    updated_col: &str,
) {
    if let Some(id) = filters.repository_id {
        where_.bind("r.id = ?", Value::from(id));
    }
    if let Some(repo) = &filters.repo {
        repo_join.push(format!(
            "JOIN repositories r_filt ON r_filt.id = {repo_id_col}"
        ));
        where_.bind("r_filt.name = ?", Value::from(repo.name.clone()));
        // The namespace is the organization when the repository belongs to
        // one, otherwise the owning user. Checking only users made every
        // organization repository unsearchable by `repo:org/name` and reported
        // the creating user as the owner.
        where_.bind_many(
            "( (r_filt.org_id IS NULL AND EXISTS (SELECT 1 FROM users u_filt \
               WHERE u_filt.id = r_filt.owner_id AND u_filt.username = ?)) \
               OR (r_filt.org_id IS NOT NULL AND EXISTS (SELECT 1 FROM organizations o_filt \
               WHERE o_filt.id = r_filt.org_id AND o_filt.name = ?)) )",
            vec![
                Value::from(repo.owner.clone()),
                Value::from(repo.owner.clone()),
            ],
        );
        where_.push("r_filt.deleted_at IS NULL");
    }
    if !filters.owners.is_empty() {
        let mut arms = Vec::with_capacity(filters.owners.len());
        let mut params = Vec::with_capacity(filters.owners.len() * 2);
        for owner in &filters.owners {
            arms.push(
                "( (r.org_id IS NULL AND EXISTS (SELECT 1 FROM users u_scope \
                  WHERE u_scope.id = r.owner_id AND u_scope.username = ?)) \
                  OR (r.org_id IS NOT NULL AND EXISTS (SELECT 1 FROM organizations o_scope \
                  WHERE o_scope.id = r.org_id AND o_scope.name = ?)) )"
                    .to_string(),
            );
            params.push(Value::from(owner.clone()));
            params.push(Value::from(owner.clone()));
        }
        where_.bind_many(format!("({})", arms.join(" OR ")), params);
    }
    if let Some(archived) = filters.archived {
        where_.push(if archived {
            "r.archived"
        } else {
            "NOT r.archived"
        });
    }
    if let Some(range) = &filters.created {
        push_date_range(where_, backend, created_col, range);
    }
    if let Some(range) = &filters.updated {
        push_date_range(where_, backend, updated_col, range);
    }
}

/// Compare a timestamp column as text, which orders identically on all three
/// backends (see [`crate::search::filters::DateRange`]).
fn push_date_range(
    where_: &mut Where,
    backend: sea_orm::DatabaseBackend,
    column: &str,
    range: &crate::search::filters::DateRange,
) {
    let text = crate::search::dialect::date_text_expr(backend, column);
    if let Some(from) = &range.from {
        where_.bind(format!("{text} >= ?"), Value::from(from.clone()));
    }
    if let Some(to) = &range.to {
        where_.bind(format!("{text} <= ?"), Value::from(to.clone()));
    }
}

/// Add the author filter.
///
/// `@me` is resolved by the caller to the acting username before SQL, so the
/// predicate stays a plain comparison and cannot drift from the identity the
/// request was authenticated as.
fn push_author(where_: &mut Where, filters: &SearchFilters, user_id_col: &str) {
    if let Some(author) = &filters.author {
        where_.bind(
            format!(
                "EXISTS (SELECT 1 FROM users u_auth WHERE u_auth.id = {user_id_col} AND u_auth.username = ?)"
            ),
            Value::from(author.clone()),
        );
    }
}

/// The `ORDER BY` for one type: relevance when there is a text query, then the
/// caller's sort key, then `id` as the unique tie-breaker.
fn order_by(
    filters: &SearchFilters,
    has_query: bool,
    order_clause: &str,
    default_col: &str,
    id_col: &str,
) -> String {
    let direction = filters.order.unwrap_or(Order::Desc).sql();
    let table = id_col.split_once('.').map_or("", |(table, _)| table);
    let created = format!("{table}.created_at");
    let updated = format!("{table}.updated_at");
    let sort_col = match filters.sort {
        Some(SortKey::Created) => Some(created.as_str()),
        Some(SortKey::Updated) => Some(updated.as_str()),
        Some(SortKey::Stars) => Some("r.stars_count"),
        Some(SortKey::Forks) => Some("r.forks_count"),
        Some(SortKey::Name) => Some("r.name"),
        Some(SortKey::Path) => Some("file_path"),
        None => None,
    };
    let mut parts: Vec<String> = Vec::new();
    if has_query && !order_clause.is_empty() {
        parts.push(order_clause.trim_start_matches("ORDER BY ").to_string());
    }
    let column = sort_col.unwrap_or(default_col);
    parts.push(format!("{column} {direction}"));
    // The tie-breaker is what makes paging total: two rows with the same
    // timestamp (MySQL stores whole seconds) must still have one fixed order.
    parts.push(format!("{id_col} {direction}"));
    format!("ORDER BY {}", parts.join(", "))
}

/// `LIMIT`/`OFFSET` for a per-type query, never above the per-type cap.
fn limit_clause(want: u64) -> String {
    format!("LIMIT {}", want.min(MAX_ROWS_PER_TYPE))
}

async fn count_rows(db: &DatabaseConnection, sql: String, params: Vec<Value>) -> Result<i64> {
    let backend = db.get_database_backend();
    let sql = rg_db::prepare_sql(backend, &sql);
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(backend, &sql, params))
        .await
        .context("fts: count rows")?;
    Ok(rows
        .first()
        .and_then(|row| row.try_get_by_index::<i64>(0).ok())
        .unwrap_or(0))
}

// Count and page the same rows. EXISTS keeps a repository with several
// indexed files in the requested language from duplicating matching items.
fn push_repository_facets(
    where_: &mut Where,
    filters: &SearchFilters,
    backend: sea_orm::DatabaseBackend,
) {
    if let Some(visibility) = filters.visibility {
        match visibility {
            Visibility::Public => where_.push("NOT r.is_private"),
            Visibility::Private => where_.push("r.is_private"),
        }
    }
    if let Some(language) = &filters.language {
        // MySQL's default collation also folds accents and can ignore trailing
        // spaces. Compare the lowercased bytes to keep indexed labels distinct.
        let comparison = match backend {
            sea_orm::DatabaseBackend::MySql => {
                "CAST(LOWER(cf.language) AS BINARY) = CAST(LOWER(?) AS BINARY)"
            }
            _ => "LOWER(cf.language) = LOWER(?)",
        };
        where_.bind(
            format!("EXISTS (SELECT 1 FROM code_fts cf WHERE cf.repo_id = r.id AND {comparison})"),
            Value::from(language.clone()),
        );
    }
}

async fn search_repos(
    db: &DatabaseConnection,
    filters: &SearchFilters,
    readers: &[i64],
    want: u64,
) -> Result<TypeRows> {
    let backend = db.get_database_backend();
    let mut where_ = Where::default();
    let mut repo_join = Vec::new();
    common_filters(
        &mut where_,
        backend,
        filters,
        &mut repo_join,
        "r.id",
        "r.created_at",
        "r.updated_at",
    );
    refinements::repos(&mut where_, backend, filters);
    if let Some(range) = &filters.refinements.topics {
        refinements::topic_count(&mut where_, backend, range);
    }
    push_repository_facets(&mut where_, filters, backend);
    if let Some(stars) = &filters.stars {
        where_.bind("r.stars_count >= ?", Value::from(stars.min));
        where_.bind("r.stars_count <= ?", Value::from(stars.max));
    }
    if let Some(topic) = &filters.topic {
        // Topics use a JSON string array today; older rows may be comma-separated.
        // Topic names cannot contain JSON metacharacters or whitespace.
        let normalized = "LOWER(REPLACE(REPLACE(REPLACE(REPLACE(COALESCE(r.topics, ''), ' ', ''), '[', ''), ']', ''), '\"', ''))";
        let padded = match backend {
            sea_orm::DatabaseBackend::MySql => format!("CONCAT(',', {normalized}, ',')"),
            _ => format!("(',' || {normalized} || ',')"),
        };
        let escaped = topic
            .replace('!', "!!")
            .replace('_', "!_")
            .replace('%', "!%");
        where_.bind(
            format!("{padded} LIKE ? ESCAPE '!'"),
            Value::from(format!("%,{escaped},%")),
        );
    }
    // On a repository, `author:` is its owner: the original behaviour, kept so
    // an existing query keeps meaning what it meant.
    push_author(&mut where_, filters, "r.owner_id");
    // Never return a private repository the actor cannot read.
    let (visibility_clause, visibility_params) = visibility_clause(readers);
    where_.push(visibility_clause);
    where_.params.extend(visibility_params);

    let (match_pred, order_clause, query_values) = if filters.query.is_empty() {
        (String::new(), String::new(), Vec::new())
    } else {
        fts_match(backend, "repos_fts", REPOS_FTS_COLS, &filters.query)
    };
    if !match_pred.is_empty() {
        where_.clauses.insert(0, match_pred);
    }

    let order = order_by(
        filters,
        !query_values.is_empty(),
        &order_clause,
        "r.id",
        "r.id",
    );
    let joins = if repo_join.is_empty() {
        String::new()
    } else {
        format!("\n{}", repo_join.join("\n"))
    };
    let sql = format!(
        r#"
        SELECT r.id, r.name as title, r.description as excerpt,
               COALESCE(o.name, u.username) as owner_name
        FROM repos_fts
        JOIN repositories r ON r.id = repos_fts.rowid
        LEFT JOIN users u ON u.id = r.owner_id
        LEFT JOIN organizations o ON o.id = r.org_id
        {joins}
        WHERE {}
        {order}
        {}"#,
        where_.sql(),
        limit_clause(want)
    );

    // The FTS predicate is bound first, then the ordinary filters, then the
    // ranking expression the ORDER BY repeats.
    let params = search_params(&query_values, &where_.params, !query_values.is_empty());
    let sql = rg_db::prepare_sql(backend, &sql);
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(backend, &sql, params))
        .await
        .context("fts: search repos")?;

    let mut results = Vec::new();
    for row in rows {
        let id: i64 = row.try_get_by_index(0).unwrap_or(0);
        let title: String = row.try_get_by_index(1).unwrap_or_default();
        let excerpt: Option<String> = row.try_get_by_index(2).ok();
        let owner: Option<String> = row.try_get_by_index(3).ok();
        results.push(SearchResult {
            result_type: "repo".to_string(),
            id,
            title: title.clone(),
            excerpt,
            repo_owner: owner.clone(),
            repo_name: Some(title),
            state: None,
            number: None,
            issue_type: None,
            sort_time: None,
        });
    }

    let count_sql = format!(
        r#"
        SELECT COUNT(DISTINCT repos_fts.rowid)
        FROM repos_fts
        JOIN repositories r ON r.id = repos_fts.rowid
        LEFT JOIN users u ON u.id = r.owner_id
        {joins}
        WHERE {}"#,
        where_.sql()
    );
    let count_params = search_params(&query_values, &where_.params, false);
    let total = count_rows(db, count_sql, count_params).await?;
    Ok(TypeRows {
        rows: results,
        total,
    })
}
/// Label filter shared by issues and pull requests.
///
/// Issues keep labels in `issue_labels`; pull requests store a JSON array in
/// `pull_requests.labels`. Both are matched case-insensitively on the name.
fn push_label_issue(where_: &mut Where, filters: &SearchFilters) {
    for label in &filters.label {
        where_.bind(
            "EXISTS (SELECT 1 FROM issue_labels il \
             JOIN labels lbl ON lbl.id = il.label_id \
             WHERE il.issue_id = i.id AND LOWER(lbl.name) = LOWER(?))"
                .to_string(),
            Value::from(label.clone()),
        );
    }
}

fn push_label_pull(where_: &mut Where, filters: &SearchFilters) {
    for label in &filters.label {
        // `labels` is a JSON array of names; matching the quoted name keeps
        // `bug` from matching `debugger`.
        where_.bind(
            "LOWER(COALESCE(p.labels, '')) LIKE LOWER(?)".to_string(),
            Value::from(format!("%\"{}\"%", label.replace('"', ""))),
        );
    }
}

fn push_state_issue(where_: &mut Where, filters: &SearchFilters) {
    if let Some(state) = filters.state {
        where_.bind("i.state = ?", Value::from(state.as_str().to_string()));
    }
}

/// Pull request state: `merged` is a closed PR with a merge timestamp, which
/// is how a merged PR is recorded; `closed` must therefore exclude it.
fn push_state_pull(where_: &mut Where, filters: &SearchFilters) {
    match filters.state {
        Some(StateFilter::Open) => where_.push("p.state = 'open'"),
        Some(StateFilter::Closed) => where_.push("(p.state = 'closed' AND p.merged_at IS NULL)"),
        Some(StateFilter::Merged) => where_.push("(p.state = 'merged' OR p.merged_at IS NOT NULL)"),
        None => {}
    }
}

/// Issues/PRs milestone filter, joined through the repository's milestones so
/// a title from another repository can never match.
fn push_milestone(
    where_: &mut Where,
    filters: &SearchFilters,
    milestone_col: &str,
    repo_col: &str,
) {
    let Some(milestone) = &filters.milestone else {
        return;
    };
    match milestone {
        MilestoneFilter::Any => where_.push(format!("{milestone_col} IS NOT NULL")),
        MilestoneFilter::None => where_.push(format!("{milestone_col} IS NULL")),
        MilestoneFilter::Title(title) => where_.bind(
            format!(
                "EXISTS (SELECT 1 FROM milestones m_filt WHERE m_filt.id = {milestone_col} \
                 AND m_filt.repo_id = {repo_col} AND LOWER(m_filt.title) = LOWER(?))"
            ),
            Value::from(title.clone()),
        ),
    }
}

/// `mentions:` matches an `@username` mention in the issue/PR title or body or
/// in any stored comment body. Matching is a case-insensitive substring over
/// the real stored text; there is no separate mentions table.
fn push_mentions_issue(where_: &mut Where, user: &str) {
    let pattern = format!("%@{}%", escape_like(&user.to_lowercase()));
    where_.bind_many(
        "(LOWER(i.title) LIKE ? ESCAPE '!' \
          OR LOWER(COALESCE(i.body, '')) LIKE ? ESCAPE '!' \
          OR EXISTS (SELECT 1 FROM issue_comments ic_m WHERE ic_m.issue_id = i.id \
             AND LOWER(ic_m.body) LIKE ? ESCAPE '!'))",
        vec![
            Value::from(pattern.clone()),
            Value::from(pattern.clone()),
            Value::from(pattern),
        ],
    );
}

fn push_mentions_pull(where_: &mut Where, user: &str) {
    let pattern = format!("%@{}%", escape_like(&user.to_lowercase()));
    where_.bind_many(
        "(LOWER(p.title) LIKE ? ESCAPE '!' \
          OR LOWER(COALESCE(p.body, '')) LIKE ? ESCAPE '!' \
          OR EXISTS (SELECT 1 FROM pr_reviews rv_m WHERE rv_m.pr_id = p.id \
             AND LOWER(COALESCE(rv_m.body, '')) LIKE ? ESCAPE '!') \
          OR EXISTS (SELECT 1 FROM review_comments rc_m WHERE rc_m.pr_id = p.id \
             AND LOWER(rc_m.body) LIKE ? ESCAPE '!'))",
        vec![
            Value::from(pattern.clone()),
            Value::from(pattern.clone()),
            Value::from(pattern.clone()),
            Value::from(pattern),
        ],
    );
}

/// `participant:` matches anyone who took part in the issue: its author, its
/// primary or additional assignee, or the author of one of its comments.
fn push_participant_issue(where_: &mut Where, user: &str) {
    where_.bind_many(
        "(EXISTS (SELECT 1 FROM users u_pa WHERE u_pa.id = i.author_id AND u_pa.username = ?) \
          OR EXISTS (SELECT 1 FROM users u_pb WHERE u_pb.id = i.assignee_id AND u_pb.username = ?) \
          OR EXISTS (SELECT 1 FROM issue_assignees ia_p JOIN users u_pc ON u_pc.id = ia_p.user_id \
             WHERE ia_p.issue_id = i.id AND u_pc.username = ?) \
          OR EXISTS (SELECT 1 FROM issue_comments ic_p JOIN users u_pd ON u_pd.id = ic_p.author_id \
             WHERE ic_p.issue_id = i.id AND u_pd.username = ?))",
        vec![
            Value::from(user.to_string()),
            Value::from(user.to_string()),
            Value::from(user.to_string()),
            Value::from(user.to_string()),
        ],
    );
}

/// `participant:` matches a PR author, assignee, assigned reviewer, requested reviewer,
/// review author or inline review comment author.
fn push_participant_pull(where_: &mut Where, user: &str) {
    where_.bind_many(
        "(EXISTS (SELECT 1 FROM users u_qa WHERE u_qa.id = p.author_id AND u_qa.username = ?) \
          OR EXISTS (SELECT 1 FROM users u_qb WHERE u_qb.id = p.reviewer_id AND u_qb.username = ?) \
          OR EXISTS (SELECT 1 FROM pull_request_assignees pa JOIN users u_qf ON u_qf.id = pa.user_id \
             WHERE pa.pr_id = p.id AND u_qf.username = ?) \
          OR EXISTS (SELECT 1 FROM pr_reviewer_requests rq_p JOIN users u_qc ON u_qc.id = rq_p.reviewer_id \
             WHERE rq_p.pr_id = p.id AND u_qc.username = ?) \
          OR EXISTS (SELECT 1 FROM pr_reviews rv_p JOIN users u_qd ON u_qd.id = rv_p.reviewer_id \
             WHERE rv_p.pr_id = p.id AND u_qd.username = ?) \
          OR EXISTS (SELECT 1 FROM review_comments rc_p JOIN users u_qe ON u_qe.id = rc_p.author_id \
             WHERE rc_p.pr_id = p.id AND u_qe.username = ?))",
        vec![Value::from(user.to_string()); 6],
    );
}

async fn search_issues(
    db: &DatabaseConnection,
    filters: &SearchFilters,
    readers: &[i64],
    project_ids: &[i64],
    want: u64,
) -> Result<TypeRows> {
    let backend = db.get_database_backend();
    let mut where_ = Where::default();
    let mut repo_join = Vec::new();
    common_filters(
        &mut where_,
        backend,
        filters,
        &mut repo_join,
        "i.repo_id",
        "i.created_at",
        "i.updated_at",
    );
    push_repository_facets(&mut where_, filters, backend);
    refinements::items(&mut where_, backend, filters, Kind::Issues, project_ids);
    push_state_issue(&mut where_, filters);
    where_.push("NOT EXISTS (SELECT 1 FROM repository_features rf WHERE rf.repo_id = i.repo_id AND rf.issues_enabled = FALSE)");
    push_label_issue(&mut where_, filters);
    push_milestone(&mut where_, filters, "i.milestone_id", "i.repo_id");
    if let Some(user) = &filters.mentions {
        push_mentions_issue(&mut where_, user);
    }
    if let Some(user) = &filters.participant {
        push_participant_issue(&mut where_, user);
    }
    push_author(&mut where_, filters, "i.author_id");
    if let Some(assignee) = &filters.assignee {
        where_.bind_many(
            "(EXISTS (SELECT 1 FROM users u_assignee WHERE u_assignee.id = i.assignee_id AND u_assignee.username = ?) \
             OR EXISTS (SELECT 1 FROM issue_assignees ia JOIN users u ON u.id = ia.user_id \
                 WHERE ia.issue_id = i.id AND u.username = ?))",
            vec![Value::from(assignee.clone()); 2],
        );
    }
    if filters.no_assignee {
        where_.push(
            "i.assignee_id IS NULL AND NOT EXISTS (SELECT 1 FROM issue_assignees ia_none WHERE ia_none.issue_id = i.id)",
        );
    }
    if filters.no_label {
        where_
            .push("NOT EXISTS (SELECT 1 FROM issue_labels il_none WHERE il_none.issue_id = i.id)");
    }
    if let Some(kind) = filters.issue_type.as_deref() {
        if kind == "none" {
            where_.push("i.issue_type IS NULL");
        } else {
            where_.bind("i.issue_type = ?", Value::from(kind));
        }
    }
    where_.push("i.deleted_at IS NULL");
    if filters.repository_id.is_some() {
        where_.push("r.deleted_at IS NULL");
    } else {
        let (visibility_clause, visibility_params) = visibility_clause(readers);
        where_.push(visibility_clause);
        where_.params.extend(visibility_params);
    }

    let (match_pred, order_clause, query_values) =
        if filters.query.is_empty() || filters.refinements.match_fields.is_some() {
            (String::new(), String::new(), Vec::new())
        } else {
            fts_match(backend, "issues_fts", ISSUES_FTS_COLS, &filters.query)
        };
    if !match_pred.is_empty() {
        where_.clauses.insert(0, match_pred);
    }

    let order = order_by(
        filters,
        !query_values.is_empty() && !filters.mixed_items,
        &order_clause,
        "i.id",
        "i.id",
    );
    let joins = if repo_join.is_empty() {
        String::new()
    } else {
        format!("\n{}", repo_join.join("\n"))
    };
    let source = if filters.query.is_empty() || filters.refinements.match_fields.is_some() {
        "FROM issues i"
    } else {
        "FROM issues_fts JOIN issues i ON i.id = issues_fts.rowid"
    };
    let sort_time = if filters.sort == Some(SortKey::Updated) {
        "i.updated_at"
    } else {
        "i.created_at"
    };
    let sql = format!(
        r#"
        SELECT i.id, i.title, i.body as excerpt, r.name as repo_name,
               COALESCE(o.name, u.username) as owner_name, i.state, i.number, i.issue_type, {sort_time}
        {source}
        JOIN repositories r ON r.id = i.repo_id
        LEFT JOIN users u ON u.id = r.owner_id
        LEFT JOIN organizations o ON o.id = r.org_id
        {joins}
        WHERE {}
        {order}
        {}"#,
        where_.sql(),
        limit_clause(want)
    );
    let params = search_params(&query_values, &where_.params, !filters.mixed_items);
    let sql = rg_db::prepare_sql(backend, &sql);
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(backend, &sql, params))
        .await
        .context("fts: search issues")?;

    let mut results = Vec::new();
    for row in rows {
        let id: i64 = row.try_get_by_index(0).unwrap_or(0);
        let title: String = row.try_get_by_index(1).unwrap_or_default();
        let excerpt: Option<String> = row.try_get_by_index(2).ok();
        let repo_name: Option<String> = row.try_get_by_index(3).ok();
        let owner: Option<String> = row.try_get_by_index(4).ok();
        let state: Option<String> = row.try_get_by_index(5).ok();
        let number: Option<i64> = row.try_get_by_index(6).ok();
        results.push(SearchResult {
            result_type: "issue".to_string(),
            id,
            title,
            excerpt,
            repo_owner: owner,
            repo_name,
            state,
            number,
            issue_type: row.try_get_by_index(7).ok(),
            sort_time: if filters.mixed_items {
                Some(row.try_get_by_index(8)?)
            } else {
                None
            },
        });
    }

    let count_sql = format!(
        r#"
        SELECT COUNT(DISTINCT i.id)
        {source}
        JOIN repositories r ON r.id = i.repo_id
        LEFT JOIN users u ON u.id = r.owner_id
        {joins}
        WHERE {}"#,
        where_.sql()
    );
    let count_params = search_params(&query_values, &where_.params, false);
    let total = count_rows(db, count_sql, count_params).await?;
    Ok(TypeRows {
        rows: results,
        total,
    })
}

/// Combined CI state of a pull request's head commit, matching
/// `combined_status_with_ci(include_ci=true)`: any failure/error state wins,
/// an empty status set or any pending/active state is pending, otherwise
/// success. The latest pipeline (highest id) for the PR head represents
/// native CI; external commit statuses are all counted.
fn push_checks_pull(where_: &mut Where, checks: crate::search::filters::ChecksFilter) {
    let latest = "SELECT MAX(p2.id) FROM pipelines p2 \
                  WHERE p2.repo_id = p.repo_id AND p2.commit_sha = p.head_sha";
    let has_external = "EXISTS (SELECT 1 FROM commit_statuses cs \
                       WHERE cs.repo_id = p.repo_id AND cs.sha = p.head_sha)";
    let has_pipeline = "EXISTS (SELECT 1 FROM pipelines pl0 \
                       WHERE pl0.repo_id = p.repo_id AND pl0.commit_sha = p.head_sha)";
    let any_failure = format!(
        "(EXISTS (SELECT 1 FROM commit_statuses cs \
                  WHERE cs.repo_id = p.repo_id AND cs.sha = p.head_sha \
                  AND cs.state IN ('failure', 'error')) \
          OR EXISTS (SELECT 1 FROM pipelines pl \
                     WHERE pl.id = ({latest}) \
                     AND pl.status NOT IN ('success', 'pending', 'running', \
                                           'queued', 'manual', 'waiting_approval', 'blocked')))"
    );
    let pending_present = format!(
        "(EXISTS (SELECT 1 FROM commit_statuses cs \
                  WHERE cs.repo_id = p.repo_id AND cs.sha = p.head_sha \
                  AND cs.state = 'pending') \
          OR EXISTS (SELECT 1 FROM pipelines pl \
                     WHERE pl.id = ({latest}) \
                     AND pl.status IN ('pending', 'running', 'queued', \
                                       'manual', 'waiting_approval', 'blocked')))"
    );
    let no_status = format!("(NOT {has_external} AND NOT {has_pipeline})");
    let clause = match checks {
        crate::search::filters::ChecksFilter::Failure => any_failure,
        crate::search::filters::ChecksFilter::Success => {
            format!("(NOT {any_failure} AND NOT {no_status} AND NOT {pending_present})")
        }
        crate::search::filters::ChecksFilter::Pending => {
            format!("(NOT {any_failure} AND ({no_status} OR {pending_present}))")
        }
    };
    where_.push(clause);
}

/// Pull requests have no FTS table; the text matches the title and the body
/// case-insensitively. The row set is bounded by the repository and state
/// filters first, so this stays a bounded scan rather than a full one.
async fn search_pulls(
    db: &DatabaseConnection,
    filters: &SearchFilters,
    readers: &[i64],
    project_ids: &[i64],
    want: u64,
) -> Result<TypeRows> {
    let backend = db.get_database_backend();
    let mut where_ = Where::default();
    let mut repo_join = Vec::new();
    common_filters(
        &mut where_,
        backend,
        filters,
        &mut repo_join,
        "p.repo_id",
        "p.created_at",
        "p.updated_at",
    );
    push_repository_facets(&mut where_, filters, backend);
    refinements::items(&mut where_, backend, filters, Kind::Pulls, project_ids);
    push_state_pull(&mut where_, filters);
    push_label_pull(&mut where_, filters);
    push_milestone(&mut where_, filters, "p.milestone_id", "p.repo_id");
    if let Some(status) = &filters.review_status {
        // A dismissal row and its timeline event are written separately by the
        // legacy writer. Incomplete histories are unknown, not approvals.
        where_.push("(SELECT COUNT(*) FROM pr_reviews rd WHERE rd.pr_id = p.id AND rd.action = 'dismiss') = (SELECT COUNT(*) FROM pr_events ed WHERE ed.pr_id = p.id AND ed.event_type = 'review_dismiss')");
        let target = match backend {
            sea_orm::DatabaseBackend::Postgres => {
                "(ed.metadata::jsonb ->> 'review_id') = CAST(rv.id AS TEXT)"
            }
            sea_orm::DatabaseBackend::MySql => {
                "JSON_UNQUOTE(JSON_EXTRACT(ed.metadata, '$.review_id')) = CAST(rv.id AS CHAR)"
            }
            _ => "CAST(json_extract(ed.metadata, '$.review_id') AS TEXT) = CAST(rv.id AS TEXT)",
        };
        let votes = |action: &str| {
            format!("EXISTS (SELECT 1 FROM pr_reviews rv JOIN users ru ON ru.id = rv.reviewer_id WHERE rv.pr_id = p.id AND ru.kind = 'human' AND rv.action = '{action}' AND (rv.commit_id = p.head_sha OR (rv.commit_id IS NULL AND p.head_sha IS NULL)) AND NOT EXISTS (SELECT 1 FROM pr_reviews newer WHERE newer.pr_id = rv.pr_id AND newer.reviewer_id = rv.reviewer_id AND newer.action IN ('approve', 'request_changes') AND (newer.created_at > rv.created_at OR (newer.created_at = rv.created_at AND newer.id > rv.id))) AND NOT EXISTS (SELECT 1 FROM pr_events ed WHERE ed.pr_id = rv.pr_id AND ed.event_type = 'review_dismiss' AND {target}))")
        };
        let approvals = votes("approve");
        let changes = votes("request_changes");
        where_.push(match status.as_str() {
            "approved" => format!("({approvals} AND NOT {changes})"),
            "changes_requested" => changes,
            _ => format!("(NOT {approvals} AND NOT {changes})"),
        });
    }
    if let Some(assignee) = &filters.assignee {
        where_.bind(
            "EXISTS (SELECT 1 FROM pull_request_assignees pa JOIN users u ON u.id = pa.user_id WHERE pa.pr_id = p.id AND u.username = ?)",
            Value::from(assignee.clone()),
        );
    }
    if filters.no_assignee {
        where_.push("NOT EXISTS (SELECT 1 FROM pull_request_assignees pa WHERE pa.pr_id = p.id)");
    }
    if let Some(user) = &filters.mentions {
        push_mentions_pull(&mut where_, user);
    }
    if let Some(user) = &filters.participant {
        push_participant_pull(&mut where_, user);
    }
    if filters.no_label {
        where_.push(
            "(p.labels IS NULL OR TRIM(p.labels) = '' OR TRIM(p.labels) = '[]' OR TRIM(p.labels) = 'null')",
        );
    }
    if let Some(reviewer) = &filters.reviewed_by {
        where_.bind("EXISTS (SELECT 1 FROM pr_reviews rv JOIN users ru ON ru.id = rv.reviewer_id WHERE rv.pr_id = p.id AND ru.username = ? AND rv.action IN ('comment', 'approve', 'request_changes'))", Value::from(reviewer.clone()));
    }
    if let Some(reviewer) = &filters.review_requested {
        let review_created = crate::search::dialect::date_text_expr(backend, "pr.created_at");
        let request_created = crate::search::dialect::date_text_expr(backend, "rq.created_at");
        where_.bind(
            format!(
                "(p.state = 'open' AND EXISTS (SELECT 1 FROM pr_reviewer_requests rq \
                 JOIN users ru ON ru.id = rq.reviewer_id \
                 WHERE rq.pr_id = p.id AND ru.username = ? \
                 AND NOT EXISTS (SELECT 1 FROM pr_reviews pr \
                 WHERE pr.pr_id = p.id AND pr.reviewer_id = rq.reviewer_id \
                 AND pr.action IN ('approve', 'request_changes') \
                 AND pr.commit_id = p.head_sha \
                 AND {review_created} >= {request_created})))"
            ),
            Value::from(reviewer.clone()),
        );
    }
    if let Some(checks) = filters.checks {
        push_checks_pull(&mut where_, checks);
    }
    if let Some(draft) = filters.draft {
        where_.push(if draft {
            "p.is_draft"
        } else {
            "NOT p.is_draft"
        });
    }
    if let Some(base) = &filters.base {
        where_.bind("p.base_branch = ?", Value::from(base.clone()));
    }
    if let Some(head) = &filters.head {
        where_.bind("p.head_branch = ?", Value::from(head.clone()));
    }
    if let Some(range) = &filters.merged {
        push_date_range(&mut where_, backend, "p.merged_at", range);
    }
    push_author(&mut where_, filters, "p.author_id");
    if filters.repository_id.is_some() {
        where_.push("r.deleted_at IS NULL");
    } else {
        let (visibility_clause, visibility_params) = visibility_clause(readers);
        where_.push(visibility_clause);
        where_.params.extend(visibility_params);
    }

    let text = filters.query.trim();
    let has_query = !text.is_empty() && filters.refinements.match_fields.is_none();
    if has_query {
        // Parameterized LIKE, with `!` as the escape so `%` and `_` typed by
        // the caller stay literal.
        let pattern = format!("%{}%", escape_like(&text.to_lowercase()));
        where_.clauses.insert(
            0,
            "(LOWER(p.title) LIKE ? ESCAPE '!' OR LOWER(COALESCE(p.body, '')) LIKE ? ESCAPE '!')"
                .to_string(),
        );
        where_.params.insert(0, Value::from(pattern.clone()));
        where_.params.insert(1, Value::from(pattern));
    }

    let order = order_by(filters, false, "", "p.id", "p.id");
    let joins = if repo_join.is_empty() {
        String::new()
    } else {
        format!("\n{}", repo_join.join("\n"))
    };
    let sort_time = if filters.sort == Some(SortKey::Updated) {
        "p.updated_at"
    } else {
        "p.created_at"
    };
    let sql = format!(
        r#"
        SELECT p.id, p.title, p.body as excerpt, r.name as repo_name,
               COALESCE(o.name, u.username) as owner_name,
               CASE WHEN p.merged_at IS NOT NULL THEN 'merged' ELSE p.state END as state, p.number, {sort_time}
        FROM pull_requests p
        JOIN repositories r ON r.id = p.repo_id
        LEFT JOIN users u ON u.id = r.owner_id
        LEFT JOIN organizations o ON o.id = r.org_id
        {joins}
        WHERE {}
        {order}
        {}"#,
        where_.sql(),
        limit_clause(want)
    );
    let sql = rg_db::prepare_sql(backend, &sql);
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            &sql,
            where_.params.clone(),
        ))
        .await
        .context("search pull requests")?;

    let mut results = Vec::new();
    for row in rows {
        let id: i64 = row.try_get_by_index(0).unwrap_or(0);
        let title: String = row.try_get_by_index(1).unwrap_or_default();
        let excerpt: Option<String> = row.try_get_by_index(2).ok();
        let repo_name: Option<String> = row.try_get_by_index(3).ok();
        let owner: Option<String> = row.try_get_by_index(4).ok();
        let state: Option<String> = row.try_get_by_index(5).ok();
        let number: Option<i64> = row.try_get_by_index(6).ok();
        results.push(SearchResult {
            result_type: "pull".to_string(),
            id,
            title,
            excerpt,
            repo_owner: owner,
            repo_name,
            state,
            number,
            issue_type: None,
            sort_time: if filters.mixed_items {
                Some(row.try_get_by_index(7)?)
            } else {
                None
            },
        });
    }

    let count_sql = format!(
        r#"
        SELECT COUNT(*)
        FROM pull_requests p
        JOIN repositories r ON r.id = p.repo_id
        LEFT JOIN users u ON u.id = r.owner_id
        {joins}
        WHERE {}"#,
        where_.sql()
    );
    let total = count_rows(db, count_sql, where_.params).await?;
    Ok(TypeRows {
        rows: results,
        total,
    })
}

/// Escape LIKE metacharacters with `!`, the escape character every backend
/// understands identically (`ESCAPE '!'` avoids MySQL's backslash handling).
fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(ch);
    }
    out
}

async fn search_wiki(
    db: &DatabaseConnection,
    filters: &SearchFilters,
    readers: &[i64],
    want: u64,
) -> Result<TypeRows> {
    let backend = db.get_database_backend();
    let mut where_ = Where::default();
    let mut repo_join = Vec::new();
    common_filters(
        &mut where_,
        backend,
        filters,
        &mut repo_join,
        "w.repo_id",
        "w.created_at",
        "w.updated_at",
    );
    push_author(&mut where_, filters, "w.author_id");
    where_.push("NOT EXISTS (SELECT 1 FROM repository_features rf WHERE rf.repo_id = w.repo_id AND rf.wiki_enabled = FALSE)");
    let (visibility_clause, visibility_params) = visibility_clause(readers);
    where_.push(visibility_clause);
    where_.params.extend(visibility_params);

    let (match_pred, order_clause, query_values) = if filters.query.is_empty() {
        (String::new(), String::new(), Vec::new())
    } else {
        fts_match(backend, "wiki_pages_fts", WIKI_FTS_COLS, &filters.query)
    };
    if !match_pred.is_empty() {
        where_.clauses.insert(0, match_pred);
    }

    let order = order_by(
        filters,
        !query_values.is_empty(),
        &order_clause,
        "w.id",
        "w.id",
    );
    let joins = if repo_join.is_empty() {
        String::new()
    } else {
        format!("\n{}", repo_join.join("\n"))
    };
    let sql = format!(
        r#"
        SELECT w.id, w.title, SUBSTR(w.content, 1, 200) as excerpt, r.name as repo_name,
               COALESCE(o.name, u.username) as owner_name
        FROM wiki_pages_fts
        JOIN wiki_pages w ON w.id = wiki_pages_fts.rowid
        JOIN repositories r ON r.id = w.repo_id
        LEFT JOIN users u ON u.id = r.owner_id
        LEFT JOIN organizations o ON o.id = r.org_id
        {joins}
        WHERE {}
        {order}
        {}"#,
        where_.sql(),
        limit_clause(want)
    );
    let params = search_params(&query_values, &where_.params, !query_values.is_empty());
    let sql = rg_db::prepare_sql(backend, &sql);
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(backend, &sql, params))
        .await
        .context("fts: search wiki")?;

    let mut results = Vec::new();
    for row in rows {
        let id: i64 = row.try_get_by_index(0).unwrap_or(0);
        let title: String = row.try_get_by_index(1).unwrap_or_default();
        let excerpt: Option<String> = row.try_get_by_index(2).ok();
        let repo_name: Option<String> = row.try_get_by_index(3).ok();
        let owner: Option<String> = row.try_get_by_index(4).ok();
        results.push(SearchResult {
            result_type: "wiki".to_string(),
            id,
            title,
            excerpt,
            repo_owner: owner,
            repo_name,
            state: None,
            number: None,
            issue_type: None,
            sort_time: None,
        });
    }

    let count_sql = format!(
        r#"
        SELECT COUNT(DISTINCT w.id)
        FROM wiki_pages_fts
        JOIN wiki_pages w ON w.id = wiki_pages_fts.rowid
        JOIN repositories r ON r.id = w.repo_id
        LEFT JOIN users u ON u.id = r.owner_id
        {joins}
        WHERE {}"#,
        where_.sql()
    );
    let count_params = search_params(&query_values, &where_.params, false);
    let total = count_rows(db, count_sql, count_params).await?;
    Ok(TypeRows {
        rows: results,
        total,
    })
}
