//! IronForge database layer — SeaORM + SQLite.
//!
//! # Usage
//!
//! ```rust,no_run
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     let db = rg_db::connect("sqlite:///tmp/ironforge/ironforge.db?mode=rwc").await?;
//!     rg_db::run_migrations(&db).await?;
//!     Ok(())
//! }
//! ```

pub mod entities;
pub mod migrations;
pub mod ops;

use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result};
use sea_orm::sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use sea_orm::SqlxSqliteConnector;
use sea_orm_migration::MigratorTrait;

pub use sea_orm;
pub use sea_orm::DatabaseConnection;

/// Which database backend a `database_url` selects, inferred from its scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbBackend {
    /// SQLite (embedded, zero-dependency, default).
    Sqlite,
    /// PostgreSQL.
    Postgres,
    /// MySQL / MariaDB.
    MySql,
}

/// Redact a password embedded in a database URL before logging or returning
/// the URL in an error. Usernames, hosts, ports, database names and query
/// options remain visible for diagnostics.
pub fn redact_database_url(db_url: &str) -> String {
    let Some(scheme_end) = db_url.find("://") else {
        return "<invalid database URL>".to_string();
    };
    let authority_start = scheme_end + 3;
    let authority_end = db_url[authority_start..]
        .find(['/', '?', '#'])
        .map(|offset| authority_start + offset)
        .unwrap_or(db_url.len());
    let authority = &db_url[authority_start..authority_end];
    let Some(at) = authority.rfind('@') else {
        return db_url.to_string();
    };
    let user_info = &authority[..at];
    let Some(password_separator) = user_info.find(':') else {
        return db_url.to_string();
    };

    format!(
        "{}{}:***@{}",
        &db_url[..authority_start],
        &user_info[..password_separator],
        &db_url[authority_start + at + 1..]
    )
}

/// Infer the backend from a `database_url` scheme.
///
/// Accepted schemes: `sqlite://` (`sqlite3://`), `postgres://` / `postgresql://`,
/// `mysql://`. Anything else fails loudly so misconfiguration is caught early.
pub fn detect_backend(db_url: &str) -> Result<DbBackend> {
    if db_url.starts_with("sqlite:") || db_url.starts_with("sqlite3:") {
        Ok(DbBackend::Sqlite)
    } else if db_url.starts_with("postgres:") || db_url.starts_with("postgresql:") {
        Ok(DbBackend::Postgres)
    } else if db_url.starts_with("mysql:") {
        Ok(DbBackend::MySql)
    } else {
        anyhow::bail!(
            "unsupported database_url scheme in '{}': expected sqlite://, postgres://, or mysql://",
            redact_database_url(db_url)
        )
    }
}

/// Convert portable `?` bind markers in raw SQL to the backend's syntax.
///
/// SeaORM does not rewrite placeholders in `Statement::from_sql_and_values`:
/// PostgreSQL requires `$1`, `$2`, ... while SQLite and MySQL use `?`. Keep
/// raw SQL readable and portable by passing it through this helper first.
/// Question marks inside quoted strings or identifiers are left untouched.
pub fn prepare_sql(backend: sea_orm::DatabaseBackend, sql: &str) -> String {
    if backend != sea_orm::DatabaseBackend::Postgres {
        return sql.to_string();
    }

    let mut result = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut quote = None;
    let mut parameter = 1;

    while let Some(ch) = chars.next() {
        if let Some(active_quote) = quote {
            result.push(ch);
            if ch == active_quote {
                if chars.peek() == Some(&active_quote) {
                    result.push(chars.next().unwrap());
                } else {
                    quote = None;
                }
            }
            continue;
        }

        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                result.push(ch);
            }
            '?' => {
                result.push('$');
                result.push_str(&parameter.to_string());
                parameter += 1;
            }
            _ => result.push(ch),
        }
    }

    result
}

/// Default DB connect (acquire) timeout (seconds).
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
/// Default DB idle timeout (seconds).
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 600;
/// Default max pool connections.
///
/// In WAL mode SQLite allows many concurrent readers alongside a single
/// writer, so a small pool lets read-heavy API/UI traffic run in parallel
/// instead of serialising on one connection. Writers still serialise at the
/// SQLite level; `busy_timeout` (set per connection) absorbs brief overlaps.
/// For Postgres/MySQL the pool is shared by a single server, so a small pool
/// is still appropriate for an embedded-style deployment.
pub const DEFAULT_MAX_CONNECTIONS: u32 = 5;

/// Connect to the database selected by `db_url`'s scheme (SQLite / Postgres / MySQL).
/// URL example: `sqlite:///path/to/db?mode=rwc`, `postgres://user@localhost/ironforge`.
pub async fn connect(db_url: &str) -> Result<DatabaseConnection> {
    connect_with_timeouts(
        db_url,
        DEFAULT_CONNECT_TIMEOUT_SECS,
        DEFAULT_IDLE_TIMEOUT_SECS,
    )
    .await
}

/// Names of every migration this build knows, oldest first. A database that
/// recorded a migration not in this list was written by a newer build.
pub fn known_migration_names() -> Vec<String> {
    migrations::Migrator::migrations()
        .iter()
        .map(|m| m.name().to_string())
        .collect()
}

/// Connect with configurable connect/idle timeouts and the default pool size.
pub async fn connect_with_timeouts(
    db_url: &str,
    connect_secs: u64,
    idle_secs: u64,
) -> Result<DatabaseConnection> {
    connect_with_pool(db_url, connect_secs, idle_secs, DEFAULT_MAX_CONNECTIONS).await
}

