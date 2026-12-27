//! Branch protection and search use the same targeted review dismissal.
//! Run with a disposable IRONFORGE_TEST_DATABASE_URL for PostgreSQL or MySQL.

mod common;

use common::{build_test_app_state, register_full};
use reqwest::{Client, RequestBuilder, StatusCode};
use rg_core::pull_request::{MergeError, MergeStrategy};
use rg_db::{
    ops::{pr_event_ops, pr_review_ops, pull_request_ops, repo_event_ops},
    DatabaseConnection,
};
use serde_json::{json, Value};
use std::path::Path;

async fn serve(db: &DatabaseConnection, root: &Path) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let app = rg_http::create_router_for_test(build_test_app_state(db.clone(), root.to_owned()));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, task)
}

async fn request(request: RequestBuilder, expected: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, expected, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn review_gate(readiness: &Value) -> &Value {
    readiness["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|gate| gate["code"] == "REQUIRED_APPROVALS_MISSING")
        .unwrap()
}

async fn assert_review_status(
    client: &Client,
    base: &str,
    owner_token: &str,
    approver: Option<i64>,
) -> Value {
    let readiness = request(
        client
            .get(format!(
                "{base}/repos/dismiss-owner/work/pulls/1/merge-readiness"
            ))
            .bearer_auth(owner_token),
        StatusCode::OK,
    )
    .await;
    let gate = review_gate(&readiness);
    assert_eq!(
        gate["result"],
        if approver.is_some() { "PASS" } else { "FAIL" },
        "{readiness}"
    );
    assert_eq!(
        gate["observed"]["approved_by"],
        json!(approver.into_iter().collect::<Vec<_>>())
    );
    assert_eq!(gate["observed"]["current"], i64::from(approver.is_some()));
    assert_eq!(readiness["ready"], approver.is_some(), "{readiness}");

    let search = request(
        client
            .get(format!("{base}/search"))
            .query(&[
                ("type", "prs"),
                ("repo", "dismiss-owner/work"),
                ("review_status", "approved"),
            ])
            .bearer_auth(owner_token),
        StatusCode::OK,
    )
    .await;
    assert_eq!(search["total"], usize::from(approver.is_some()), "{search}");
    if approver.is_some() {
        assert_eq!(search["results"][0]["number"], 1, "{search}");
    }
    readiness
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dismissing_the_latest_approval_blocks_protected_merge_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repos");
    std::fs::create_dir(&root).unwrap();
    let db_url = std::env::var("IRONFORGE_TEST_DATABASE_URL")
        .unwrap_or_else(|_| format!("sqlite://{}/test.db?mode=rwc", dir.path().display()));
    let db = rg_db::connect_with_pool(&db_url, 8, 60, 2).await.unwrap();
    rg_db::run_migrations(&db).await.unwrap();
    let (base, server) = serve(&db, &root).await;
    let host = base.strip_suffix("/api/v1").unwrap();
    let (owner, owner_id) = register_full(host, "dismiss-owner", "owner@example.com").await;
    let (reviewer, reviewer_id) =
        register_full(host, "dismiss-reviewer", "reviewer@example.com").await;
    let client = Client::new();
    let repo = format!("{base}/repos/dismiss-owner/work");
    let repo_id = request(
        client
            .post(format!("{base}/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "work", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    request(
        client
            .post(format!("{repo}/collaborators"))
            .bearer_auth(&owner)
            .json(&json!({"username": "dismiss-reviewer", "permission": "write"})),
        StatusCode::CREATED,
    )
    .await;
    request(
        client
            .post(format!("{repo}/branches/protection"))
            .bearer_auth(&owner)
            .json(
                &json!({"branch_name": "main", "require_approval": true, "required_approvals": 1}),
            ),
        StatusCode::CREATED,
    )
    .await;
    for branch in ["feature", "other"] {
        request(
            client
                .post(format!("{repo}/contents/{branch}.txt"))
                .bearer_auth(&owner)
                .json(&json!({"branch": branch, "message": "add file", "content": "change\n"})),
            StatusCode::OK,
        )
        .await;
        request(
            client
                .post(format!("{repo}/pulls"))
                .bearer_auth(&owner)
                .json(&json!({"head": branch, "base": "main", "title": branch})),
            StatusCode::CREATED,
        )
        .await;
    }
    let pr = pull_request_ops::find_by_repo_and_number(&db, repo_id, 1)
        .await
        .unwrap()
        .unwrap();
    let git_dir = root.join("dismiss-owner/work.git");
    let base_tip = rg_git::ops::rev_parse(&git_dir, "refs/heads/main").unwrap();
    let approve = || {
        request(
            client
                .post(format!("{repo}/pulls/1/reviews"))
                .bearer_auth(&reviewer)
                .json(&json!({"action": "approve"})),
            StatusCode::CREATED,
        )
    };
    let old = approve().await;
    let latest = approve().await;
    let latest_id = latest["id"].as_i64().unwrap();
    let dismiss = |number: i64, id: i64, token: &str| {
        client
            .post(format!("{repo}/pulls/{number}/reviews/{id}/dismiss"))
            .bearer_auth(token)
            .json(&json!({"message": "please review again"}))
    };

    // Exercise legacy entries without a target and with a self-reference.
    pr_review_ops::create(
        &db,
        rg_db::entities::pr_review::ActiveModel {
            pr_id: sea_orm::Set(pr.id),
            repo_id: sea_orm::Set(repo_id),
            reviewer_id: sea_orm::Set(reviewer_id),
            action: sea_orm::Set("dismiss".into()),
            commit_id: sea_orm::Set(pr.head_sha.clone()),
            created_at: sea_orm::Set(chrono::Utc::now()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    pr_event_ops::record(
        &db,
        repo_id,
        pr.id,
        Some(reviewer_id),
        "review_dismiss",
        None,
        json!({}),
    )
    .await
    .unwrap();
    request(
        client
            .post(format!("{repo}/pulls/1/reviews"))
            .bearer_auth(&reviewer)
            .json(&json!({"action": "dismiss"})),
        StatusCode::CREATED,
    )
    .await;
    assert_review_status(&client, &base, &owner, Some(reviewer_id)).await;

    request(dismiss(2, latest_id, &owner), StatusCode::NOT_FOUND).await;
    request(dismiss(1, latest_id, ""), StatusCode::UNAUTHORIZED).await;
    request(
        dismiss(1, old["id"].as_i64().unwrap(), &owner),
        StatusCode::OK,
    )
    .await;
    assert_review_status(&client, &base, &owner, Some(reviewer_id)).await;

    // Leave a separate earlier approval undismissed. It must stay superseded.
    let newest = approve().await;
    let target = newest["id"].as_i64().unwrap();
    let (a, b) = tokio::join!(
        dismiss(1, target, &owner).send(),
        dismiss(1, target, &owner).send()
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    let mut statuses = [a.status(), b.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let dismissal: Value = if a.status() == StatusCode::OK { a } else { b }
        .json()
        .await
        .unwrap();
    request(
        dismiss(1, dismissal["id"].as_i64().unwrap(), &owner),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // Ensure the old process and connection pool no longer serve reads.
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    db.close().await.unwrap();
    let db = rg_db::connect_with_pool(&db_url, 8, 60, 2).await.unwrap();
    let (base, server) = serve(&db, &root).await;
    let repo = format!("{base}/repos/dismiss-owner/work");
    let events = pr_event_ops::list_review_dismissals(&db, pr.id)
        .await
        .unwrap();
    let targeted: Vec<_> = events
        .iter()
        .filter(|event| pr_event_ops::dismissed_review_id(event) == Some(target))
        .collect();
    assert_eq!(targeted.len(), 1);
    assert_eq!(targeted[0].actor_id, Some(owner_id));
    assert_eq!(targeted[0].body.as_deref(), Some("please review again"));
    assert_eq!(
        pr_review_ops::list_by_pr(&db, pr.id)
            .await
            .unwrap()
            .iter()
            .filter(|review| review.action == "dismiss")
            .count(),
        4,
    );
    let outbox = repo_event_ops::list_after(&db, repo_id, 0, &["pull_request.review".into()], 100)
        .await
        .unwrap();
    assert_eq!(
        outbox
            .iter()
            .filter(|event| {
                serde_json::from_str::<Value>(event.payload.as_deref().unwrap()).unwrap()["data"]
                    ["dismissed_review_id"]
                    == target
            })
            .count(),
        1,
    );

    let readiness = assert_review_status(&client, &base, &owner, None).await;
    let merge = || {
        client
            .post(format!("{repo}/pulls/1/merge"))
            .bearer_auth(&owner)
            .json(&json!({"strategy": "merge"}))
    };
    let refused = request(merge(), StatusCode::FORBIDDEN).await;
    assert_eq!(
        refused["error"]["message"],
        review_gate(&readiness)["detail"]
    );

    // The final check also protects a merge that passed its initial check
    // before the dismissal and only acquires the merge claim afterward.
    let result = rg_core::pull_request::merge_pr_expecting_head(
        &db,
        &root,
        "dismiss-owner",
        "work",
        1,
        MergeStrategy::Merge,
        pr.head_sha.as_deref(),
    )
    .await;
    assert!(matches!(
        result,
        Err(MergeError::Core(rg_core::error::CoreError::Coded {
            code: "REQUIRED_APPROVALS_MISSING",
            ..
        }))
    ));
    assert_eq!(
        pull_request_ops::find_by_id(&db, pr.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "open"
    );
    assert_eq!(
        rg_git::ops::rev_parse(&git_dir, "refs/heads/main").unwrap(),
        base_tip
    );

    let renewed = request(
        client
            .post(format!("{repo}/pulls/1/reviews"))
            .bearer_auth(&reviewer)
            .json(&json!({"action": "approve"})),
        StatusCode::CREATED,
    )
    .await;
    let renewed_id = renewed["id"].as_i64().unwrap();
    assert_review_status(&client, &base, &owner, Some(reviewer_id)).await;

    // Hold the existing repository lock so the real merge pauses after its PR
    // claim. A dismissal cannot report success in this interval.
    let guard = rg_core::repo::ref_safety::lock_repositories(&[repo_id]).await;
    let pending = tokio::spawn(merge().send());
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if pull_request_ops::find_by_id(&db, pr.id)
                .await
                .unwrap()
                .unwrap()
                .state
                == "merging"
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let refused_dismiss = request(
        client
            .post(format!("{repo}/pulls/1/reviews/{renewed_id}/dismiss"))
            .bearer_auth(&owner)
            .json(&json!({"message": "please review again"})),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        refused_dismiss["error"]["message"],
        "a merge is already in progress"
    );
    drop(guard);
    let merged = pending.await.unwrap().unwrap();
    assert_eq!(
        merged.status(),
        StatusCode::OK,
        "{}",
        merged.text().await.unwrap()
    );
    let final_pr = pull_request_ops::find_by_id(&db, pr.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_pr.state, "merged");
    assert_eq!(
        final_pr.merge_commit_sha.as_deref(),
        Some(
            rg_git::ops::rev_parse(&git_dir, "refs/heads/main")
                .unwrap()
                .as_str()
        )
    );
    server.abort();
}
