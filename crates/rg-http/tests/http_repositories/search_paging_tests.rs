//! Regression: mixed-type search pagination must not skip or repeat rows.
//!
//! `GET /api/v1/search?type=all` used to pass the page offset into every
//! per-type query and then skip the same offset again over the concatenation.
//! Page 2 therefore started at row `2 * offset` of each type: the rows between
//! the two offsets were never returned by any page. The per-type queries also
//! had no unique tie-breaker, so rows with equal relevance could swap between
//! two requests and a page boundary could repeat one row and drop another.
//!
//! These tests pin the whole contract: fixed fixture, three pages, the pages
//! concatenated must equal an independently computed expected list, order and
//! total included.

use crate::common;

use common::{register_full, spawn_test_app_with_db};
use serde_json::Value;

/// The query every fixture row matches.
const NEEDLE: &str = "pagingneedle";

struct Fixture {
    base: String,
    token: String,
}

async fn search(fixture: &Fixture, kind: &str, page: u64, per_page: u64) -> Value {
    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/search?q={NEEDLE}&type={kind}&page={page}&per_page={per_page}",
            fixture.base
        ))
        .bearer_auth(&fixture.token)
        .send()
        .await
        .expect("search request");
    assert_eq!(response.status(), 200, "search {kind} page {page}");
    response.json().await.expect("search json")
}

fn keys(body: &Value) -> Vec<String> {
    body["results"]
        .as_array()
        .expect("results array")
        .iter()
        .map(|hit| {
            format!(
                "{}:{}:{}",
                hit["result_type"].as_str().unwrap_or("?"),
                hit["repo_name"].as_str().unwrap_or("?"),
                hit["id"].as_i64().unwrap_or(0)
            )
        })
        .collect()
}

/// Two repositories, eight issues and two wiki pages: 12 rows over three pages
/// of five, so the last page is short and the fixture spans two repositories.
async fn fixture() -> Fixture {
    let (base, _db) = spawn_test_app_with_db().await;
    let (token, _) = register_full(&base, "paging-owner", "paging-owner@example.com").await;
    let client = reqwest::Client::new();

    for repo in ["alpha", "beta"] {
        let created = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&token)
            .json(&serde_json::json!({
                "name": repo,
                "description": format!("{NEEDLE} {repo} repository")
            }))
            .send()
            .await
            .expect("create repo");
        assert_eq!(created.status(), 201, "create {repo}");

        // Identical titles on purpose: only a unique tie-breaker keeps the
        // order stable across pages.
        for n in 1..=4 {
            let issue = client
                .post(format!("{base}/api/v1/repos/paging-owner/{repo}/issues"))
                .bearer_auth(&token)
                .json(&serde_json::json!({
                    "title": format!("{NEEDLE} issue {n}"),
                    "body": format!("{NEEDLE} body {repo} {n}")
                }))
                .send()
                .await
                .expect("create issue");
            assert_eq!(issue.status(), 201, "create {repo} issue {n}");
        }

        let wiki = client
            .post(format!("{base}/api/v1/repos/paging-owner/{repo}/wiki"))
            .bearer_auth(&token)
            .json(&serde_json::json!({
                "title": format!("{NEEDLE} wiki {repo}"),
                "content": format!("{NEEDLE} page of {repo}")
            }))
            .send()
            .await
            .expect("create wiki page");
        assert!(
            wiki.status().is_success(),
            "create {repo} wiki: {}",
            wiki.status()
        );
    }

    Fixture { base, token }
}

/// The rows of one type, fetched through the single-type path, which pages
/// correctly (it applies LIMIT/OFFSET once, in SQL).
async fn expected_of(fixture: &Fixture, kind: &str) -> Vec<String> {
    let first = search(fixture, kind, 1, 100).await;
    let total = first["total"].as_u64().unwrap_or(0);
    assert!(
        total <= 100,
        "the fixture must fit one page per type to be an independent oracle"
    );
    keys(&first)
}

#[tokio::test]
async fn pages_of_the_combined_search_reassemble_into_the_full_result() {
    let fixture = fixture().await;

    let mut expected = expected_of(&fixture, "repos").await;
    expected.extend(expected_of(&fixture, "issues").await);
    expected.extend(expected_of(&fixture, "wiki").await);
    assert_eq!(expected.len(), 12, "fixture rows: {expected:?}");

    let mut collected: Vec<String> = Vec::new();
    let mut totals: Vec<u64> = Vec::new();
    for page in 1..=3 {
        let body = search(&fixture, "all", page, 5).await;
        totals.push(body["total"].as_u64().unwrap_or(0));
        collected.extend(keys(&body));
    }

    assert_eq!(
        totals,
        vec![12, 12, 12],
        "total is the count after visibility filtering and must not change with the page"
    );
    assert_eq!(
        collected, expected,
        "concatenated pages must equal the full result: no skip, no repeat"
    );
}

#[tokio::test]
async fn a_page_past_the_end_is_empty_and_keeps_the_total() {
    let fixture = fixture().await;
    let body = search(&fixture, "all", 4, 5).await;
    assert_eq!(body["total"].as_u64(), Some(12));
    assert!(keys(&body).is_empty(), "page 4 of 12 rows: {body}");
}

#[tokio::test]
async fn the_last_page_holds_the_remainder() {
    let fixture = fixture().await;
    let body = search(&fixture, "all", 3, 5).await;
    assert_eq!(keys(&body).len(), 2, "12 rows over pages of 5: {body}");
}

#[tokio::test]
async fn the_same_page_is_returned_twice_unchanged() {
    let fixture = fixture().await;
    let first = keys(&search(&fixture, "all", 2, 5).await);
    let again = keys(&search(&fixture, "all", 2, 5).await);
    assert_eq!(
        first, again,
        "a page must be stable across identical requests"
    );
}

#[tokio::test]
async fn a_query_without_matches_returns_no_rows_but_a_zero_total() {
    let fixture = fixture().await;
    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/search?q=nomatchatall&type=all&page=1&per_page=5",
            fixture.base
        ))
        .bearer_auth(&fixture.token)
        .send()
        .await
        .expect("search request");
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.expect("search json");
    assert_eq!(body["total"].as_u64(), Some(0));
    assert!(keys(&body).is_empty(), "{body}");
}

#[tokio::test]
async fn a_chinese_query_matches_and_pages() {
    let (base, _db) = spawn_test_app_with_db().await;
    let (token, _) = register_full(&base, "cjk-owner", "cjk-owner@example.com").await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "name": "cjk" }))
        .send()
        .await
        .expect("create repo");
    assert_eq!(created.status(), 201);
    let issue = client
        .post(format!("{base}/api/v1/repos/cjk-owner/cjk/issues"))
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "title": "搜索测试",
            "body": "中文正文"
        }))
        .send()
        .await
        .expect("create issue");
    assert_eq!(issue.status(), 201);

    let response = client
        .get(format!("{base}/api/v1/search"))
        .bearer_auth(&token)
        .query(&[
            ("q", "搜索测试"),
            ("type", "issues"),
            ("page", "1"),
            ("per_page", "5"),
        ])
        .send()
        .await
        .expect("search request");
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.expect("search json");
    assert_eq!(body["total"].as_u64(), Some(1), "{body}");
    assert_eq!(body["results"][0]["title"], "搜索测试");
}