/// Connect to the database with full pool control, dispatching on the URL scheme.
///
/// SQLite applies per-connection PRAGMAs (see [`connect_sqlite`]). Postgres/MySQL
/// use their own connect options, gated behind the `db-postgres` / `db-mysql`
/// cargo features so the default binary stays SQLite-only.
pub async fn connect_with_pool(
    db_url: &str,
    connect_secs: u64,
    idle_secs: u64,
    max_connections: u32,
) -> Result<DatabaseConnection> {
    let max_connections = max_connections.max(1);
    let backend = detect_backend(db_url)?;
    tracing::info!(url = %redact_database_url(db_url), ?backend, connect_secs, idle_secs, max_connections, "Connecting to database");

    match backend {
        DbBackend::Sqlite => connect_sqlite(db_url, connect_secs, idle_secs, max_connections).await,
        DbBackend::Postgres => {
            connect_postgres(db_url, connect_secs, idle_secs, max_connections).await
        }
        DbBackend::MySql => connect_mysql(db_url, connect_secs, idle_secs, max_connections).await,
    }
}

/// Connect to SQLite with PRAGMA optimization.
///
/// PRAGMAs are attached to the sqlx [`SqliteConnectOptions`] so they are applied
/// to **every** physical connection the pool opens — including reconnections
/// after an idle timeout. (The previous approach ran the PRAGMAs once after
/// connect, which silently lost per-connection settings such as `foreign_keys`
/// and `busy_timeout` whenever the pool re-established a connection.)
async fn connect_sqlite(
    db_url: &str,
    connect_secs: u64,
    idle_secs: u64,
    max_connections: u32,
) -> Result<DatabaseConnection> {
    // Per-connection options — applied on every connect by sqlx.
    let conn_opts = SqliteConnectOptions::from_str(db_url)
        .with_context(|| format!("invalid sqlite url: {db_url}"))?
        .create_if_missing(true) // honour `?mode=rwc`
        .journal_mode(SqliteJournalMode::Wal) // WAL for reader/writer concurrency
        .synchronous(SqliteSynchronous::Normal) // good balance for WAL
        .busy_timeout(Duration::from_secs(5)) // wait instead of immediate SQLITE_BUSY
        .foreign_keys(true) // enforce FK constraints
        .pragma("cache_size", "-64000") // 64MB page cache
        .pragma("temp_store", "MEMORY") // temp tables in RAM
        .pragma("mmap_size", "268435456"); // 256MB memory-mapped I/O

    // WAL allows concurrent readers; writers serialise (busy_timeout absorbs
    // brief overlaps). Keep min_connections low to stay light on idle.
    let pool = SqlitePoolOptions::new()
        .max_connections(max_connections)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(connect_secs))
        .idle_timeout(Duration::from_secs(idle_secs))
        .connect_with(conn_opts)
        .await
        .with_context(|| format!("failed to connect to database: {db_url}"))?;

    tracing::info!("Applied SQLite PRAGMAs via per-connection options");
    Ok(SqlxSqliteConnector::from_sqlx_sqlite_pool(pool))
}

/// Connect to PostgreSQL. The sqlx Postgres driver is always linked (SeaORM's
/// default features include it), so no cargo feature gate is required.
async fn connect_postgres(
    db_url: &str,
    connect_secs: u64,
    idle_secs: u64,
    max_connections: u32,
) -> Result<DatabaseConnection> {
    use sea_orm::sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use sea_orm::SqlxPostgresConnector;

    let conn_opts = PgConnectOptions::from_str(db_url)
        .with_context(|| format!("invalid postgres url: {}", redact_database_url(db_url)))?;
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(connect_secs))
        .idle_timeout(Duration::from_secs(idle_secs))
        .connect_with(conn_opts)
        .await
        .with_context(|| {
            format!(
                "failed to connect to postgres: {}",
                redact_database_url(db_url)
            )
        })?;
    tracing::info!("Connected to PostgreSQL");
    Ok(SqlxPostgresConnector::from_sqlx_postgres_pool(pool))
}

/// Connect to MySQL / MariaDB. The sqlx MySQL driver is always linked (SeaORM's
/// default features include it), so no cargo feature gate is required.
async fn connect_mysql(
    db_url: &str,
    connect_secs: u64,
    idle_secs: u64,
    max_connections: u32,
) -> Result<DatabaseConnection> {
    use sea_orm::sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};
    use sea_orm::SqlxMySqlConnector;

    let conn_opts = MySqlConnectOptions::from_str(db_url)
        .with_context(|| format!("invalid mysql url: {}", redact_database_url(db_url)))?;
    let pool = MySqlPoolOptions::new()
        .max_connections(max_connections)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(connect_secs))
        .idle_timeout(Duration::from_secs(idle_secs))
        .connect_with(conn_opts)
        .await
        .with_context(|| {
            format!(
                "failed to connect to mysql: {}",
                redact_database_url(db_url)
            )
        })?;
    tracing::info!("Connected to MySQL");
    Ok(SqlxMySqlConnector::from_sqlx_mysql_pool(pool))
}

/// Run all pending migrations.
pub async fn run_migrations(db: &DatabaseConnection) -> Result<()> {
    tracing::info!("Running database migrations");
    migrations::Migrator::up(db, None)
        .await
        .context("migration failed")?;
    Ok(())
}

