//! P1 D: cross-repository work items and search conditions.

mod common;

use common::{create_repo, register_full, spawn_test_app_with_root};
use reqwest::{Client, RequestBuilder, StatusCode};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value};
use serde_json::{json, Value as JsonValue};

async fn json_response(request: RequestBuilder, status: StatusCode) -> JsonValue {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(actual, status, "status {actual} body {body:?}");
    if body.trim().is_empty() {
        return JsonValue::Null;
    }
    serde_json::from_str(&body)
        .unwrap_or_else(|e| panic!("parse {e}: status {actual} body {body:?}"))
}

async fn exec(db: &rg_db::DatabaseConnection, sql: &str, values: Vec<Value>) {
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Sqlite,
        sql,
        values,
    ))
    .await
    .unwrap();
}

async fn scalar_i64(db: &rg_db::DatabaseConnection, sql: &str, values: Vec<Value>) -> i64 {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql,
            values,
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get_by_index::<i64>(0).unwrap()
}

async fn insert_pr(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    number: i64,
    author_id: i64,
    head_sha: &str,
) -> i64 {
    exec(
        db,
        "INSERT INTO pull_requests (repo_id, number, title, body, state, is_draft, \
         auto_merge_enabled, author_id, head_branch, base_branch, head_sha, created_at, updated_at) \
         VALUES (?, ?, ?, NULL, 'open', 0, 0, ?, ?, 'main', ?, ?, ?)",
        vec![
            repo_id.into(),
            number.into(),
            format!("PR {number}").into(),
            author_id.into(),
            format!("topic-{number}").into(),
            head_sha.into(),
            format!("2026-01-01 00:00:{:02}", number % 60).into(),
            format!("2026-01-01 00:00:{:02}", number % 60).into(),
        ],
    )
    .await;
    scalar_i64(
        db,
        "SELECT id FROM pull_requests WHERE repo_id = ? AND number = ?",
        vec![repo_id.into(), number.into()],
    )
    .await
}

async fn insert_review_request(
    db: &rg_db::DatabaseConnection,
    pr_id: i64,
    reviewer_id: i64,
    requester_id: i64,
    created_at: &str,
) {
    exec(
        db,
        "INSERT INTO pr_reviewer_requests (pr_id, reviewer_id, requested_by_id, created_at) \
         VALUES (?, ?, ?, ?)",
        vec![
            pr_id.into(),
            reviewer_id.into(),
            requester_id.into(),
            created_at.into(),
        ],
    )
    .await
}

