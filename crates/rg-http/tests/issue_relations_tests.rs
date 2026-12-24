//! Run with IRONFORGE_TEST_DATABASE_URL for the same HTTP cases on PostgreSQL or MySQL.
mod common;

use common::{create_issue, create_repo, register_full, spawn_test_app_on_env_db};
use reqwest::{Client, RequestBuilder};
use rg_db::entities::{audit_log, repo_event};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

struct Fixture {
    db: rg_db::DatabaseConnection,
    api: String,
    repo: String,
    owner: String,
    token: String,
    client: Client,
    repo_id: i64,
}

async fn fixture(suffix: &str) -> Fixture {
    let (base, db) = spawn_test_app_on_env_db().await;
    let owner = format!("rel-{suffix}");
    let (token, _) = register_full(&base, &owner, &format!("{owner}@example.test")).await;
    let api = format!("{base}/api/v1");
    let repo_id = create_repo(&base, &token, "source").await;
    for name in ["one", "two", "three", "four"] {
        create_issue(&base, &token, &owner, "source", name).await;
    }
    Fixture {
        db,
        repo: format!("{api}/repos/{owner}/source"),
        api,
        owner,
        token,
        client: Client::new(),
        repo_id,
    }
}

async fn check(req: RequestBuilder, expected: u16) -> Value {
    let res = req.send().await.unwrap();
    let status = res.status();
    let raw = res.text().await.unwrap();
    assert_eq!(status.as_u16(), expected, "{raw}");
    serde_json::from_str(&raw).unwrap()
}

impl Fixture {
    fn url(&self, number: i64, action: &str) -> String {
        format!("{}/issues/{number}/{action}", self.repo)
    }
    fn get(&self, n: i64) -> RequestBuilder {
        self.client
            .get(self.url(n, "relations"))
            .bearer_auth(&self.token)
    }
    fn parent(&self, n: i64, p: i64) -> RequestBuilder {
        self.client
            .put(self.url(n, "parent"))
            .bearer_auth(&self.token)
            .json(&json!({"parent":p}))
    }
    fn add(&self, n: i64, p: i64) -> RequestBuilder {
        self.client
            .post(self.url(n, "dependencies"))
            .bearer_auth(&self.token)
            .json(&json!({"depends_on":p}))
    }
    fn remove(&self, n: i64, action: &str) -> RequestBuilder {
        self.client
            .delete(self.url(n, action))
            .bearer_auth(&self.token)
    }
}

#[tokio::test]
async fn hierarchy_replacement_dependencies_cycles_and_version_guard() {
    let f = fixture("tree").await;
    let empty = check(f.get(1), 200).await;
    let view = check(
        f.parent(1, 2)
            .query(&[("expected_updated_at", empty["updated_at"].as_str().unwrap())]),
        200,
    )
    .await;
    assert_eq!(
        view["parent"],
        json!({"number":2,"title":"two","state":"open","repo_id":f.repo_id})
    );
    assert_eq!(check(f.get(2), 200).await["children"][0]["number"], 1);
    let stale = check(
        f.parent(1, 3)
            .query(&[("expected_updated_at", empty["updated_at"].as_str().unwrap())]),
        409,
    )
    .await;
    assert_eq!(stale["error"]["code"], "VERSION_CONFLICT");
    check(f.parent(1, 3), 200).await;
    assert_eq!(check(f.get(2), 200).await["children"], json!([]));
    check(f.parent(3, 4), 200).await;
    assert_eq!(
        check(f.parent(4, 1), 409).await["error"]["code"],
        "ISSUE_RELATION_CYCLE"
    );
    check(f.parent(1, 1), 400).await;
    check(f.add(1, 1), 400).await;
    check(f.add(1, 3), 200).await;
    let multi = check(f.add(1, 2), 200).await;
    assert_eq!(multi["blocked_by"][0]["number"], 2);
    assert_eq!(multi["blocked_by"][1]["number"], 3);
    assert_eq!(check(f.get(3), 200).await["blocks"][0]["number"], 1);
    check(f.add(3, 4), 200).await;
    assert_eq!(
        check(f.add(4, 1), 409).await["error"]["code"],
        "ISSUE_RELATION_CYCLE"
    );
    let cleared = check(f.remove(1, "parent"), 200).await;
    assert!(cleared["parent"].is_null());
    assert_eq!(cleared["blocked_by"].as_array().unwrap().len(), 2);
    let one = check(f.remove(1, "dependencies/3"), 200).await;
    assert_eq!(one["blocked_by"].as_array().unwrap().len(), 1);
    assert_eq!(check(f.get(3), 200).await["blocks"], json!([]));
    assert_eq!(one, check(f.remove(1, "dependencies/3"), 200).await);
    check(f.get(999), 404).await;
    check(f.parent(1, 999), 404).await;
}

#[tokio::test]
async fn simultaneous_edges_cannot_form_a_cycle() {
    let f = fixture("race").await;
    for parent in [true, false] {
        let edge = |i, j| if parent { f.parent(i, j) } else { f.add(i, j) };
        check(edge(1, 2), 200).await;
        check(edge(3, 4), 200).await;
        // These two writes share no endpoint. Only their union forms a cycle.
        let (a, b) = tokio::join!(edge(2, 3).send(), edge(4, 1).send());
        let mut codes = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
        codes.sort();
        assert_eq!(codes, [200, 409]);
    }
}