/// Rebuild full-text search indexes from the main tables.
///
/// * **SQLite** — the FTS5 tables are independent virtual tables, so we
///   `DELETE` + re-`INSERT` from the source rows (mirroring the original FTS5
///   `rebuild` command).
/// * **Postgres / MySQL** — the FTS columns/tables are maintained
///   automatically (generated `tsvector` column / `FULLTEXT` index), so a
///   manual rebuild is unnecessary; we just refresh statistics.
pub async fn rebuild_fts_indexes(db: &DatabaseConnection) -> Result<()> {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

    let backend = db.get_database_backend();
    tracing::info!(?backend, "Rebuilding FTS indexes...");

    match backend {
        DatabaseBackend::Sqlite => {
            tracing::info!("  Rebuilding repos_fts...");
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                "DELETE FROM repos_fts",
                [],
            ))
            .await?;
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                "INSERT INTO repos_fts(rowid, name, description) SELECT id, name, description FROM repositories WHERE deleted_at IS NULL",
                [],
            )).await?;

            tracing::info!("  Rebuilding issues_fts...");
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                "DELETE FROM issues_fts",
                [],
            ))
            .await?;
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                "INSERT INTO issues_fts(rowid, title, body) SELECT id, title, COALESCE(body, '') FROM issues",
                [],
            )).await?;

            tracing::info!("  Rebuilding wiki_pages_fts...");
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                "DELETE FROM wiki_pages_fts",
                [],
            ))
            .await?;
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                "INSERT INTO wiki_pages_fts(rowid, title, content) SELECT id, title, content FROM wiki_pages",
                [],
            )).await?;

            tracing::info!("FTS5 indexes rebuilt successfully");
        }
        DatabaseBackend::Postgres => {
            for t in ["repos_fts", "issues_fts", "wiki_pages_fts"] {
                db.execute_raw(Statement::from_string(backend, format!("ANALYZE {t}")))
                    .await?;
            }
            tracing::info!(
                "Postgres FTS columns are generated and self-maintaining; statistics refreshed."
            );
        }
        DatabaseBackend::MySql => {
            db.execute_raw(Statement::from_string(
                backend,
                "OPTIMIZE TABLE repos_fts, issues_fts, wiki_pages_fts",
            ))
            .await?;
            tracing::info!("MySQL FULLTEXT indexes optimized.");
        }
        _ => {
            tracing::warn!(?backend, "skipping FTS rebuild for an unsupported backend");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

    #[test]
    fn database_urls_are_redacted_before_diagnostics() {
        assert_eq!(
            redact_database_url(
                "postgres://ironforge:super-secret@db.internal:5432/ironforge?sslmode=require"
            ),
            "postgres://ironforge:***@db.internal:5432/ironforge?sslmode=require"
        );
        assert_eq!(
            redact_database_url("mysql://root:p%40ss%3Aword@127.0.0.1:3306/ironforge"),
            "mysql://root:***@127.0.0.1:3306/ironforge"
        );
        assert_eq!(
            redact_database_url("postgres://ironforge@db.internal/ironforge"),
            "postgres://ironforge@db.internal/ironforge"
        );
        assert_eq!(
            redact_database_url("sqlite:///tmp/ironforge.db?mode=rwc"),
            "sqlite:///tmp/ironforge.db?mode=rwc"
        );

        let error = detect_backend("custom://root:top-secret@db/ironforge")
            .expect_err("unsupported scheme")
            .to_string();
        assert!(!error.contains("top-secret"));
        assert!(error.contains("root:***@db"));
    }

    #[test]
    fn postgres_raw_sql_placeholders_are_numbered() {
        assert_eq!(
            prepare_sql(
                DatabaseBackend::Postgres,
                "SELECT '?' AS literal, id FROM t WHERE a = ? AND b = ?"
            ),
            "SELECT '?' AS literal, id FROM t WHERE a = $1 AND b = $2"
        );
        assert_eq!(
            prepare_sql(DatabaseBackend::MySql, "SELECT * FROM t WHERE id = ?"),
            "SELECT * FROM t WHERE id = ?"
        );
    }

    /// Regression guard: every connection handed out by the pool must have the
    /// per-connection PRAGMAs applied. A `connect()` that loses `foreign_keys`
    /// (e.g. by running PRAGMAs once instead of per-connection) silently
    /// disables FK enforcement — this asserts it stays on.
    #[tokio::test]
    async fn connect_applies_per_connection_pragmas() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("ironforge_pragma_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}?mode=rwc", path.display());

        let db = connect(&url).await.expect("connect");

        let row = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "PRAGMA foreign_keys".to_string(),
            ))
            .await
            .expect("query foreign_keys")
            .expect("one row");
        let fk: i32 = row.try_get_by_index(0).expect("fk value");
        assert_eq!(fk, 1, "foreign_keys must be ON for every connection");

        let row = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "PRAGMA journal_mode".to_string(),
            ))
            .await
            .expect("query journal_mode")
            .expect("one row");
        let mode: String = row.try_get_by_index(0).expect("journal mode value");
        assert_eq!(mode.to_lowercase(), "wal", "journal_mode must be WAL");

        let _ = std::fs::remove_file(&path);
    }

    /// Pin a WAL snapshot, then advance it on a second connection. A write
    /// from the stale reader returns SQLITE_BUSY_SNAPSHOT without a timing race.
    #[tokio::test]
    async fn sqlite_busy_recognizes_returning_and_plain_writes() {
        use sea_orm::TransactionTrait;

        let path = std::env::temp_dir().join(format!("ironforge-busy-{}.db", uuid::Uuid::new_v4()));
        let db = connect_with_pool(&format!("sqlite://{}?mode=rwc", path.display()), 5, 60, 2)
            .await
            .unwrap();
        let sql = |text: &str| Statement::from_string(DatabaseBackend::Sqlite, text.to_owned());
        db.execute_raw(sql("CREATE TABLE t (id INTEGER PRIMARY KEY)"))
            .await
            .unwrap();

        for returning in [false, true] {
            let reader = db.begin().await.unwrap();
            reader
                .query_one_raw(sql("SELECT COUNT(*) FROM t"))
                .await
                .unwrap();
            db.execute_raw(sql("INSERT INTO t DEFAULT VALUES"))
                .await
                .unwrap();
            let err = if returning {
                reader
                    .query_one_raw(sql("INSERT INTO t DEFAULT VALUES RETURNING id"))
                    .await
                    .unwrap_err()
            } else {
                reader
                    .execute_raw(sql("INSERT INTO t DEFAULT VALUES"))
                    .await
                    .unwrap_err()
            };
            reader.rollback().await.unwrap();
            assert!(is_sqlite_busy(&err), "returning={returning}: {err:?}");
        }

        let duplicate = db
            .query_one_raw(sql("INSERT INTO t VALUES (1) RETURNING id"))
            .await
            .unwrap_err();
        assert!(!is_sqlite_busy(&duplicate));
        db.close().await.unwrap();
        std::fs::remove_file(path).unwrap();
    }

    /// Stands in for a load test: hammer the multi-connection pool with
    /// concurrent writers and readers and assert nothing errors and no write
    /// is lost. Proves WAL + per-connection busy_timeout safely absorb the
    /// write contention enabled by `max_connections > 1`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_reads_and_writes_do_not_error() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "ironforge_concurrency_test_{}.db",
            std::process::id()
        ));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
        let url = format!("sqlite://{}?mode=rwc", path.display());

        let db = connect(&url).await.expect("connect");
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER NOT NULL)".to_string(),
        ))
        .await
        .expect("create table");

        const TASKS: i64 = 32;
        let mut handles = Vec::new();
        for n in 0..TASKS {
            let db = db.clone();
            handles.push(tokio::spawn(async move {
                // Write
                db.execute_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    format!("INSERT INTO t (n) VALUES ({n})"),
                ))
                .await
                .expect("concurrent insert should not error");
                // Read
                db.query_one_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    "SELECT COUNT(*) FROM t".to_string(),
                ))
                .await
                .expect("concurrent read should not error");
            }));
        }
        for h in handles {
            h.await.expect("task panicked");
        }

        let row = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT COUNT(*) FROM t".to_string(),
            ))
            .await
            .expect("final count")
            .expect("one row");
        let count: i64 = row.try_get_by_index(0).expect("count value");
        assert_eq!(count, TASKS, "every concurrent write must be persisted");

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }
}

