//! Search filters, ordering and paging on a server database.
//!
//! The SQLite HTTP tests prove the contract; this proves the SQL the three
//! backends actually accept. The parts that differ per backend are the ones
//! worth pinning here: the FTS predicate, the `CAST(... AS TEXT)` date
//! comparison (binding a date string straight to a `timestamptz` fails on
//! PostgreSQL), `ESCAPE '!'` in a `LIKE`, and the unique tie-breaker that makes
//! paging total on MySQL's whole-second timestamps.
//!
//! Run with:
//! `IRONFORGE_TEST_DATABASE_URL=... cargo test -p rg-core --test multi_backend_search -- --ignored`

use sea_orm::{ConnectionTrait, NotSet, Set, Statement, Value};

use rg_core::search::filters::{Kind, SearchFilters};
use rg_core::search::service::search;

static SETUP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn connect_and_migrate() -> sea_orm::DatabaseConnection {
    let database_url = std::env::var("IRONFORGE_TEST_DATABASE_URL")
        .expect("IRONFORGE_TEST_DATABASE_URL must be set");
    let _guard = SETUP_LOCK.lock().await;
    let db = rg_db::connect_with_pool(&database_url, 15, 60, 2)
        .await
        .expect("connect to test database");
    rg_db::run_migrations(&db).await.expect("run migrations");
    db
}

struct Fixture {
    user: rg_db::entities::user::Model,
    repo: rg_db::entities::repository::Model,
    repo_name: String,
    needle: String,
}

async fn fixture(db: &sea_orm::DatabaseConnection, suffix: &str) -> Fixture {
    let username = format!("ssearch{suffix}");
    let repo_name = format!("ssearchrepo{suffix}");
    let needle = format!("ssearchneedle{suffix}");
    let user = rg_db::ops::user_ops::create_user(
        db,
        &username,
        &format!("{username}@example.invalid"),
        "unused",
        "Search Fixture",
    )
    .await
    .expect("create user");
    let now = chrono::Utc::now();
    let repo = rg_db::ops::repo_ops::create(
        db,
        rg_db::entities::repository::ActiveModel {
            id: NotSet,
            owner_id: Set(user.id),
            name: Set(repo_name.clone()),
            description: Set(Some(format!("{needle} repository"))),
            is_private: Set(false),
            default_branch: Set("main".to_string()),
            fork_id: Set(None),
            stars_count: Set(0),
            forks_count: Set(0),
            org_id: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            deleted_at: Set(None),
            origin_repo_id: Set(None),
            is_template: Set(false),
            ..Default::default()
        },
    )
    .await
    .expect("create repository");
    Fixture {
        user,
        repo,
        repo_name,
        needle,
    }
}

async fn issue(
    db: &sea_orm::DatabaseConnection,
    fixture: &Fixture,
    number: i64,
    title: &str,
    state: &str,
    created_at: chrono::DateTime<chrono::Utc>,
) -> rg_db::entities::issue::Model {
    rg_db::ops::issue_ops::create(
        db,
        rg_db::entities::issue::ActiveModel {
            id: NotSet,
            repo_id: Set(fixture.repo.id),
            number: Set(number),
            title: Set(title.to_string()),
            body: Set(Some(fixture.needle.clone())),
            state: Set(state.to_string()),
            author_id: Set(fixture.user.id),
            assignee_id: Set(None),
            milestone_id: Set(None),
            labels: Set(None),
            created_at: Set(created_at),
            updated_at: Set(created_at),
            closed_at: Set(None),
            deleted_at: Set(None),
            is_pinned: Set(false),
            is_locked: Set(false),
            lock_reason: Set(None),
            original_repo_id: Set(None),
            original_number: Set(None),
            issue_type: Set(None),
        },
    )
    .await
    .expect("create issue")
}

