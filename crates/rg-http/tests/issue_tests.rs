//! Integration tests for Issues, Labels, and Milestones.
//!
//! Guards:
//!   POST   /repos/:o/:r/issues             — create issue
//!   GET    /repos/:o/:r/issues             — list issues (state filter)
//!   PATCH  /repos/:o/:r/issues/:n          — update issue (close/reopen)
//!   POST   /repos/:o/:r/issues/:n/comments — add comment
//!   GET    /repos/:o/:r/issues/:n/comments — list comments
//!   POST   /repos/:o/:r/labels             — create label
//!   GET    /repos/:o/:r/labels             — list labels
//!   POST   /repos/:o/:r/milestones         — create milestone
//!   GET    /repos/:o/:r/milestones         — list milestones

mod common;

use common::{create_repo, register_user, spawn_test_app, spawn_test_app_on_env_db};

const PW: &str = "Qz7$wRtm";

async fn setup(suffix: &str) -> (String, String, String, String) {
    let base = spawn_test_app().await;
    let owner = format!("issueuser{suffix}");
    let token = register_user(&base, &owner, &format!("issueuser{suffix}@example.com"), PW).await;
    let repo = format!("issuerepo{suffix}");
    create_repo(&base, &token, &repo).await;
    (base, token, owner, repo)
}

// ── Issues ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_create_and_list_issues() {
    let (base, token, owner, repo) = setup("1").await;
    let client = reqwest::Client::new();

    for title in &[
        "Bug: crash on startup",
        "Feature: dark mode",
        "Docs: update readme",
    ] {
        let resp = client
            .post(format!("{}/api/v1/repos/{}/{}/issues", base, owner, repo))
            .bearer_auth(&token)
            .json(&serde_json::json!({"title": title}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 201, "create issue '{}' failed", title);
    }

    let resp = client
        .get(format!("{}/api/v1/repos/{}/{}/issues", base, owner, repo))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let issues = body["data"].as_array().unwrap();
    assert_eq!(issues.len(), 3);
}