/// Regression guard for the singular/plural table-name class of bug.
///
/// Migrations that declare `#[derive(Iden)] enum Thing { Table }` create a
/// **singular** table name (`thing`), while the SeaORM entity maps to
/// `#[sea_orm(table_name = "things")]`. When the two drift, every query for
/// that entity fails at runtime with `no such table`, and the failure is
/// invisible until the feature is exercised — `mirrors` shipped broken this
/// way and the periodic mirror task logged `no such table: mirrors` on every
/// tick.
///
/// This asserts that a freshly migrated database contains a table for every
/// declared entity, so any new mismatch fails here instead of in production.
#[cfg(test)]
mod table_name_tests {
    use super::*;
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

    /// Collect every `#[sea_orm(table_name = "...")]` declared in the entity
    /// layer by scanning the source files.
    ///
    /// Scanning the directory (rather than keeping a hand-maintained list)
    /// means a newly added entity is covered automatically — the earlier
    /// constant silently missed new entities, which is exactly how the
    /// `mirrors` mismatch shipped.
    fn declared_entity_tables() -> Vec<String> {
        let entities_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/entities");
        let mut tables = Vec::new();
        for entry in std::fs::read_dir(&entities_dir).expect("read entities dir") {
            let entry = entry.expect("entity dir entry");
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read entity source");
            for line in source.lines() {
                let Some(rest) = line.split("table_name = \"").nth(1) else {
                    continue;
                };
                let Some(name) = rest.split('\"').next() else {
                    continue;
                };
                if !name.is_empty() {
                    tables.push(name.to_string());
                }
            }
        }
        tables.sort();
        tables.dedup();
        tables
    }

    #[tokio::test]
    async fn every_entity_table_exists_after_fresh_migration() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "ironforge_table_names_test_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}?mode=rwc", path.display());

        let db = connect(&url).await.expect("connect");
        run_migrations(&db).await.expect("run migrations");

        let rows = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT name FROM sqlite_master WHERE type = 'table'".to_string(),
            ))
            .await
            .expect("list tables");

        let existing: std::collections::HashSet<String> = rows
            .iter()
            .filter_map(|row| row.try_get_by_index::<String>(0).ok())
            .collect();

        let declared = declared_entity_tables();
        let missing: Vec<&String> = declared
            .iter()
            .filter(|table| !existing.contains(*table))
            .collect();

        // The scan must actually find entities; otherwise it would pass
        // vacuously if the directory layout ever changes.
        assert!(
            declared.len() > 50,
            "entity scan found only {} table(s); check the entities directory path",
            declared.len()
        );

        assert!(
            missing.is_empty(),
            "entities declare tables that the migrations never created \
             (queries would fail with `no such table`): {missing:?}"
        );

        let _ = std::fs::remove_file(&path);
    }
}

