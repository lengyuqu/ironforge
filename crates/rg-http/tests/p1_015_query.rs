//! Repository-scoped query and mixed issue/PR search contract.

mod common;

use chrono::{TimeZone, Utc};
use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, Method, StatusCode};
use rg_db::entities::{issue, pull_request};
use sea_orm::{ActiveModelTrait, DatabaseConnection, NotSet, Set};
use serde_json::{json, Value};

struct Fixture {
    base: String,
    client: Client,
    token: String,
    owner: String,
    owner_id: i64,
    db: DatabaseConnection,
}

impl Fixture {
    async fn new(tag: &str) -> Self {
        let (base, db) = spawn_test_app_on_env_db().await;
        let owner = format!("query-{tag}-{}", std::process::id());
        let (token, owner_id) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
        Self {
            base,
            client: Client::new(),
            token,
            owner,
            owner_id,
            db,
        }
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}/api/v1/{path}", self.base))
            .bearer_auth(&self.token)
    }

    async fn repo(&self, name: &str, private: bool) -> i64 {
        response(
            self.request(Method::POST, "repos")
                .json(&json!({"name": name, "is_private": private})),
            StatusCode::CREATED,
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    fn path(&self, repo: &str, endpoint: &str) -> String {
        format!("repos/{}/{repo}/{endpoint}", self.owner)
    }

    async fn issue(&self, repo: &str, title: &str, body: &str) -> Value {
        response(
            self.request(Method::POST, &self.path(repo, "issues"))
                .json(&json!({"title": title, "body": body})),
            StatusCode::CREATED,
        )
        .await
    }

    async fn pull(&self, repo: i64) -> i64 {
        let now = tied_time();
        pull_request::ActiveModel {
            id: NotSet,
            repo_id: Set(repo),
            number: Set(1),
            title: Set("Change @sample/infra".into()),
            state: Set("open".into()),
            is_draft: Set(false),
            auto_merge_enabled: Set(false),
            author_id: Set(self.owner_id),
            head_branch: Set("topic".into()),
            base_branch: Set("main".into()),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(&self.db)
        .await
        .unwrap()
        .id
    }

    fn search(&self, query: &str) -> reqwest::RequestBuilder {
        self.request(Method::GET, "search")
            .query(&[("q", query), ("type", "issues")])
    }
}

fn tied_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
}

async fn response(request: reqwest::RequestBuilder, status: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(actual, status, "{body}");
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&body).unwrap()
    }
}

#[tokio::test]
async fn list_queries_reuse_full_rows_and_repository_permission() {
    let f = Fixture::new("list").await;
    let repo = f.repo("primary", true).await;
    f.repo("other", false).await;
    f.issue("other", "Unrelated", "unrelated").await;
    let issue = f
        .issue("primary", "Visible", &format!("Ping @{}", f.owner))
        .await;
    let pull = f.pull(repo).await;
    for (resource, query) in [
        ("issues", "is:open author:@me no:assignee no:milestone"),
        (
            "pulls",
            "is:open author:@me no:assignee review:none checks:pending",
        ),
    ] {
        let path = f.path("primary", resource);
        let ordinary = response(f.request(Method::GET, &path), StatusCode::OK).await;
        let advanced = response(
            f.request(Method::GET, &path).query(&[("query", query)]),
            StatusCode::OK,
        )
        .await;
        assert_eq!(advanced["data"], ordinary["data"], "{resource}");
        assert_eq!(advanced["repository_id"], repo);
        assert_eq!(advanced["applied_filters"], json!(["advanced_query_v1"]));
        let expected = if resource == "issues" {
            issue["id"].as_i64().unwrap()
        } else {
            pull
        };
        assert_eq!(advanced["data"][0]["id"], expected);

        for invalid in [
            "repo:another/other",
            "is:closed is:open",
            "unexpected:value",
        ] {
            response(
                f.request(Method::GET, &path).query(&[("query", invalid)]),
                StatusCode::BAD_REQUEST,
            )
            .await;
        }
        let (reader, reader_id) = register_full(
            &f.base,
            &format!("reader-{resource}-{}", std::process::id()),
            &format!("reader-{resource}-{}@example.com", std::process::id()),
        )
        .await;
        let collaborators = f.path("primary", "collaborators");
        response(
            f.request(Method::POST, &collaborators)
                .json(&json!({"user_id": reader_id, "permission":"read"})),
            StatusCode::CREATED,
        )
        .await;
        let collaborator = format!("{collaborators}/{reader_id}");
        let as_reader = || {
            f.client
                .get(format!("{}/api/v1/{path}", f.base))
                .bearer_auth(&reader)
                .query(&[("query", "is:open")])
        };
        assert_eq!(
            response(as_reader(), StatusCode::OK).await["data"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        response(
            f.request(Method::DELETE, &collaborator),
            StatusCode::NO_CONTENT,
        )
        .await;
        response(as_reader(), StatusCode::FORBIDDEN).await;
    }
}

#[tokio::test]
async fn mixed_search_orders_equal_times_and_uses_visible_interaction_sources() {
    let f = Fixture::new("mixed").await;
    let mut expected = Vec::new();
    for name in ["alpha", "beta"] {
        let repo = f.repo(name, false).await;
        let one = f.issue(name, "Team issue", "ping (@sample/infra)").await;
        let issue_id = one["id"].as_i64().unwrap();
        let mut edit = issue::ActiveModel {
            id: Set(issue_id),
            ..Default::default()
        };
        edit.created_at = Set(tied_time());
        edit.updated_at = Set(tied_time());
        edit.update(&f.db).await.unwrap();
        let pr = f.pull(repo).await;
        expected.extend([("issue", issue_id), ("pull", pr)]);
        f.issue(name, "Similar but unmatched", "ping @sample/infra-extended")
            .await;
    }
    expected.sort_unstable();
    let query = "is:open team-mentions:sample/infra sort:updated order:asc";
    for (index, (kind, id)) in expected.into_iter().enumerate() {
        let body = response(
            f.search(query)
                .query(&[("include_prs", "true"), ("per_page", "1")])
                .query(&[("page", index + 1)]),
            StatusCode::OK,
        )
        .await;
        assert_eq!(body["total"], 4);
        assert_eq!(body["results"][0]["result_type"], kind);
        assert_eq!(body["results"][0]["id"], id);
        assert_eq!(body["results"][0]["number"], 1);
    }

    let issue_path = f.path("alpha", "issues/1");
    response(
        f.request(Method::POST, &format!("{issue_path}/comments"))
            .json(&json!({"body": "A genuine comment."})),
        StatusCode::CREATED,
    )
    .await;
    response(
        f.request(Method::POST, &format!("{issue_path}/reactions"))
            .json(&json!({"content": "+1"})),
        StatusCode::CREATED,
    )
    .await;
    let counts = response(f.search("interactions:2 reactions:1"), StatusCode::OK).await;
    assert_eq!(counts["total"], 1);
    assert_eq!(counts["results"][0]["repo_name"], "alpha");
    response(
        f.search("interactions:2").query(&[("include_prs", "true")]),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let lifecycle = format!("{issue_path}/lifecycle");
    let current = response(f.request(Method::GET, &lifecycle), StatusCode::OK).await;
    response(
        f.request(Method::PUT, &lifecycle).json(&json!({
            "expected_issue_id": current["id"],
            "expected_updated_at": current["updated_at"],
            "deleted": true,
        })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        response(f.search("interactions:2"), StatusCode::OK).await["total"],
        0
    );
}