#[tokio::test]
async fn relations_respect_permissions_transfer_and_archival() {
    let f = fixture("acl").await;
    let base = f.api.trim_end_matches("/api/v1");
    let (reader, _) = register_full(base, "rel-reader", "r@example.test").await;
    check(
        f.client.get(f.url(1, "relations")).bearer_auth(&reader),
        200,
    )
    .await;
    check(
        f.client
            .post(f.url(1, "dependencies"))
            .bearer_auth(&reader)
            .json(&json!({"depends_on":2})),
        403,
    )
    .await;
    check(
        f.client.put(f.url(1, "parent")).json(&json!({"parent":2})),
        401,
    )
    .await;
    let private = check(
        f.client
            .post(format!("{}/repos", f.api))
            .bearer_auth(&f.token)
            .json(&json!({"name":"other","is_private":true})),
        201,
    )
    .await;
    assert!(private["id"].is_number());
    for i in 1..=5 {
        create_issue(base, &f.token, &f.owner, "other", &format!("Other {i}")).await;
    }
    check(
        f.client
            .get(format!(
                "{}/repos/{}/other/issues/5/relations",
                f.api, f.owner
            ))
            .bearer_auth(&reader),
        403,
    )
    .await;
    check(f.add(1, 5), 404).await;
    check(f.parent(1, 2), 200).await;
    check(f.add(3, 4), 200).await;
    let transfer = |n| {
        f.client
            .post(f.url(n, "transfer"))
            .bearer_auth(&f.token)
            .json(&json!({"new_owner":f.owner,"repo_name":"other"}))
    };
    for n in 1..=4 {
        assert_eq!(
            check(transfer(n), 409).await["error"]["code"],
            "ISSUE_TRANSFER_BLOCKED"
        );
    }
    check(f.remove(1, "parent"), 200).await;
    check(transfer(1), 200).await;
    check(
        f.client
            .post(format!("{}/archive", f.repo))
            .bearer_auth(&f.token),
        200,
    )
    .await;
    check(f.add(3, 2), 403).await;
    check(f.remove(3, "dependencies/4"), 403).await;
    check(f.get(3), 403).await;
}

#[tokio::test]
async fn retries_append_only_one_event_and_audit_entry() {
    let f = fixture("replay").await;
    let add = || f.add(1, 2).header("Idempotency-Key", "rel-replay");
    let first = check(add(), 200).await;
    assert_eq!(first, check(add(), 200).await);
    assert_eq!(first, check(f.add(1, 2), 200).await);
    check(f.add(2, 1), 409).await;
    let events = repo_event::Entity::find()
        .filter(repo_event::Column::RepoId.eq(f.repo_id))
        .filter(repo_event::Column::EventType.eq("issue.updated"))
        .all(&f.db)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    let stored = rg_db::ops::issue_ops::find_by_repo_and_number(&f.db, f.repo_id, 1)
        .await
        .unwrap()
        .unwrap();
    let audit = audit_log::Entity::find()
        .filter(audit_log::Column::Action.eq("issue.updated"))
        .filter(audit_log::Column::ResourceId.eq(stored.id))
        .all(&f.db)
        .await
        .unwrap();
    assert_eq!(audit.len(), 1);
}

#[tokio::test]
async fn pat_scope_is_checked_even_for_the_repository_owner() {
    let f = fixture("pat").await;
    let read_only = check(
        f.client
            .post(format!("{}/users/tokens", f.api))
            .bearer_auth(&f.token)
            .json(&json!({"name":"relationships","scopes":"repo:read"})),
        201,
    )
    .await;
    let token = read_only["token"].as_str().unwrap();
    check(f.client.get(f.url(1, "relations")).bearer_auth(token), 200).await;
    check(
        f.client
            .put(f.url(1, "parent"))
            .bearer_auth(token)
            .json(&json!({"parent":2})),
        403,
    )
    .await;
    check(
        f.client
            .delete(f.url(1, "dependencies/2"))
            .bearer_auth(token),
        403,
    )
    .await;
    assert!(check(f.get(1), 200).await["parent"].is_null());
}

#[tokio::test]
async fn a_link_and_a_transfer_cannot_both_commit() {
    let f = fixture("transfer").await;
    create_repo(f.api.trim_end_matches("/api/v1"), &f.token, "destination").await;
    let transfer = f
        .client
        .post(f.url(2, "transfer"))
        .bearer_auth(&f.token)
        .json(&json!({"new_owner":f.owner,"repo_name":"destination"}));
    let (create, moved) = tokio::join!(f.add(1, 2).send(), transfer.send());
    let status = (
        create.unwrap().status().as_u16(),
        moved.unwrap().status().as_u16(),
    );
    let item = check(f.get(1), 200).await;
    match status {
        (200, 409) => assert_eq!(item["blocked_by"][0]["number"], 2),
        (404, 200) => assert_eq!(item["blocked_by"], json!([])),
        _ => panic!("unexpected relationship / transfer outcomes {status:?}"),
    }
}

#[tokio::test]
async fn link_and_transfer_resume_after_sqlite_writer_releases_the_graph() {
    use sea_orm::{ConnectionTrait, DatabaseBackend, TransactionTrait};
    let f = fixture("locked").await;
    if f.db.get_database_backend() != DatabaseBackend::Sqlite {
        return;
    }
    create_repo(f.api.trim_end_matches("/api/v1"), &f.token, "destination").await;
    let lock = f.db.begin().await.unwrap();
    lock.execute_unprepared("UPDATE issues SET id = id WHERE 0")
        .await
        .unwrap();
    let transfer = f
        .client
        .post(f.url(4, "transfer"))
        .bearer_auth(&f.token)
        .json(&json!({"new_owner":f.owner,"repo_name":"destination"}));
    let unlock = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        lock.rollback().await.unwrap();
    };
    let (edge, moved, _) = tokio::join!(f.add(1, 2).send(), transfer.send(), unlock);
    assert_eq!(edge.unwrap().status(), 200);
    assert_eq!(moved.unwrap().status(), 200);
    let linked = check(f.get(1), 200).await;
    assert_eq!(linked["blocked_by"][0]["number"], 2);
}