/// Regression: a soft-deleted repository must not keep its name reserved.
///
/// `repo_ops::find_by_owner_and_name` filters `deleted_at IS NULL`, so it
/// reports the name as free — but the original `UNIQUE (owner_id, name)` still
/// rejected the insert. The partial index only covers live rows, so recreating
/// works while duplicate live names stay rejected.
#[cfg(test)]
mod soft_delete_tests {
    use super::*;
    use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseBackend, Statement};

    /// Insert a user with plain SQL. Some tests here run on a schema migrated
    /// only part of the way, where the `user` entity (which names every current
    /// column) cannot be used.
    async fn owner(db: &DatabaseConnection, name: &str) -> i64 {
        let now = chrono::Utc::now().to_rfc3339();
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "INSERT INTO users \
             (username, email, password_hash, display_name, is_admin, is_active, created_at, updated_at) \
             VALUES (?, ?, 'unused', ?, 0, 1, ?, ?)",
            [
                name.into(),
                format!("{name}@example.com").into(),
                name.into(),
                now.clone().into(),
                now.into(),
            ],
        ))
        .await
        .expect("insert user");
        db.query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT id FROM users WHERE username = ?",
            [name.into()],
        ))
        .await
        .expect("select user")
        .expect("user row")
        .try_get_by_index::<i64>(0)
        .expect("user id")
    }

    /// Insert a repository through raw SQL, naming only the columns that exist
    /// at the migration anchor these tests stop at.
    ///
    /// The entity would name every column it knows about, including ones added
    /// by later migrations — which is precisely the schema state this helper
    /// must be able to write to.
    async fn repository(db: &DatabaseConnection, owner_id: i64, name: &str) -> i64 {
        let now = chrono::Utc::now();
        db.query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "INSERT INTO repositories \
             (owner_id, name, default_branch, is_private, stars_count, forks_count, created_at, updated_at) \
             VALUES (?, ?, 'main', 0, 0, 0, ?, ?) RETURNING id",
            [
                owner_id.into(),
                name.into(),
                now.into(),
                now.into(),
            ],
        ))
        .await
        .expect("insert repository")
        .expect("repository row")
        .try_get_by_index::<i64>(0)
        .expect("repository id")
    }

    /// Raw SQL for the same reason as [`repository`]: this writes into the
    /// schema as it existed at the anchor migration.
    async fn org_repository(
        db: &DatabaseConnection,
        owner_id: i64,
        org_id: i64,
        name: &str,
    ) -> Result<i64, sea_orm::DbErr> {
        let now = chrono::Utc::now();
        let row = db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "INSERT INTO repositories \
                 (owner_id, org_id, name, default_branch, is_private, stars_count, forks_count, created_at, updated_at) \
                 VALUES (?, ?, ?, 'main', 0, 0, 0, ?, ?) RETURNING id",
                [
                    owner_id.into(),
                    org_id.into(),
                    name.into(),
                    now.into(),
                    now.into(),
                ],
            ))
            .await?;
        row.ok_or_else(|| sea_orm::DbErr::RecordNotInserted)?
            .try_get_by_index::<i64>(0)
    }

    /// Uniqueness is per namespace: a user's personal repositories, and each
    /// organization's repositories. `owner_id` of an org repo is only whoever
    /// created it, so it must play no part in the org's uniqueness.
    #[tokio::test]
    async fn repository_names_are_unique_per_namespace() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "ironforge_namespace_test_{}.db",
            std::process::id()
        ));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
        let db = connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .expect("connect");
        run_migrations(&db).await.expect("run migrations");

        let alice = owner(&db, "ns-alice").await;
        let bob = owner(&db, "ns-bob").await;

        // Personal and org repos of one name coexist for the same user, and the
        // same name may exist in several orgs.
        repository(&db, alice, "shared").await;
        org_repository(&db, alice, 1, "shared")
            .await
            .expect("org 1");
        org_repository(&db, alice, 2, "shared")
            .await
            .expect("org 2");

        // A different member must not create a duplicate inside org 1 ...
        assert!(
            org_repository(&db, bob, 1, "shared").await.is_err(),
            "two members must not both own org 1's 'shared'"
        );
        // ... nor a second personal repo of the same name.
        let duplicate_personal = crate::entities::repository::ActiveModel {
            owner_id: sea_orm::Set(alice),
            name: sea_orm::Set("shared".to_string()),
            default_branch: sea_orm::Set("main".to_string()),
            is_private: sea_orm::Set(false),
            stars_count: sea_orm::Set(0),
            forks_count: sea_orm::Set(0),
            created_at: sea_orm::Set(chrono::Utc::now()),
            updated_at: sea_orm::Set(chrono::Utc::now()),
            ..Default::default()
        };
        assert!(duplicate_personal.insert(&db).await.is_err());

        // Soft-deleting frees the name in that namespace only.
        let org_one = crate::ops::repo_ops::find_by_org_and_name(&db, 1, "shared")
            .await
            .unwrap()
            .expect("org repo")
            .id;
        crate::ops::repo_ops::soft_delete(&db, org_one)
            .await
            .unwrap();
        org_repository(&db, bob, 1, "shared")
            .await
            .expect("name is reusable after a soft delete");

        // The personal lookup never returns an org repo, and vice versa.
        let personal = crate::ops::repo_ops::find_by_owner_and_name(&db, alice, "shared")
            .await
            .unwrap()
            .expect("personal");
        assert_eq!(personal.org_id, None);
        let org = crate::ops::repo_ops::find_by_org_and_name(&db, 1, "shared")
            .await
            .unwrap()
            .expect("org");
        assert_eq!(org.org_id, Some(1));
        assert_eq!(org.owner_id, bob);
        org_repository(&db, alice, 3, "only-in-org").await.unwrap();
        assert!(
            crate::ops::repo_ops::find_by_owner_and_name(&db, alice, "only-in-org")
                .await
                .unwrap()
                .is_none(),
            "an org repo must not resolve in its creator's personal namespace"
        );
        let (personal_list, total) =
            crate::ops::repo_ops::list_by_owner_paginated(&db, alice, 0, 50)
                .await
                .unwrap();
        assert_eq!(total, 1);
        assert!(personal_list.iter().all(|r| r.org_id.is_none()));

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }

    /// Databases that already hold duplicate org repos (created by different
    /// members before this fix) must stop the migration with a readable list,
    /// not have a repository silently dropped or the index half-created.
    #[tokio::test]
    async fn migration_refuses_to_run_over_existing_duplicates() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "ironforge_dup_migration_test_{}.db",
            std::process::id()
        ));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
        let db = connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .expect("connect");

        let before = migrations::Migrator::migrations()
            .iter()
            .position(|m| m.name() == "m20261015_000004_hash_runner_tokens")
            .expect("anchor migration")
            + 1;
        migrations::Migrator::up(&db, Some(before as u32))
            .await
            .expect("pre-schema");

        let alice = owner(&db, "dup-alice").await;
        let bob = owner(&db, "dup-bob").await;
        org_repository(&db, alice, 7, "twin").await.expect("first");
        // Allowed by the old (owner_id, name) key.
        let second = org_repository(&db, bob, 7, "twin").await.expect("second");

        let error = migrations::Migrator::up(&db, None)
            .await
            .expect_err("must refuse");
        let message = error.to_string();
        assert!(message.contains("duplicate live repositories"), "{message}");
        assert!(message.contains("'twin'"), "{message}");
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'uq_repositories_org_name_live'"
            )
            .await,
            0,
            "no index may be half-created"
        );
        assert_eq!(
            scalar(&db, "SELECT COUNT(*) FROM repositories").await,
            2,
            "nothing dropped"
        );

        // The operator resolves it; the migration then goes through. Raw SQL
        // again: the schema at this point still lacks columns later migrations
        // add, and the entity would name all of them.
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "UPDATE repositories SET deleted_at = ? WHERE id = ?",
            [chrono::Utc::now().into(), second.into()],
        ))
        .await
        .expect("soft delete the duplicate");
        migrations::Migrator::up(&db, None)
            .await
            .expect("migrates once resolved");
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'uq_repositories_org_name_live'"
            )
            .await,
            1
        );

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }

    async fn scalar(db: &DatabaseConnection, sql: &str) -> i64 {
        db.query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            sql.to_string(),
        ))
        .await
        .expect("query")
        .and_then(|row| row.try_get_by_index::<i64>(0).ok())
        .unwrap_or(-1)
    }

    /// Regression for a data-loss bug in `m20261015_000002`: the SQLite rebuild
    /// ran `PRAGMA foreign_keys = OFF` inside a transaction (a silent no-op), so
    /// `DROP TABLE repositories` cascaded into every child table and deleted
    /// stars, labels, releases, secrets, ... on upgrade. It also dropped the
    /// `repos_fts_*` triggers.
    ///
    /// This builds a database at the schema *before* the migration, seeds child
    /// rows, upgrades, and asserts nothing was lost.
    #[tokio::test]
    async fn upgrade_keeps_child_rows_triggers_and_foreign_keys() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("ironforge_upgrade_test_{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let db = connect(&url).await.expect("connect");

        // Bring the database to the state just before the rebuild migration.
        let migrations = migrations::Migrator::migrations();
        let before = migrations
            .iter()
            .position(|m| m.name() == "m20261015_000001_rename_mirror_plural")
            .expect("anchor migration")
            + 1;
        migrations::Migrator::up(&db, Some(before as u32))
            .await
            .expect("migrate to pre-rebuild schema");
        assert!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'uq_repositories_%'"
            )
            .await
                == 0,
            "test must start from the pre-rebuild schema"
        );

        let owner_id = owner(&db, "upgrade-owner").await;
        let repo_id = repository(&db, owner_id, "kept").await;
        for sql in [
            format!("INSERT INTO repo_stars (repo_id, user_id, created_at) VALUES ({repo_id}, {owner_id}, datetime('now'))"),
            format!("INSERT INTO labels (repo_id, name, color, created_at, updated_at) VALUES ({repo_id}, 'bug', 'ff0000', datetime('now'), datetime('now'))"),
        ] {
            db.execute_unprepared(&sql).await.expect("seed child row");
        }
        let triggers_before = scalar(
            &db,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'repositories'",
        )
        .await;
        assert!(triggers_before >= 3, "expected the repos_fts triggers");

        // Upgrade through the named namespace-index migration, which supplies
        // the indexes checked below. Later migrations may be forward-only.
        let target = migrations
            .iter()
            .position(|m| m.name() == "m20261022_000001_scope_repo_names_by_namespace")
            .expect("namespace index migration");
        let target_steps = target + 1 - before;
        migrations::Migrator::up(&db, Some(target_steps as u32))
            .await
            .expect("upgrade");

        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM repositories").await, 1);
        assert_eq!(
            scalar(&db, "SELECT COUNT(*) FROM repo_stars").await,
            1,
            "upgrade cascade-deleted repo_stars"
        );
        assert_eq!(
            scalar(&db, "SELECT COUNT(*) FROM labels").await,
            1,
            "upgrade cascade-deleted labels"
        );
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'repositories'"
            )
            .await,
            triggers_before,
            "repositories triggers must survive the rebuild"
        );
        for index in [
            "uq_repositories_personal_name_live",
            "uq_repositories_org_name_live",
            "idx_repositories_org_id",
            "idx_repositories_origin_repo_id",
        ] {
            assert_eq!(
                scalar(
                    &db,
                    &format!("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = '{index}'")
                )
                .await,
                1,
                "index {index} missing after rebuild"
            );
        }

        // The FTS trigger must still follow updates.
        db.execute_unprepared("UPDATE repositories SET name = 'renamedkept' WHERE id = 1")
            .await
            .expect("rename");
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM repos_fts WHERE repos_fts MATCH 'renamedkept'"
            )
            .await,
            1,
            "repos_fts trigger stopped following updates"
        );

        // Foreign-key enforcement must be back on for every pooled connection,
        // not just the one the migration used.
        for _ in 0..8 {
            assert_eq!(scalar(&db, "PRAGMA foreign_keys").await, 1);
        }

        // Rolling the post-anchor migrations back must also keep the data (the
        // `down` path rebuilds the table too) and restore the full unique
        // constraint; re-applying must then succeed again.
        //
        // Return to the same pre-rebuild schema even as migrations are appended.
        let rollback_steps = target + 1 - before;
        migrations::Migrator::down(&db, Some(rollback_steps as u32))
            .await
            .expect("downgrade");
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM repo_stars").await, 1);
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM labels").await, 1);
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'uq_repositories_%'"
            )
            .await,
            0
        );
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'repositories'"
            )
            .await,
            triggers_before
        );
        migrations::Migrator::up(&db, Some(target_steps as u32))
            .await
            .expect("re-upgrade");
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM repo_stars").await, 1);
        assert_eq!(scalar(&db, "PRAGMA foreign_keys").await, 1);

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }

    #[tokio::test]
    async fn soft_deleted_repository_name_can_be_reused() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "ironforge_soft_delete_test_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}?mode=rwc", path.display());

        let db = connect(&url).await.expect("connect");
        run_migrations(&db).await.expect("run migrations");

        // The partial index must exist after migration.
        let index = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT group_concat(name) FROM (SELECT name FROM sqlite_master WHERE type = 'index' AND name LIKE 'uq_repositories_%' ORDER BY name)",
            ))
            .await
            .expect("query index")
            .and_then(|row| row.try_get_by_index::<String>(0).ok());
        assert_eq!(
            index.as_deref(),
            Some("uq_repositories_org_name_live,uq_repositories_personal_name_live"),
            "uniqueness must be split per namespace"
        );

        // The rebuild must preserve every column the entity declares, and the
        // `ON DELETE CASCADE` clause that the copy would otherwise drop.
        let ddl = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'repositories'",
            ))
            .await
            .expect("query table")
            .and_then(|row| row.try_get_by_index::<String>(0).ok())
            .expect("repositories DDL");
        for column in [
            "id",
            "owner_id",
            "name",
            "description",
            "is_private",
            "default_branch",
            "fork_id",
            "stars_count",
            "forks_count",
            "created_at",
            "updated_at",
            "org_id",
            "deleted_at",
            "origin_repo_id",
        ] {
            assert!(
                ddl.contains(column),
                "rebuild dropped column {column}: {ddl}"
            );
        }
        assert!(
            ddl.to_uppercase().contains("ON DELETE CASCADE"),
            "rebuild must preserve the owner foreign-key cascade: {ddl}"
        );

        let owner_id = owner(&db, "softdelete-owner").await;

        // Create, soft-delete, then recreate under the same name.
        let first = repository(&db, owner_id, "reusable").await;
        crate::ops::repo_ops::soft_delete(&db, first)
            .await
            .expect("soft delete");
        let second = repository(&db, owner_id, "reusable").await;
        assert_ne!(first, second, "recreating must produce a new row");

        // Two live rows with the same name must still be rejected.
        let duplicate = crate::entities::repository::ActiveModel {
            owner_id: sea_orm::Set(owner_id),
            name: sea_orm::Set("reusable".to_string()),
            default_branch: sea_orm::Set("main".to_string()),
            is_private: sea_orm::Set(false),
            stars_count: sea_orm::Set(0),
            forks_count: sea_orm::Set(0),
            created_at: sea_orm::Set(chrono::Utc::now()),
            updated_at: sea_orm::Set(chrono::Utc::now()),
            ..Default::default()
        };
        assert!(
            duplicate.insert(&db).await.is_err(),
            "two live repositories with the same owner+name must be rejected"
        );

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }
}
/// Regression: hashing runner tokens broke already-registered runners.
///
/// `find_by_token` now hashes the presented value, but rows written before the
/// change still held the plaintext token, so an existing runner could no longer
/// authenticate. The `m20261015_000004_hash_runner_tokens` migration rewrites
/// those rows in place.
#[cfg(test)]
mod runner_token_migration_tests {
    use super::*;
    use sea_orm::ActiveModelTrait;
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    use sea_orm_migration::{MigrationTrait, SchemaManager};