#[tokio::test]
async fn label_assignee_and_state_filters_compose_before_pagination() {
    let (base, token, owner, repo) = setup("filters").await;
    let client = reqwest::Client::new();
    let root = format!("{base}/api/v1/repos/{owner}/{repo}");
    let issues = format!("{root}/issues");
    let label: serde_json::Value = client
        .post(format!("{root}/labels"))
        .bearer_auth(&token)
        .json(&serde_json::json!({"name":"documentation", "color":"#3874de"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let label_id = label["id"].as_i64().unwrap().to_string();
    for title in ["Unassigned documentation", "Assigned documentation"] {
        let assignees = if title.starts_with("Assigned") {
            vec![&owner]
        } else {
            Vec::new()
        };
        let issue: serde_json::Value = client
            .post(&issues).bearer_auth(&token)
            .json(&serde_json::json!({"title":title, "labels":["documentation"], "assignees":assignees}))
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        if !assignees.is_empty() {
            client
                .patch(format!("{issues}/{}", issue["number"]))
                .bearer_auth(&token)
                .json(&serde_json::json!({"state":"closed"}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
    }
    let filtered: serde_json::Value = client
        .get(&issues)
        .query(&[
            ("label_id", label_id.as_str()),
            ("assignee", owner.as_str()),
            ("state", "all"),
            ("milestone", "none"),
            ("per_page", "1"),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered["pagination"]["total"], 1);
    assert_eq!(filtered["data"][0]["title"], "Assigned documentation");
    assert_eq!(filtered["data"][0]["state"], "closed");

    let all_labelled: serde_json::Value = client
        .get(&issues)
        .query(&[
            ("labels", "documentation"),
            ("state", "all"),
            ("per_page", "1"),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all_labelled["pagination"]["total"], 2);
    assert_eq!(all_labelled["data"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn repository_label_counts_match_the_issue_filters() {
    use rg_db::entities::issue;
    use sea_orm::{sea_query::Expr, ColumnTrait, EntityTrait, QueryFilter};
    use serde_json::{json, Value};

    let (base, db) = spawn_test_app_on_env_db().await;
    let owner = "label-counter";
    let token = register_user(&base, owner, "label-counter@example.test", PW).await;
    let client = reqwest::Client::new();
    let api = format!("{base}/api/v1/repos");
    for repo in ["triage", "other-project"] {
        client
            .post(&api)
            .bearer_auth(&token)
            .json(&json!({"name":repo, "is_private":true}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        client
            .post(format!("{api}/{owner}/{repo}/labels"))
            .bearer_auth(&token)
            .json(&json!({"name":"bug", "color":"#a52648"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    let repo_url = format!("{api}/{owner}/triage");
    let url = format!("{repo_url}/labels");
    client
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({"name":"unused", "color":"#276abe"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    for (repo, title) in [
        ("triage", "Open"),
        ("triage", "Closed"),
        ("triage", "Removed"),
        ("other-project", "Elsewhere"),
    ] {
        let result: Value = client
            .post(format!("{api}/{owner}/{repo}/issues"))
            .bearer_auth(&token)
            .json(&json!({"title":title, "labels":["bug"]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        match title {
            "Closed" => {
                client
                    .patch(format!("{repo_url}/issues/{}", result["number"]))
                    .bearer_auth(&token)
                    .json(&json!({"state":"closed"}))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
            }
            "Removed" => {
                issue::Entity::update_many()
                    .filter(issue::Column::Id.eq(result["id"].as_i64().unwrap()))
                    .col_expr(issue::Column::DeletedAt, Expr::value(chrono::Utc::now()))
                    .exec(&db)
                    .await
                    .unwrap();
            }
            _ => {}
        }
    }
    let counted = format!("{url}?include_counts=true");
    assert_eq!(client.get(&counted).send().await.unwrap().status(), 401);
    let original: Value = client
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(original[0].get("open_issues").is_none());
    assert!(original[0].get("closed_issues").is_none());
    let counts: Value = client
        .get(&counted)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(counts[0]["name"], "bug");
    assert_eq!(counts[1]["name"], "unused");
    assert_eq!(counts[1]["open_issues"], 0);
    assert_eq!(counts[1]["closed_issues"], 0);
    for state in ["open", "closed"] {
        let listed: Value = client
            .get(format!(
                "{repo_url}/issues?state={state}&label_id={}",
                counts[0]["id"]
            ))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(counts[0][format!("{state}_issues")], 1);
        assert_eq!(
            counts[0][format!("{state}_issues")],
            listed["pagination"]["total"]
        );
    }
}

#[tokio::test]
async fn issue_search_and_sort_precede_pagination() {
    use rg_db::entities::issue;
    use sea_orm::{sea_query::Expr, ColumnTrait, EntityTrait, QueryFilter};
    use serde_json::{json, Value};

    let (base, db) = spawn_test_app_on_env_db().await;
    let owner = "issue-search-owner";
    let token = register_user(&base, owner, "issue-search-owner@example.test", PW).await;
    let client = reqwest::Client::new();
    let repo_url = format!("{base}/api/v1/repos");
    let created = client
        .post(&repo_url)
        .bearer_auth(&token)
        .json(&json!({"name":"searchable", "is_private":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let issues_url = format!("{repo_url}/{owner}/searchable/issues");
    let created_at = "2026-01-01T00:00:00Z"
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap();

    for (title, body, state, update_day, deleted) in [
        ("100%_Pass! checklist", "", "open", 9, false),
        ("Body match", "Saw 100%_pass!", "open", 4, false),
        ("100xxPass! wildcard decoy", "", "open", 9, false),
        ("100%_Pass! closed", "", "closed", 9, false),
        ("100%_Pass! deleted", "", "open", 9, true),
    ] {
        let result: Value = client
            .post(&issues_url)
            .bearer_auth(&token)
            .json(&json!({"title":title,"body":body}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        issue::Entity::update_many()
            .filter(issue::Column::Id.eq(result["id"].as_i64().unwrap()))
            .col_expr(issue::Column::State, Expr::value(state))
            .col_expr(issue::Column::CreatedAt, Expr::value(created_at))
            .col_expr(
                issue::Column::UpdatedAt,
                Expr::value(created_at + chrono::Days::new(update_day)),
            )
            .col_expr(
                issue::Column::DeletedAt,
                Expr::value(deleted.then_some(created_at)),
            )
            .exec(&db)
            .await
            .unwrap();
    }

    let options = [("state", "open"), ("q", " 100%_PASS! "), ("per_page", "1")];
    assert_eq!(
        client
            .get(&issues_url)
            .query(&options)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for (sort, page, first_title) in [
        ("newest", "1", "Body match"),
        ("newest", "2", "100%_Pass! checklist"),
        ("oldest", "1", "100%_Pass! checklist"),
        ("recently_updated", "1", "100%_Pass! checklist"),
        ("least_recently_updated", "1", "Body match"),
    ] {
        let result: Value = client
            .get(&issues_url)
            .bearer_auth(&token)
            .query(&options)
            .query(&[("sort", sort), ("page", page)])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["pagination"]["total"], 2);
        assert_eq!(result["data"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["data"][0]["title"], first_title,
            "{sort} page {page}"
        );
    }
    let too_long = client
        .get(&issues_url)
        .bearer_auth(&token)
        .query(&[("q", "x".repeat(201))])
        .send()
        .await
        .unwrap();
    assert_eq!(too_long.status(), 400);
}

#[tokio::test]
async fn test_close_and_reopen_issue() {
    let (base, token, owner, repo) = setup("2").await;
    let client = reqwest::Client::new();

    let issue: serde_json::Value = client
        .post(format!("{}/api/v1/repos/{}/{}/issues", base, owner, repo))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "Close me"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = issue["number"].as_i64().unwrap();

    // Close
    let resp = client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/issues/{}",
            base, owner, repo, number
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"state": "closed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let updated: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(updated["state"], "closed");

    // Reopen
    let resp = client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/issues/{}",
            base, owner, repo, number
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"state": "open"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let reopened: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(reopened["state"], "open");
}

#[tokio::test]
async fn test_issue_state_filter() {
    let (base, token, owner, repo) = setup("3").await;
    let client = reqwest::Client::new();

    // Create 3 issues
    let mut numbers = vec![];
    for i in 1..=3 {
        let issue: serde_json::Value = client
            .post(format!("{}/api/v1/repos/{}/{}/issues", base, owner, repo))
            .bearer_auth(&token)
            .json(&serde_json::json!({"title": format!("Issue {}", i)}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        numbers.push(issue["number"].as_i64().unwrap());
    }

    // Close the first one
    client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/issues/{}",
            base, owner, repo, numbers[0]
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"state": "closed"}))
        .send()
        .await
        .unwrap();

    // List open — should be 2
    let body: serde_json::Value = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/issues?state=open",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["data"].as_array().unwrap().len(),
        2,
        "should have 2 open issues"
    );

    // List closed — should be 1
    let body: serde_json::Value = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/issues?state=closed",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["data"].as_array().unwrap().len(),
        1,
        "should have 1 closed issue"
    );
}

#[tokio::test]
async fn test_issue_comments() {
    let (base, token, owner, repo) = setup("4").await;
    let client = reqwest::Client::new();

    let issue: serde_json::Value = client
        .post(format!("{}/api/v1/repos/{}/{}/issues", base, owner, repo))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "Commented issue"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = issue["number"].as_i64().unwrap();

    // Add two comments
    for body_text in &["First comment", "Second comment"] {
        let resp = client
            .post(format!(
                "{}/api/v1/repos/{}/{}/issues/{}/comments",
                base, owner, repo, number
            ))
            .bearer_auth(&token)
            .json(&serde_json::json!({"body": body_text}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 201, "add comment failed: {}", resp.status());
    }

    // List comments
    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/issues/{}/comments",
            base, owner, repo, number
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let comments: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(comments.as_array().unwrap().len(), 2);
}

// ── Labels ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_create_and_list_labels() {
    let (base, token, owner, repo) = setup("5").await;
    let client = reqwest::Client::new();

    for (name, color) in &[
        ("bug", "#ee0701"),
        ("enhancement", "#84b6eb"),
        ("docs", "#0075ca"),
    ] {
        let resp = client
            .post(format!("{}/api/v1/repos/{}/{}/labels", base, owner, repo))
            .bearer_auth(&token)
            .json(&serde_json::json!({"name": name, "color": color}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 201, "create label '{}' failed", name);
    }

    let resp = client
        .get(format!("{}/api/v1/repos/{}/{}/labels", base, owner, repo))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let labels: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(labels.as_array().unwrap().len(), 3);
}

// ── Milestones ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_create_and_list_milestones() {
    let (base, token, owner, repo) = setup("6").await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!(
            "{}/api/v1/repos/{}/{}/milestones",
            base, owner, repo
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "title": "v1.0",
            "description": "First stable release",
            "due_date": "2026-12-31"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        201,
        "create milestone failed: {}",
        resp.status()
    );
    let ms: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(ms["title"], "v1.0");

    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/milestones",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let mss: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(mss.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn test_update_and_delete_milestone() {
    let (base, token, owner, repo) = setup("7").await;
    let client = reqwest::Client::new();

    let ms: serde_json::Value = client
        .post(format!(
            "{}/api/v1/repos/{}/{}/milestones",
            base, owner, repo
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "beta"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ms_id = ms["id"].as_i64().unwrap();

    // Update
    let resp = client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/milestones/{}",
            base, owner, repo, ms_id
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"state": "closed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let updated: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(updated["state"], "closed");

    // Delete
    let resp = client
        .delete(format!(
            "{}/api/v1/repos/{}/{}/milestones/{}",
            base, owner, repo, ms_id
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "delete milestone failed: {}",
        resp.status()
    );
}

// ── Length bounds ────────────────────────────────────────────────────────────

/// B4-1 / B4-8: the documented optional-text bounds used to be inert. Every
/// call site ended in `.ok()`, so an oversized body was silently accepted and
/// stored; the only effective ceiling was axum's default 2 MiB request limit.
///
/// The contract now: exactly at the bound is accepted, one byte over is 400 —
/// on both the create and the update path.
#[tokio::test]
async fn oversized_optional_text_is_rejected_not_silently_accepted() {
    let (base, token, owner, repo) = setup("len").await;
    let client = reqwest::Client::new();
    let issues = format!("{base}/api/v1/repos/{owner}/{repo}/issues");
    let limit = rg_http::api::validation::MAX_BODY_LEN;

    let resp = client
        .post(&issues)
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "at limit", "body": "a".repeat(limit)}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        201,
        "a body of exactly MAX_BODY_LEN must still be accepted"
    );

    let resp = client
        .post(&issues)
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "over limit", "body": "a".repeat(limit + 1)}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "a body one byte over MAX_BODY_LEN must be rejected, not stored"
    );

    let resp = client
        .post(&issues)
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "update target"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let created: serde_json::Value = resp.json().await.unwrap();
    let number = created["number"].as_i64().expect("issue number");

    let resp = client
        .patch(format!("{issues}/{number}"))
        .bearer_auth(&token)
        .json(&serde_json::json!({"body": "a".repeat(limit + 1)}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "PATCH must reject an oversized body as well"
    );
}

/// The label description bound (255) was inert for the same reason.
#[tokio::test]
async fn oversized_label_description_is_rejected() {
    let (base, token, owner, repo) = setup("lenlbl").await;
    let client = reqwest::Client::new();
    let labels = format!("{base}/api/v1/repos/{owner}/{repo}/labels");
    let limit = rg_http::api::validation::MAX_LABEL_DESC_LEN;

    let resp = client
        .post(&labels)
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "name": "ok-desc",
            "color": "#ff5500",
            "description": "a".repeat(limit),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        201,
        "description of exactly the bound is fine"
    );

    let resp = client
        .post(&labels)
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "name": "long-desc",
            "color": "#ff5500",
            "description": "a".repeat(limit + 1),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        400,
        "description one byte over MAX_LABEL_DESC_LEN must be rejected"
    );
}
