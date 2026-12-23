//! Owner/repository filters on the cross-repository skill discovery endpoint.
//!
//! The filter runs before a page is cut and only over entries the caller may
//! read; `applied_filters` tells a client that the server understood the
//! filter, so an older server that ignores unknown query parameters can be
//! told apart from a genuinely empty result.

mod common;
use common::{register_user, spawn_test_app_on_env_db};

use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};

const PW: &str = "Qz7$wRtm";

struct World {
    base: String,
    client: Client,
}

impl World {
    async fn new() -> World {
        let (base, _db) = spawn_test_app_on_env_db().await;
        World {
            base,
            client: Client::new(),
        }
    }

    async fn user(&self, name: &str) -> String {
        register_user(&self.base, name, &format!("{name}@example.com"), PW).await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = self
            .client
            .request(method, format!("{}/api/v1{path}", self.base));
        if let Some(auth) = auth {
            request = request.bearer_auth(auth);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn repo(&self, jwt: &str, owner: &str, name: &str, private: bool) {
        let (status, body) = self
            .send(
                Method::POST,
                "/repos",
                Some(jwt),
                Some(json!({"name": name, "is_private": private, "auto_init": true})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "create {owner}/{name}: {body}");
    }

    /// Publish one skill at `path` of `owner/repo` with the given name.
    async fn publish_skill(&self, jwt: &str, owner: &str, repo: &str, skill: &str) {
        let (_, log) = self
            .send(
                Method::GET,
                &format!("/repos/{owner}/{repo}/log?ref=main&limit=1"),
                Some(jwt),
                None,
            )
            .await;
        let tip = log["commits"][0]["sha"]
            .as_str()
            .expect("auto_init commit")
            .to_string();
        let content =
            format!("---\nname: {skill}\ndescription: Discovery filter test.\n---\n# {skill}\n");
        let (status, body) = self
            .send(
                Method::POST,
                &format!("/repos/{owner}/{repo}/commits"),
                Some(jwt),
                Some(json!({
                    "branch": "main",
                    "expected_sha": tip,
                    "message": "skill",
                    "files": [{"operation": "create", "path": "SKILL.md", "content": content}],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "commit skill: {body}");
        let (status, out) = self
            .send(
                Method::POST,
                &format!("/repos/{owner}/{repo}/skills/publish"),
                Some(jwt),
                Some(json!({"ref": "main", "version": "1.0.0"})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "publish {skill}: {out}");
    }
}

fn names(page: &Value) -> Vec<String> {
    page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            format!(
                "{}/{}:{}",
                entry["owner"].as_str().unwrap(),
                entry["repo"].as_str().unwrap(),
                entry["name"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_and_repo_filters_apply_before_the_page_is_cut() {
    let w = World::new().await;
    let alice = w.user("filter_alice").await;
    let bob = w.user("filter_bob").await;
    w.repo(&alice, "filter_alice", "ifg-one", false).await;
    w.repo(&alice, "filter_alice", "ifg-two", false).await;
    w.repo(&bob, "filter_bob", "ifg-one", true).await;
    w.publish_skill(&alice, "filter_alice", "ifg-one", "filter-skill-a")
        .await;
    w.publish_skill(&alice, "filter_alice", "ifg-two", "filter-skill-b")
        .await;
    w.publish_skill(&bob, "filter_bob", "ifg-one", "filter-skill-c")
        .await;

    // Unfiltered: the response shape is unchanged (no applied_filters key).
    let (status, page) = w
        .send(Method::GET, "/skills?q=filter-skill", None, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page.get("applied_filters").is_none(), "{page}");
    assert_eq!(
        names(&page),
        [
            "filter_alice/ifg-one:filter-skill-a",
            "filter_alice/ifg-two:filter-skill-b"
        ],
        "anonymous callers never see the private repository"
    );

    // Owner filter: only alice's public entries, and the filter is echoed.
    let (status, page) = w
        .send(
            Method::GET,
            "/skills?q=filter-skill&owner=filter_alice",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["applied_filters"], json!(["owner"]));
    assert_eq!(
        names(&page),
        [
            "filter_alice/ifg-one:filter-skill-a",
            "filter_alice/ifg-two:filter-skill-b"
        ]
    );

    // Repository-name filter spans owners, but still respects read access.
    let (status, page) = w
        .send(
            Method::GET,
            "/skills?q=filter-skill&repo=ifg-one",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["applied_filters"], json!(["repo"]));
    assert_eq!(names(&page), ["filter_alice/ifg-one:filter-skill-a"]);

    // The owner sees their private repository when the filter names them.
    let (status, page) = w
        .send(
            Method::GET,
            "/skills?q=filter-skill&owner=filter_bob",
            Some(&bob),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["applied_filters"], json!(["owner"]));
    assert_eq!(names(&page), ["filter_bob/ifg-one:filter-skill-c"]);

    // Both filters together.
    let (status, page) = w
        .send(
            Method::GET,
            "/skills?q=filter-skill&owner=filter_alice&repo=ifg-two",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["applied_filters"], json!(["owner", "repo"]));
    assert_eq!(names(&page), ["filter_alice/ifg-two:filter-skill-b"]);

    // A filtered result that matches nothing is an empty list, not an error.
    let (status, page) = w
        .send(
            Method::GET,
            "/skills?q=filter-skill&owner=filter_bob",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page["entries"].as_array().unwrap().is_empty(), "{page}");
    assert_eq!(page["applied_filters"], json!(["owner"]));

    // Bogus filter values are rejected before any scan.
    let queries = vec![
        "owner=filter_alice%00x".to_string(),
        format!("owner={}", "a".repeat(201)),
    ];
    for query in queries {
        let (status, body) = w
            .send(Method::GET, &format!("/skills?{query}"), None, None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert_eq!(body["error"]["code"], "INVALID_FILTER");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filtered_page_is_cut_after_authorization_and_filtering() {
    let w = World::new().await;
    let alice = w.user("cut_alice").await;
    let bob = w.user("cut_bob").await;
    w.repo(&alice, "cut_alice", "other", false).await;
    w.repo(&alice, "cut_alice", "wanted", false).await;
    w.repo(&bob, "cut_bob", "wanted", true).await;
    w.publish_skill(&alice, "cut_alice", "other", "cut-skill-1")
        .await;
    w.publish_skill(&alice, "cut_alice", "wanted", "cut-skill-2")
        .await;
    w.publish_skill(&bob, "cut_bob", "wanted", "cut-skill-3")
        .await;

    // limit=1 with owner=cut_alice must return a full entry for alice, not an
    // empty page because the first candidate was in bob's hidden repository.
    let (status, page) = w
        .send(
            Method::GET,
            "/skills?q=cut-skill&owner=cut_alice&limit=1",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(names(&page), ["cut_alice/other:cut-skill-1"]);
    let cursor = page["next_cursor"]
        .as_str()
        .expect("a second matching entry exists")
        .to_string();
    let (status, page) = w
        .send(
            Method::GET,
            &format!("/skills?q=cut-skill&owner=cut_alice&limit=1&cursor={cursor}"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(names(&page), ["cut_alice/wanted:cut-skill-2"]);
    // A page may still carry a cursor because a candidate it skipped (bob's
    // hidden entry) follows; following it ends the walk with no extra entry.
    if let Some(next) = page["next_cursor"].as_str() {
        let (status, page) = w
            .send(
                Method::GET,
                &format!("/skills?q=cut-skill&owner=cut_alice&limit=1&cursor={next}"),
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(page["entries"].as_array().unwrap().is_empty(), "{page}");
        assert!(page["next_cursor"].is_null(), "{page}");
    }
}