    #[tokio::test]
    async fn migration_hashes_existing_plaintext_tokens() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "ironforge_runner_token_test_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}?mode=rwc", path.display());

        let db = connect(&url).await.expect("connect");
        run_migrations(&db).await.expect("run migrations");

        // Simulate a row written by the pre-hashing code: plaintext token.
        // The ORM is used so the timestamp columns get the encoding SeaORM
        // expects on read (a raw INSERT with `chrono::to_string()` would store a
        // format it cannot decode back).
        let plaintext = "0123456789abcdef0123456789abcdef";
        let now = chrono::Utc::now();
        let inserted = crate::entities::runner::ActiveModel {
            id: sea_orm::NotSet,
            name: sea_orm::Set("legacy-runner".to_string()),
            token: sea_orm::Set(plaintext.to_string()),
            status: sea_orm::Set("offline".to_string()),
            labels: sea_orm::Set("[]".to_string()),
            last_seen_at: sea_orm::Set(now),
            version: sea_orm::Set(None),
            os: sea_orm::Set(None),
            arch: sea_orm::Set(None),
            created_at: sea_orm::Set(now),
            updated_at: sea_orm::Set(now),
        }
        .insert(&db)
        .await
        .expect("insert legacy runner row");
        // The row must start as plaintext, otherwise the test proves nothing.
        assert_eq!(inserted.token, plaintext);

        // Re-run the migration so it sees the plaintext row.
        crate::migrations::m20261015_000004_hash_runner_tokens::Migration
            .up(&SchemaManager::new(&db))
            .await
            .expect("run token-hashing migration");

        let stored: String = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT token FROM runners WHERE name = 'legacy-runner'".to_string(),
            ))
            .await
            .expect("query token")
            .and_then(|row| row.try_get_by_index::<String>(0).ok())
            .expect("token row");

        assert_eq!(stored.len(), 64, "stored value must be a sha-256 digest");
        assert_ne!(stored, plaintext, "the plaintext must no longer be stored");
        assert_eq!(
            stored,
            crate::ops::runner_ops::hash_token(plaintext),
            "the digest must match what lookup hashes to"
        );

        // The whole point: the old plaintext still authenticates.
        let found = crate::ops::runner_ops::find_by_token(&db, plaintext)
            .await
            .expect("lookup")
            .expect("legacy runner must still be found");
        assert_eq!(found.name, "legacy-runner");

        // Re-running the migration must be a no-op.
        crate::migrations::m20261015_000004_hash_runner_tokens::Migration
            .up(&SchemaManager::new(&db))
            .await
            .expect("second run");
        let after: String = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT token FROM runners WHERE name = 'legacy-runner'".to_string(),
            ))
            .await
            .expect("query token again")
            .and_then(|row| row.try_get_by_index::<String>(0).ok())
            .expect("token row");
        assert_eq!(after, stored, "re-running must not hash a digest again");

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }
}