#[tokio::test]
async fn work_items_paginate_beyond_preview_and_hide_unreadable_repositories() {
    let (base, db, _) = spawn_test_app_with_root().await;
    let (owner, owner_id) = register_full(&base, "work-owner", "work-owner@example.com").await;
    let (reviewer, reviewer_id) =
        register_full(&base, "work-reader", "work-reader@example.com").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let repo_id = create_repo(&base, &owner, "work-busy").await;

    // 120 assigned issues: more than the old 100-candidate and 8-row caps.
    for number in 1..=120 {
        exec(
            &db,
            "INSERT INTO issues (repo_id, number, title, body, state, author_id, assignee_id, \
             labels, created_at, updated_at, is_pinned, is_locked) \
             VALUES (?, ?, ?, NULL, 'open', ?, ?, NULL, ?, ?, 0, 0)",
            vec![
                repo_id.into(),
                number.into(),
                format!("Issue {number}").into(),
                owner_id.into(),
                reviewer_id.into(),
                format!("2026-01-01 00:{:02}:00", number / 60).into(),
                format!("2026-01-01 00:{:02}:00", number / 60).into(),
            ],
        )
        .await;
    }
    let mut seen = Vec::new();
    for page in 1..=3 {
        let result = json_response(
            client
                .get(format!(
                    "{api}/users/me/work-items?section=assigned_issues&page={page}&per_page=50"
                ))
                .bearer_auth(&reviewer),
            StatusCode::OK,
        )
        .await;
        assert_eq!(result["pagination"]["total"], 120);
        assert_eq!(result["pagination"]["has_next"], page < 3);
        seen.extend(
            result["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["number"].as_i64().unwrap()),
        );
    }
    assert_eq!(seen.len(), 120);
    let unique: std::collections::HashSet<_> = seen.iter().copied().collect();
    assert_eq!(
        unique.len(),
        120,
        "pagination must be stable with no duplicates"
    );
    // `/users/me/work` preview still caps at 8; the new endpoint is the list.
    let preview = json_response(
        client
            .get(format!("{api}/users/me/work"))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["assigned_issues"].as_array().unwrap().len(), 8);

    // 12 pending review requests (> 8 preview).
    let mut pr_ids = Vec::new();
    for number in 1..=12 {
        let pr_id = insert_pr(&db, repo_id, number, owner_id, &format!("sha-{number}")).await;
        insert_review_request(&db, pr_id, reviewer_id, owner_id, "2026-01-02 00:00:00").await;
        pr_ids.push(pr_id);
    }
    let reviews = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews&per_page=100"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(reviews["pagination"]["total"], 12);
    assert_eq!(reviews["data"].as_array().unwrap().len(), 12);

    // Private repository: visible while collaborator, hidden after revocation
    // (including totals). Same-named public repo under another owner stays.
    let private = json_response(
        client
            .post(format!("{api}/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "work-private", "is_private": true})),
        StatusCode::CREATED,
    )
    .await;
    let private_id = private["id"].as_i64().unwrap();
    json_response(
        client
            .post(format!("{api}/repos/work-owner/work-private/collaborators"))
            .bearer_auth(&owner)
            .json(&json!({"username": "work-reader", "permission": "read"})),
        StatusCode::CREATED,
    )
    .await;
    let private_pr = insert_pr(&db, private_id, 1, owner_id, "private-sha").await;
    insert_review_request(
        &db,
        private_pr,
        reviewer_id,
        owner_id,
        "2026-01-03 00:00:00",
    )
    .await;
    let visible = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews&per_page=100"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(visible["pagination"]["total"], 13);

    let (other_owner, other_id) =
        register_full(&base, "work-other", "work-other@example.com").await;
    let other_repo = create_repo(&base, &other_owner, "work-busy").await;
    let same_name_pr = insert_pr(&db, other_repo, 1, other_id, "same-name").await;
    insert_review_request(
        &db,
        same_name_pr,
        reviewer_id,
        other_id,
        "2026-01-03 00:00:00",
    )
    .await;
    let both = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews&per_page=100"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(both["pagination"]["total"], 14);
    let owners: std::collections::HashSet<_> = both["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["owner"].as_str().unwrap().to_string())
        .collect();
    assert!(owners.contains("work-owner"));
    assert!(owners.contains("work-other"));

    // Revoking the collaborator removes the private repository row and count.
    json_response(
        client
            .delete(format!(
                "{api}/repos/work-owner/work-private/collaborators/{reviewer_id}"
            ))
            .bearer_auth(&owner),
        StatusCode::NO_CONTENT,
    )
    .await;
    let after_revoke = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews&per_page=100"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_revoke["pagination"]["total"], 13);
    assert!(after_revoke["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["repo"] != "work-private"));

    // Org (namespace) filter narrows before pagination.
    let org_filtered = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews&org=work-other&per_page=100"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(org_filtered["pagination"]["total"], 1);
    assert_eq!(org_filtered["data"][0]["owner"], "work-other");

    // Unauthorized callers get 401; invalid sections get 400.
    assert_eq!(
        client
            .get(format!("{api}/users/me/work-items?section=assigned_issues"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{api}/users/me/work-items?section=nope"))
            .bearer_auth(&reviewer)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn work_items_reinvite_and_head_change_rules_hold_across_pages() {
    let (base, db, _) = spawn_test_app_with_root().await;
    let (owner, owner_id) =
        register_full(&base, "reinvite-owner", "reinvite-owner@example.com").await;
    let (reviewer, reviewer_id) =
        register_full(&base, "reinvite-reader", "reinvite-reader@example.com").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let repo_id = create_repo(&base, &owner, "reinvite-repo").await;

    let pr_id = insert_pr(&db, repo_id, 1, owner_id, "head-1").await;
    insert_review_request(&db, pr_id, reviewer_id, owner_id, "2026-01-01 00:00:00").await;

    // Pending initially.
    let before = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(before["pagination"]["total"], 1);

    // A submitted review on the current head satisfies the invitation.
    exec(
        &db,
        "INSERT INTO pr_reviews (pr_id, repo_id, reviewer_id, action, body, commit_id, created_at) \
         VALUES (?, ?, ?, 'approve', NULL, 'head-1', '2026-01-01 00:01:00')",
        vec![pr_id.into(), repo_id.into(), reviewer_id.into()],
    )
    .await;
    let after_review = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_review["pagination"]["total"], 0);
    assert_eq!(after_review["data"], json!([]));

    // A new head makes the old review stale: pending again.
    exec(
        &db,
        "UPDATE pull_requests SET head_sha = 'head-2' WHERE id = ?",
        vec![pr_id.into()],
    )
    .await;
    let after_head = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_head["pagination"]["total"], 1);
    assert_eq!(after_head["data"][0]["head_sha"], "head-2");

    // Re-invitation after a review creates a new pending invitation.
    exec(
        &db,
        "UPDATE pull_requests SET head_sha = 'head-1' WHERE id = ?",
        vec![pr_id.into()],
    )
    .await;
    exec(
        &db,
        "UPDATE pr_reviewer_requests SET created_at = '2026-01-01 00:02:00' \
         WHERE pr_id = ? AND reviewer_id = ?",
        vec![pr_id.into(), reviewer_id.into()],
    )
    .await;
    let after_reinvite = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=requested_reviews"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_reinvite["pagination"]["total"], 1);

    // CI sections, notifications and authored pulls.
    for (number, status) in [(1, "failed"), (2, "pending"), (3, "success")] {
        exec(
            &db,
            "INSERT INTO pipelines (repo_id, commit_sha, ref_name, status, trigger_type, \
             triggered_by, created_at) VALUES (?, ?, ?, ?, 'manual', ?, '2026-01-04 00:00:00')",
            vec![
                repo_id.into(),
                format!("sha-{number}").into(),
                format!("refs/heads/topic-{number}").into(),
                status.into(),
                reviewer_id.into(),
            ],
        )
        .await;
    }
    let failed = json_response(
        client
            .get(format!("{api}/users/me/work-items?section=failed_ci"))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(failed["pagination"]["total"], 1);
    assert_eq!(failed["data"][0]["status"], "failed");
    let pending = json_response(
        client
            .get(format!("{api}/users/me/work-items?section=pending_ci"))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(pending["pagination"]["total"], 1);

    exec(
        &db,
        "INSERT INTO notifications (user_id, event_type, title, body, repo_id, is_read, created_at) \
         VALUES (?, 'issue', 'Unread one', NULL, ?, 0, '2026-01-05 00:00:00')",
        vec![reviewer_id.into(), repo_id.into()],
    )
    .await;
    exec(
        &db,
        "INSERT INTO notifications (user_id, event_type, title, body, repo_id, is_read, created_at) \
         VALUES (?, 'issue', 'Read one', NULL, ?, 1, '2026-01-05 00:00:00')",
        vec![reviewer_id.into(), repo_id.into()],
    )
    .await;
    let unread = json_response(
        client
            .get(format!(
                "{api}/users/me/work-items?section=unread_notifications"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(unread["pagination"]["total"], 1);
    assert_eq!(unread["data"][0]["title"], "Unread one");

    // Authored pulls created by the reviewer.
    exec(
        &db,
        "INSERT INTO pull_requests (repo_id, number, title, body, state, is_draft, \
         auto_merge_enabled, author_id, head_branch, base_branch, head_sha, created_at, updated_at) \
         VALUES (?, 9, 'Mine', NULL, 'open', 0, 0, ?, 'mine', 'main', 'm', \
         '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
        vec![repo_id.into(), reviewer_id.into()],
    )
    .await;
    let authored = json_response(
        client
            .get(format!("{api}/users/me/work-items?section=authored_pulls"))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(authored["pagination"]["total"], 1);
    assert_eq!(authored["data"][0]["number"], 9);
}

#[tokio::test]
async fn search_conditions_apply_before_pagination() {
    let (base, db, _) = spawn_test_app_with_root().await;
    let (owner, owner_id) = register_full(&base, "search-owner", "search-owner@example.com").await;
    let (reviewer, reviewer_id) =
        register_full(&base, "search-reader", "search-reader@example.com").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let repo_name = "search-conditions";
    let repo_id = create_repo(&base, &owner, repo_name).await;

    json_response(
        client
            .post(format!("{api}/repos/search-owner/{repo_name}/labels"))
            .bearer_auth(&owner)
            .json(&json!({"name": "bug", "color": "#ff0000"})),
        StatusCode::CREATED,
    )
    .await;

    // Three assigned issues, three labelled issues, five bare issues.
    for i in 1..=3 {
        json_response(
            client
                .post(format!("{api}/repos/search-owner/{repo_name}/issues"))
                .bearer_auth(&owner)
                .json(&json!({"title": format!("assigned {i}"), "assignees": ["search-reader"]})),
            StatusCode::CREATED,
        )
        .await;
    }
    for i in 1..=3 {
        json_response(
            client
                .post(format!("{api}/repos/search-owner/{repo_name}/issues"))
                .bearer_auth(&owner)
                .json(&json!({"title": format!("labelled {i}"), "labels": ["bug"]})),
            StatusCode::CREATED,
        )
        .await;
    }
    for i in 1..=5 {
        json_response(
            client
                .post(format!("{api}/repos/search-owner/{repo_name}/issues"))
                .bearer_auth(&owner)
                .json(&json!({"title": format!("bare {i}")})),
            StatusCode::CREATED,
        )
        .await;
    }

    let no_assignee = json_response(
        client
            .get(format!(
                "{api}/search?type=issues&no_assignee=true&per_page=2&page=1"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(no_assignee["applied_filters"], json!(["no_assignee"]));
    assert_eq!(no_assignee["total"], 8);
    assert_eq!(no_assignee["results"].as_array().unwrap().len(), 2);
    assert!(no_assignee["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| !hit["title"].as_str().unwrap().starts_with("assigned")));

    let no_label = json_response(
        client
            .get(format!(
                "{api}/search?type=issues&no_label=true&per_page=2&page=1"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(no_label["total"], 8);
    assert!(no_label["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|hit| !hit["title"].as_str().unwrap().starts_with("labelled")));

    // PR fixtures: pending review request, approved request, success check,
    // failure check, and a private repo invisible to the reviewer.
    let mut pr_ids = Vec::new();
    for number in 1..=6 {
        let pr_id = insert_pr(&db, repo_id, number, owner_id, &format!("head-{number}")).await;
        pr_ids.push(pr_id);
    }
    insert_review_request(&db, pr_ids[0], reviewer_id, owner_id, "2026-01-01 00:00:00").await;
    insert_review_request(&db, pr_ids[1], reviewer_id, owner_id, "2026-01-01 00:00:00").await;
    exec(
        &db,
        "INSERT INTO pr_reviews (pr_id, repo_id, reviewer_id, action, body, commit_id, created_at) \
         VALUES (?, ?, ?, 'approve', NULL, 'head-2', '2026-01-01 00:01:00')",
        vec![pr_ids[1].into(), repo_id.into(), reviewer_id.into()],
    )
    .await;
    // head-3 has success, head-4 has failure, head-5 and head-6 are pending.
    for (number, state) in [(3, "success"), (4, "failure"), (5, "pending")] {
        exec(
            &db,
            "INSERT INTO commit_statuses (repo_id, sha, state, context, creator_id, created_at, updated_at) \
             VALUES (?, ?, ?, 'ci', ?, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
            vec![
                repo_id.into(),
                format!("head-{number}").into(),
                state.into(),
                owner_id.into(),
            ],
        )
        .await;
    }
    let requested = json_response(
        client
            .get(format!(
                "{api}/search?type=prs&review_requested=@me&per_page=1"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(requested["total"], 1);
    assert_eq!(requested["results"][0]["number"], 1);

    let success = json_response(
        client
            .get(format!("{api}/search?type=prs&checks=success&per_page=1"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(success["total"], 1);
    assert_eq!(success["results"][0]["number"], 3);
    let failure = json_response(
        client
            .get(format!("{api}/search?type=prs&checks=failure&per_page=1"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(failure["total"], 1);
    assert_eq!(failure["results"][0]["number"], 4);
    let pending = json_response(
        client
            .get(format!("{api}/search?type=prs&checks=pending&per_page=1"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    // head-1, head-2, head-6 have no statuses; head-5 has a pending status.
    assert_eq!(pending["total"], 4);
    assert_eq!(pending["results"].as_array().unwrap().len(), 1);

    // A private repository excluded from search and work items for a stranger.
    let private = json_response(
        client
            .post(format!("{api}/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "search-private", "is_private": true})),
        StatusCode::CREATED,
    )
    .await;
    let private_id = private["id"].as_i64().unwrap();
    let private_pr = insert_pr(&db, private_id, 1, owner_id, "private-sha").await;
    insert_review_request(
        &db,
        private_pr,
        reviewer_id,
        owner_id,
        "2026-01-01 00:00:00",
    )
    .await;
    let requested_after = json_response(
        client
            .get(format!(
                "{api}/search?type=prs&review_requested=@me&per_page=1"
            ))
            .bearer_auth(&reviewer),
        StatusCode::OK,
    )
    .await;
    assert_eq!(requested_after["total"], 1);
}

#[test]
fn openapi_documents_work_items_and_search_conditions() {
    let spec: JsonValue = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    let work = &spec["paths"]["/users/me/work-items"]["get"];
    assert!(work.is_object(), "work-items route missing from OpenAPI");
    let work_params: Vec<&str> = work["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|param| param["name"].as_str())
        .collect();
    for expected in ["section", "org", "page", "per_page"] {
        assert!(
            work_params.contains(&expected),
            "{expected} missing: {work_params:?}"
        );
    }
    let search = &spec["paths"]["/search"]["get"];
    let search_params: Vec<&str> = search["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|param| param["name"].as_str())
        .collect();
    for expected in [
        "review_requested",
        "checks",
        "no_assignee",
        "no_label",
        "milestone",
        "mentions",
        "participant",
        "owner",
        "archived",
    ] {
        assert!(
            search_params.contains(&expected),
            "{expected} missing: {search_params:?}"
        );
    }
}

#[tokio::test]
async fn work_item_rows_decode_on_each_backend() {
    let (base, _) = common::spawn_test_app_on_env_db().await;
    let (token, _) = register_full(&base, "inbox-db", "inbox-db@example.test").await;
    create_repo(&base, &token, "inbox").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let issue = json_response(
        client
            .post(format!("{api}/repos/inbox-db/inbox/issues"))
            .bearer_auth(&token)
            .json(&json!({"title":"work item","assignees":["inbox-db"]})),
        StatusCode::CREATED,
    )
    .await;
    for section in [
        "assigned_issues",
        "requested_reviews",
        "authored_pulls",
        "failed_ci",
        "pending_ci",
        "unread_notifications",
    ] {
        let response = json_response(
            client
                .get(format!("{api}/users/me/work-items?section={section}"))
                .bearer_auth(&token),
            StatusCode::OK,
        )
        .await;
        if section == "assigned_issues" {
            assert_eq!(response["pagination"]["total"], 1);
            let row = &response["data"][0];
            assert_eq!(row["owner"], "inbox-db");
            assert_eq!(row["repo"], "inbox");
            assert_eq!(row["number"], issue["number"]);
            assert_eq!(row["title"], "work item");
            assert!(row["updated_at"].is_string());
        }
    }
    let hits = json_response(
        client
            .get(format!(
                "{api}/search?type=issues&no_label=true&no_assignee=true"
            ))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await;
    assert_eq!(hits["applied_filters"], json!(["no_assignee", "no_label"]));
}