#[tokio::test]
#[ignore = "requires IRONFORGE_TEST_DATABASE_URL pointing at a disposable database"]
async fn search_filters_ordering_and_paging_work_on_the_server_database() {
    let db = connect_and_migrate().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let suffix = &suffix[..10];
    let fixture = fixture(&db, suffix).await;

    // Repository filters are evaluated by the database before counting or paging.
    let backend = db.get_database_backend();
    db.execute_raw(Statement::from_sql_and_values(
        backend,
        rg_db::prepare_sql(
            backend,
            "UPDATE repositories SET stars_count = ?, topics = ? WHERE id = ?",
        ),
        [
            Value::from(7_i64),
            Value::from("[\"rust_lang\",\"tools\"]"),
            Value::from(fixture.repo.id),
        ],
    ))
    .await
    .unwrap();
    db.execute_raw(Statement::from_sql_and_values(backend,
        rg_db::prepare_sql(backend, "INSERT INTO code_fts (repo_id, file_path, file_name, content, language) VALUES (?, ?, ?, ?, ?)"),
        [Value::from(fixture.repo.id), Value::from("src/main.rs"), Value::from("main.rs"), Value::from("fn main() {}"), Value::from("Rust")]))
        .await.unwrap();
    for query in [
        "stars:7 topic:rust_lang language:rust",
        "stars:>7",
        "topic:rust",
    ] {
        let filter =
            SearchFilters::parse(&format!("{} {query}", fixture.needle), Kind::Repos).unwrap();
        let (_, total) = search(&db, &filter, &[Kind::Repos], Some(fixture.user.id), 1, 1)
            .await
            .unwrap();
        assert_eq!(total, i64::from(query.starts_with("stars:7 ")), "{query}");
    }

    // Three issues on the same second: only the id tie-breaker keeps the order
    // total, which is what makes a page boundary safe on MySQL.
    let same_second = chrono::DateTime::parse_from_rfc3339("2026-06-15T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let mut ids = Vec::new();
    for n in 1..=3 {
        let created = issue(
            &db,
            &fixture,
            n,
            &format!("{} same second {n}", fixture.needle),
            "open",
            same_second,
        )
        .await;
        ids.push(created.id);
    }
    let later = issue(
        &db,
        &fixture,
        4,
        &format!("{} later", fixture.needle),
        "closed",
        chrono::DateTime::parse_from_rfc3339("2026-07-01T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
    )
    .await;

    let filters = SearchFilters::parse(
        &format!(
            "{} repo:{}/{}",
            fixture.needle, fixture.user.username, fixture.repo_name
        ),
        Kind::Issues,
    )
    .expect("parse filters");

    // Paging: the concatenation of two pages is the whole set, in one order.
    let (first, total) = search(&db, &filters, &[Kind::Issues], Some(fixture.user.id), 1, 2)
        .await
        .expect("search page 1");
    assert_eq!(total, 4, "total is the filtered count");
    let (second, _) = search(&db, &filters, &[Kind::Issues], Some(fixture.user.id), 2, 2)
        .await
        .expect("search page 2");
    let paged: Vec<i64> = first.iter().chain(&second).map(|row| row.id).collect();
    let (all, _) = search(
        &db,
        &filters,
        &[Kind::Issues],
        Some(fixture.user.id),
        1,
        100,
    )
    .await
    .expect("search all");
    let expected: Vec<i64> = all.iter().map(|row| row.id).collect();
    assert_eq!(paged, expected, "pages must not skip or repeat");
    assert_eq!(expected.len(), 4);

    // The three same-second rows keep a fixed relative order across requests.
    let same_second_order: Vec<i64> = expected
        .iter()
        .copied()
        .filter(|id| ids.contains(id))
        .collect();
    let (again, _) = search(
        &db,
        &filters,
        &[Kind::Issues],
        Some(fixture.user.id),
        1,
        100,
    )
    .await
    .expect("search all again");
    let again_order: Vec<i64> = again
        .iter()
        .map(|row| row.id)
        .filter(|id| ids.contains(id))
        .collect();
    assert_eq!(
        same_second_order, again_order,
        "equal timestamps must not reorder"
    );

    // State filter.
    let closed = SearchFilters::parse(
        &format!(
            "{} repo:{}/{} state:closed",
            fixture.needle, fixture.user.username, fixture.repo_name
        ),
        Kind::Issues,
    )
    .expect("parse state filter");
    let (rows, total) = search(&db, &closed, &[Kind::Issues], Some(fixture.user.id), 1, 100)
        .await
        .expect("search closed");
    assert_eq!(total, 1);
    assert_eq!(rows.first().map(|row| row.id), Some(later.id));

    // Date filter: the comparison must work as text on every backend. A bound
    // that excludes everything and one that includes it prove both directions.
    let before = SearchFilters::parse(
        &format!(
            "{} repo:{}/{} created:<2026-01-01",
            fixture.needle, fixture.user.username, fixture.repo_name
        ),
        Kind::Issues,
    )
    .expect("parse date filter");
    let (_, total) = search(&db, &before, &[Kind::Issues], Some(fixture.user.id), 1, 100)
        .await
        .expect("search before the fixture window");
    assert_eq!(total, 0, "nothing was created before 2026");

    let after = SearchFilters::parse(
        &format!(
            "{} repo:{}/{} created:>=2026-06-01",
            fixture.needle, fixture.user.username, fixture.repo_name
        ),
        Kind::Issues,
    )
    .expect("parse date filter");
    let (_, total) = search(&db, &after, &[Kind::Issues], Some(fixture.user.id), 1, 100)
        .await
        .expect("search in the fixture window");
    assert_eq!(total, 4);

    // Visibility: a private repository is invisible to everyone but its owner.
    let mut private = rg_db::entities::repository::ActiveModel {
        id: NotSet,
        owner_id: Set(fixture.user.id),
        name: Set(format!("{}-private", fixture.repo_name)),
        description: Set(Some(format!("{} private", fixture.needle))),
        is_private: Set(true),
        default_branch: Set("main".to_string()),
        fork_id: Set(None),
        stars_count: Set(0),
        forks_count: Set(0),
        org_id: Set(None),
        created_at: Set(chrono::Utc::now()),
        updated_at: Set(chrono::Utc::now()),
        deleted_at: Set(None),
        origin_repo_id: Set(None),
        is_template: Set(false),
        ..Default::default()
    };
    private.name = Set(format!("{}-private", fixture.repo_name));
    let private_repo = rg_db::ops::repo_ops::create(&db, private)
        .await
        .expect("create private repository");

    let private_filters =
        SearchFilters::parse(&fixture.needle, Kind::Repos).expect("parse repository search");
    let (_, anonymous_total) = search(&db, &private_filters, &[Kind::Repos], None, 1, 100)
        .await
        .expect("anonymous repository search");
    assert_eq!(
        anonymous_total, 1,
        "only the public repository is visible to an anonymous caller"
    );
    let (_, owner_total) = search(
        &db,
        &private_filters,
        &[Kind::Repos],
        Some(fixture.user.id),
        1,
        100,
    )
    .await
    .expect("owner repository search");
    assert_eq!(owner_total, 2, "the owner sees both");

    // `LIKE ... ESCAPE '!'`: a `%` typed by the caller is a literal, not a
    // wildcard, on every backend.
    let literal = SearchFilters::parse("%", Kind::Issues).expect("parse literal percent");
    let (rows, total) = search(
        &db,
        &literal,
        &[Kind::Issues],
        Some(fixture.user.id),
        1,
        100,
    )
    .await
    .expect("search for a literal percent sign");
    assert_eq!(total, 0, "no issue title contains a literal %: {rows:?}");

    rg_db::ops::repo_ops::delete_by_id(&db, private_repo.id)
        .await
        .expect("delete private repository");
    rg_db::ops::repo_ops::delete_by_id(&db, fixture.repo.id)
        .await
        .expect("delete repository");
    rg_db::ops::user_ops::delete_by_id(&db, fixture.user.id)
        .await
        .expect("delete user");
}