/// Insert the first row of a write transaction and leave it open so the caller
/// can add related writes before committing. A busy SQLite insert rolls back
/// and retries on a fresh transaction before any related writes begin.
pub async fn insert_in_transaction<A>(
    db: &DatabaseConnection,
    model: A,
) -> std::result::Result<
    (
        sea_orm::DatabaseTransaction,
        <A::Entity as sea_orm::EntityTrait>::Model,
    ),
    sea_orm::DbErr,
>
where
    A: sea_orm::ActiveModelTrait + sea_orm::ActiveModelBehavior + Send,
    <A::Entity as sea_orm::EntityTrait>::Model: sea_orm::IntoActiveModel<A>,
{
    use sea_orm::TransactionTrait;

    let sqlite = db.get_database_backend() == sea_orm::DatabaseBackend::Sqlite;
    let mut attempts = 0;
    loop {
        let tx = db.begin().await?;
        match model.clone().insert(&tx).await {
            Ok(row) => return Ok((tx, row)),
            Err(error) if sqlite && attempts < 50 && is_sqlite_busy(&error) => {
                tx.rollback().await?;
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// SQLite may return BUSY immediately for a deferred write transaction even
/// with a busy timeout. Only retry before any application mutation has run.
pub fn is_sqlite_busy(error: &sea_orm::DbErr) -> bool {
    match error {
        // SeaORM fetches rows for INSERT ... RETURNING and reports a
        // failed write as Query. Both paths can hit SQLITE_BUSY_SNAPSHOT.
        sea_orm::DbErr::Exec(sea_orm::RuntimeErr::SqlxError(error))
        | sea_orm::DbErr::Query(sea_orm::RuntimeErr::SqlxError(error)) => {
            let sea_orm::sqlx::Error::Database(db) = error.as_ref() else {
                return false;
            };
            // Only SQLite encodes the primary result in the low byte.
            if db
                .try_downcast_ref::<sea_orm::sqlx::sqlite::SqliteError>()
                .is_none()
            {
                return false;
            }
            db.code()
                .and_then(|c| c.parse::<u32>().ok())
                .is_some_and(|c| c & 0xff == 5)
        }
        _ => false,
    }
}
