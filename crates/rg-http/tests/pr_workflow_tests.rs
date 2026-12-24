//! P1 group A server regressions: PR labels/assignees, base changes, general
//! comment edit/delete, list filters, timeline pagination, bound auto-merge
//! and merge queue entries.

mod common;

use chrono::Utc;
use common::{register_full, spawn_test_app_on_env_db_with_root, spawn_test_app_with_db};
use reqwest::{Client, StatusCode};
use sea_orm::{EntityTrait, Set};
use serde_json::{json, Value};

async fn create_repo(base: &str, token: &str, name: &str, private: bool) -> i64 {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "is_private": private, "auto_init": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "create repo {name}");
    resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
}

#[allow(clippy::too_many_arguments)]
async fn insert_pr(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    number: i64,
    head: &str,
    base: &str,
    labels: Option<&str>,
    draft: bool,
) -> rg_db::entities::pull_request::Model {
    rg_db::ops::pull_request_ops::create(
        db,
        rg_db::entities::pull_request::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id),
            number: Set(number),
            title: Set(format!("PR {number} fix things")),
            body: Set(Some("body".into())),
            state: Set("open".into()),
            is_draft: Set(draft),
            auto_merge_enabled: Set(false),
            auto_merge_strategy: Set(None),
            auto_merge_enabled_by_id: Set(None),
            auto_merge_enabled_at: Set(None),
            auto_merge_expected_head_sha: Set(None),
            author_id: Set(author_id),
            reviewer_id: Set(None),
            head_branch: Set(head.into()),
            base_branch: Set(base.into()),
            head_sha: Set(Some("a".repeat(40))),
            merge_strategy: Set(None),
            merge_commit_sha: Set(None),
            head_repo_id: Set(None),
            milestone_id: Set(None),
            labels: Set(labels.map(str::to_string)),
            created_at: Set(Utc::now()),
            updated_at: Set(Utc::now()),
            closed_at: Set(None),
            merged_at: Set(None),
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn labels_and_assignees_are_incremental_validated_and_persisted() {
    let (base, db) = spawn_test_app_with_db().await;
    let (alice, alice_id) = register_full(&base, "lab_alice", "lab_alice@example.com").await;
    let (bob, bob_id) = register_full(&base, "lab_bob", "lab_bob@example.com").await;
    let (carol, _) = register_full(&base, "lab_carol", "lab_carol@example.com").await;
    let repo_id = create_repo(&base, &alice, "labels-repo", false).await;
    let other_id = create_repo(&base, &alice, "other-repo", false).await;
    let pr = insert_pr(&db, repo_id, alice_id, 1, "feat", "main", None, false).await;
    let client = Client::new();
    let pr_url = format!("{base}/api/v1/repos/lab_alice/labels-repo/pulls/1");

    // Create two labels in this repo and one in another repo.
    for (repo, name) in [
        ("labels-repo", "bug"),
        ("labels-repo", "ui"),
        ("other-repo", "elsewhere"),
    ] {
        let resp = client
            .post(format!("{base}/api/v1/repos/lab_alice/{repo}/labels"))
            .bearer_auth(&alice)
            .json(&json!({"name": name, "color": "ff0000"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }
    let _ = other_id;

    // A label from another repository is rejected before any write.
    let cross = client
        .post(format!("{pr_url}/labels"))
        .bearer_auth(&alice)
        .json(&json!({"labels": ["elsewhere"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::BAD_REQUEST);
    assert!(rg_db::ops::pull_request_ops::find_by_id(&db, pr.id)
        .await
        .unwrap()
        .unwrap()
        .labels
        .is_none());

    // Author adds labels incrementally; a repeat is idempotent.
    for _ in 0..2 {
        let resp = client
            .post(format!("{pr_url}/labels"))
            .bearer_auth(&alice)
            .json(&json!({"labels": ["bug", "ui"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.json::<Value>().await.unwrap()["labels"],
            json!(["bug", "ui"])
        );
    }
    // A reader who is not the author and cannot write is refused.
    let denied = client
        .post(format!("{pr_url}/labels"))
        .bearer_auth(&bob)
        .json(&json!({"labels": ["bug"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    // Removing one label leaves the other; removing again is a no-op.
    let removed = client
        .delete(format!("{pr_url}/labels/bug"))
        .bearer_auth(&alice)
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(
        removed.json::<Value>().await.unwrap()["labels"],
        json!(["ui"])
    );
    let again = client
        .delete(format!("{pr_url}/labels/bug"))
        .bearer_auth(&alice)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::OK);
    let stored = rg_db::ops::pull_request_ops::find_by_id(&db, pr.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.labels.as_deref(), Some("[\"ui\"]"));

    // Assignees: unknown users and users without repository access are refused.
    let unknown = client
        .post(format!("{pr_url}/assignees"))
        .bearer_auth(&alice)
        .json(&json!({"assignees": ["nobody-here"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    let private_id = create_repo(&base, &alice, "private-assignee", true).await;
    let private_pr = insert_pr(&db, private_id, alice_id, 1, "feat", "main", None, false).await;
    let private_url = format!(
        "{base}/api/v1/repos/lab_alice/private-assignee/pulls/{}",
        private_pr.number
    );
    let no_access = client
        .post(format!("{private_url}/assignees"))
        .bearer_auth(&alice)
        .json(&json!({"assignees": ["lab_bob"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_access.status(), StatusCode::BAD_REQUEST);

    let added = client
        .post(format!("{pr_url}/assignees"))
        .bearer_auth(&alice)
        .json(&json!({"assignees": ["lab_bob", "lab_bob"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(added.status(), StatusCode::OK);
    assert_eq!(
        added.json::<Value>().await.unwrap()["assignees"],
        json!(["lab_bob"])
    );
    let stored_names = rg_core::pull_request::list_assignees(&db, "lab_alice", "labels-repo", 1)
        .await
        .unwrap();
    assert_eq!(stored_names, vec!["lab_bob".to_string()]);
    assert_eq!(
        rg_db::ops::pull_request_assignee_ops::list_user_ids_by_pr(&db, pr.id)
            .await
            .unwrap(),
        vec![bob_id]
    );
    let removed_assignee = client
        .delete(format!("{pr_url}/assignees/lab_bob"))
        .bearer_auth(&alice)
        .send()
        .await
        .unwrap();
    assert_eq!(removed_assignee.status(), StatusCode::OK);
    assert_eq!(
        removed_assignee.json::<Value>().await.unwrap()["assignees"],
        json!([])
    );
    let _ = carol;
}

#[tokio::test]
async fn base_branch_change_validates_branch_state_and_milestone_scope() {
    let (base, db) = spawn_test_app_with_db().await;
    let (alice, alice_id) = register_full(&base, "base_alice", "base_alice@example.com").await;
    let repo_id = create_repo(&base, &alice, "base-repo", false).await;
    let other_id = create_repo(&base, &alice, "base-other", false).await;
    let pr = insert_pr(&db, repo_id, alice_id, 1, "feat", "main", None, false).await;
    let client = Client::new();
    let pr_url = format!("{base}/api/v1/repos/base_alice/base-repo/pulls/1");

    // Create the target base branch.
    let branch = client
        .post(format!(
            "{base}/api/v1/repos/base_alice/base-repo/refs/branches"
        ))
        .bearer_auth(&alice)
        .json(&json!({"name": "develop", "source": "refs/heads/main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(branch.status(), StatusCode::CREATED);

    // A missing base branch is refused.
    let missing = client
        .patch(&pr_url)
        .bearer_auth(&alice)
        .json(&json!({"base_branch": "nope"}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    // Same-repo head == base is refused.
    let same = client
        .patch(&pr_url)
        .bearer_auth(&alice)
        .json(&json!({"base_branch": "feat"}))
        .send()
        .await
        .unwrap();
    assert_eq!(same.status(), StatusCode::BAD_REQUEST);
    // Valid change updates the row and records the event.
    let changed = client
        .patch(&pr_url)
        .bearer_auth(&alice)
        .json(&json!({"base_branch": "develop"}))
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status(), StatusCode::OK);
    assert_eq!(
        changed.json::<Value>().await.unwrap()["base_branch"],
        "develop"
    );
    let events = rg_db::ops::pr_event_ops::list_by_pr(&db, pr.id)
        .await
        .unwrap();
    assert!(events
        .iter()
        .any(|event| event.event_type == "pull_request_base_changed"
            && event.metadata.contains("\"to\":\"develop\"")));

    // A milestone belonging to another repository is refused.
    let milestone = client
        .post(format!(
            "{base}/api/v1/repos/base_alice/base-other/milestones"
        ))
        .bearer_auth(&alice)
        .json(&json!({"title": "foreign"}))
        .send()
        .await
        .unwrap();
    assert_eq!(milestone.status(), StatusCode::CREATED);
    let milestone_id = milestone.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let cross = client
        .patch(&pr_url)
        .bearer_auth(&alice)
        .json(&json!({"milestone_id": milestone_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::BAD_REQUEST);
    let _ = other_id;

    // Closed PR cannot change base.
    let closed = client
        .patch(&pr_url)
        .bearer_auth(&alice)
        .json(&json!({"state": "closed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(closed.status(), StatusCode::OK);
    let closed_base = client
        .patch(&pr_url)
        .bearer_auth(&alice)
        .json(&json!({"base_branch": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(closed_base.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn general_comments_edit_and_delete_are_author_only_and_distinct_from_threads() {
    let (base, db) = spawn_test_app_with_db().await;
    let (alice, alice_id) = register_full(&base, "cm_alice", "cm_alice@example.com").await;
    let (bob, bob_id) = register_full(&base, "cm_bob", "cm_bob@example.com").await;
    let repo_id = create_repo(&base, &alice, "comments-repo", false).await;
    let pr = insert_pr(&db, repo_id, alice_id, 1, "feat", "main", None, false).await;
    let client = Client::new();
    let pr_url = format!("{base}/api/v1/repos/cm_alice/comments-repo/pulls/1");

    // General comment by alice.
    let review = client
        .post(format!("{pr_url}/reviews"))
        .bearer_auth(&alice)
        .json(&json!({"action": "comment", "body": "first"}))
        .send()
        .await
        .unwrap();
    assert_eq!(review.status(), StatusCode::CREATED);
    let review_id = review.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    // Inline comment creates a review row with body null; it is a review thread.
    let inline = client
        .post(format!("{pr_url}/comments"))
        .bearer_auth(&bob)
        .json(&json!({"path": "a.rs", "line": 1, "body": "thread note"}))
        .send()
        .await
        .unwrap();
    assert_eq!(inline.status(), StatusCode::CREATED);
    let inline_review_id = inline.json::<Value>().await.unwrap()["review_id"]
        .as_i64()
        .unwrap();

    // Editing/deleting someone else's comment is forbidden.
    let hijack = client
        .patch(format!("{pr_url}/reviews/{review_id}"))
        .bearer_auth(&bob)
        .json(&json!({"body": "hijacked"}))
        .send()
        .await
        .unwrap();
    assert_eq!(hijack.status(), StatusCode::FORBIDDEN);
    let hijack_delete = client
        .delete(format!("{pr_url}/reviews/{review_id}"))
        .bearer_auth(&bob)
        .send()
        .await
        .unwrap();
    assert_eq!(hijack_delete.status(), StatusCode::FORBIDDEN);

    // Review threads and decision reviews cannot be edited as general comments.
    let thread_edit = client
        .patch(format!("{pr_url}/reviews/{inline_review_id}"))
        .bearer_auth(&bob)
        .json(&json!({"body": "not a general comment"}))
        .send()
        .await
        .unwrap();
    assert_eq!(thread_edit.status(), StatusCode::CONFLICT);
    let requested = client
        .post(format!("{pr_url}/reviewers"))
        .bearer_auth(&alice)
        .json(&json!({"username": "cm_bob"}))
        .send()
        .await
        .unwrap();
    assert_eq!(requested.status(), StatusCode::CREATED);
    let approve = client
        .post(format!("{pr_url}/reviews"))
        .bearer_auth(&bob)
        .json(&json!({"action": "approve", "body": "lgtm"}))
        .send()
        .await
        .unwrap();
    assert_eq!(approve.status(), StatusCode::CREATED);
    let approve_id = approve.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let approve_edit = client
        .patch(format!("{pr_url}/reviews/{approve_id}"))
        .bearer_auth(&bob)
        .json(&json!({"body": "edited approval"}))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_edit.status(), StatusCode::CONFLICT);

    // Author edits then deletes their own general comment.
    let edited = client
        .patch(format!("{pr_url}/reviews/{review_id}"))
        .bearer_auth(&alice)
        .json(&json!({"body": "second"}))
        .send()
        .await
        .unwrap();
    assert_eq!(edited.status(), StatusCode::OK);
    assert_eq!(edited.json::<Value>().await.unwrap()["body"], "second");
    let general = rg_core::pull_request::list_general_comments(&db, "cm_alice", "comments-repo", 1)
        .await
        .unwrap();
    assert_eq!(general.len(), 1);
    assert_eq!(general[0].id, review_id);
    assert_eq!(general[0].body.as_deref(), Some("second"));

    let deleted = client
        .delete(format!("{pr_url}/reviews/{review_id}"))
        .bearer_auth(&alice)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert!(rg_db::ops::pr_review_ops::find_by_id(&db, review_id)
        .await
        .unwrap()
        .is_none());
    // The inline comment and its thread review survive.
    assert!(rg_db::ops::review_comment_ops::list_by_pr(&db, pr.id)
        .await
        .unwrap()
        .iter()
        .any(|comment| comment.review_id == inline_review_id));
    let _ = bob_id;
}

#[tokio::test]
async fn list_filters_run_before_pagination_and_confirm_applied_filters() {
    let (base, db) = spawn_test_app_with_db().await;
    let (alice, alice_id) = register_full(&base, "lf_alice", "lf_alice@example.com").await;
    let (_bob, bob_id) = register_full(&base, "lf_bob", "lf_bob@example.com").await;
    let repo_id = create_repo(&base, &alice, "filter-repo", false).await;
    let client = Client::new();
    for name in ["bug", "ui"] {
        let resp = client
            .post(format!("{base}/api/v1/repos/lf_alice/filter-repo/labels"))
            .bearer_auth(&alice)
            .json(&json!({"name": name, "color": "00ff00"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }
    let p1 = insert_pr(
        &db,
        repo_id,
        bob_id,
        1,
        "feat",
        "main",
        Some("[\"bug\",\"ui\"]"),
        true,
    )
    .await;
    insert_pr(
        &db,
        repo_id,
        bob_id,
        2,
        "feat",
        "main",
        Some("[\"bug\"]"),
        true,
    )
    .await;
    insert_pr(&db, repo_id, alice_id, 3, "other", "main", None, false).await;
    // Only PR #1 is assigned to bob.
    let assigned = client
        .post(format!(
            "{base}/api/v1/repos/lf_alice/filter-repo/pulls/1/assignees"
        ))
        .bearer_auth(&alice)
        .json(&json!({"assignees": ["lf_bob"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(assigned.status(), StatusCode::OK);

    let list_url = format!("{base}/api/v1/repos/lf_alice/filter-repo/pulls");
    let first = client
        .get(&list_url)
        .bearer_auth(&alice)
        .query(&[
            ("author", "lf_bob"),
            ("base", "main"),
            ("head", "feat"),
            ("draft", "true"),
            ("label", "bug"),
            ("label", "ui"),
            ("q", "FIX"),
            ("assignee", "lf_bob"),
            ("per_page", "1"),
            ("page", "1"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let body: Value = first.json().await.unwrap();
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"][0]["number"], 1);
    assert_eq!(body["pagination"]["total"], 1);
    let applied = body["applied_filters"].as_array().unwrap();
    for key in ["author", "base", "head", "draft", "label", "q", "assignee"] {
        assert!(applied.iter().any(|item| item == key), "missing {key}");
    }

    // Without the assignee filter two PRs match; pagination splits them.
    let page1 = client
        .get(&list_url)
        .bearer_auth(&alice)
        .query(&[
            ("author", "lf_bob"),
            ("label", "bug"),
            ("per_page", "1"),
            ("page", "1"),
        ])
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let page2 = client
        .get(&list_url)
        .bearer_auth(&alice)
        .query(&[
            ("author", "lf_bob"),
            ("label", "bug"),
            ("per_page", "1"),
            ("page", "2"),
        ])
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page1["pagination"]["total"], 2);
    assert_eq!(page2["pagination"]["total"], 2);
    let n1 = page1["data"][0]["number"].as_i64().unwrap();
    let n2 = page2["data"][0]["number"].as_i64().unwrap();
    assert_ne!(n1, n2);
    assert!([1, 2].contains(&n1) && [1, 2].contains(&n2));

    // Unknown author still confirms the filter and returns no rows.
    let unknown = client
        .get(&list_url)
        .bearer_auth(&alice)
        .query(&[("author", "no-such-user")])
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(unknown["data"].as_array().unwrap().len(), 0);
    assert_eq!(unknown["pagination"]["total"], 0);
    assert!(unknown["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "author"));

    // Authorization runs before filtering: anonymous read of a private repo fails.
    let private_id = create_repo(&base, &alice, "filter-private", true).await;
    insert_pr(&db, private_id, alice_id, 1, "feat", "main", None, false).await;
    let denied = client
        .get(format!("{base}/api/v1/repos/lf_alice/filter-private/pulls"))
        .query(&[("author", "lf_alice")])
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let _ = p1;
}

#[tokio::test]
async fn timeline_paginates_and_reports_fork_source() {
    let (base, db) = spawn_test_app_with_db().await;
    let (alice, alice_id) = register_full(&base, "tl_alice", "tl_alice@example.com").await;
    let repo_id = create_repo(&base, &alice, "timeline-repo", false).await;
    let fork_id = create_repo(&base, &alice, "timeline-fork", false).await;
    let mut pr = insert_pr(&db, repo_id, alice_id, 1, "feat", "main", None, false).await;
    let mut active: rg_db::entities::pull_request::ActiveModel = pr.clone().into();
    active.head_repo_id = Set(Some(fork_id));
    pr = rg_db::ops::pull_request_ops::update(&db, active)
        .await
        .unwrap();
    // Record a few events so pagination has several entries.
    for index in 0..3 {
        rg_db::ops::pr_event_ops::record(
            &db,
            repo_id,
            pr.id,
            Some(alice_id),
            &format!("test_event_{index}"),
            None,
            json!({"index": index}),
        )
        .await
        .unwrap();
    }
    let client = Client::new();
    let url = format!("{base}/api/v1/repos/tl_alice/timeline-repo/pulls/1/timeline");
    let legacy = client
        .get(&url)
        .bearer_auth(&alice)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let legacy = legacy.as_array().unwrap().clone();
    assert!(legacy.len() >= 3);
    let opened = legacy
        .iter()
        .find(|event| event["kind"] == "pull_request_opened")
        .unwrap();
    assert_eq!(opened["metadata"]["is_fork"], true);
    assert_eq!(opened["metadata"]["head_repo_owner"], "tl_alice");
    assert_eq!(opened["metadata"]["head_repo_name"], "timeline-fork");

    let mut offset = 0u64;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let page: Value = client
            .get(&url)
            .bearer_auth(&alice)
            .query(&[
                ("paginated", "true"),
                ("limit", "2"),
                ("offset", &offset.to_string()),
            ])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page["total"].as_u64().unwrap() as usize, legacy.len());
        let events = page["events"].as_array().unwrap();
        assert!(events.len() <= 2);
        seen.extend(events.iter().map(|event| event["id"].clone()));
        pages += 1;
        match page["next_offset"].as_u64() {
            Some(next) => {
                assert!(next > offset);
                offset = next;
            }
            None => break,
        }
    }
    assert!(pages >= 2);
    assert_eq!(seen.len(), legacy.len());
}

async fn protect_main(base: &str, token: &str, owner: &str, repo: &str) {
    let resp = Client::new()
        .post(format!(
            "{base}/api/v1/repos/{owner}/{repo}/branches/protection"
        ))
        .bearer_auth(token)
        .json(&json!({
            "branch_name": "main",
            "require_pr": true,
            "require_approval": true,
            "required_approvals": 1
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "protect main: {}",
        resp.status()
    );
}

#[tokio::test]
async fn bound_auto_merge_cancels_when_the_head_moves_instead_of_merging() {
    let (base, db, root) = spawn_test_app_on_env_db_with_root().await;
    let client = Client::new();
    let alice_jwt =
        common::register_user(&base, "am_bound", "am_bound@example.com", "Qz7$wRtm").await;
    let me: Value = client
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_id = me["id"].as_i64().unwrap();
    let repo_resp = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&alice_jwt)
        .json(&json!({"name": "amwork", "auto_init": true, "is_private": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(repo_resp.status(), StatusCode::CREATED);
    let repo_id = repo_resp.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let repo = rg_db::entities::repository::Entity::find_by_id(repo_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let commit = |branch: &'static str, path: &'static str| {
        let db = db.clone();
        let root = root.clone();
        async move {
            rg_core::repo::service::create_or_update_file_with(
                &db,
                repo.id,
                "am_bound",
                "amwork",
                path,
                "x\n",
                &format!("add {path}"),
                branch,
                None,
                "am_bound",
                "am_bound@example.com",
                &root,
                Some(alice_id),
                rg_core::repo::service::FileCommitOptions {
                    expected_tip: None,
                    dry_run: false,
                },
            )
            .await
            .unwrap();
            rg_git::ops::try_rev_parse(
                &root.join("am_bound/amwork.git"),
                &format!("refs/heads/{branch}"),
            )
            .unwrap()
            .unwrap()
        }
    };
    protect_main(&base, &alice_jwt, "am_bound", "amwork").await;
    let reviewed = commit("agent/bound", "a.txt").await;
    let pr: Value = client
        .post(format!("{base}/api/v1/repos/am_bound/amwork/pulls"))
        .bearer_auth(&alice_jwt)
        .json(&json!({"title": "Bound", "head": "agent/bound", "base": "main"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = pr["number"].as_i64().unwrap();
    let auto_url = format!("{base}/api/v1/repos/am_bound/amwork/pulls/{number}/auto-merge");

    // Wrong expected SHA is refused and binds nothing.
    let wrong = client
        .put(&auto_url)
        .bearer_auth(&alice_jwt)
        .json(&json!({"strategy": "squash", "expected_head_sha": "b".repeat(40)}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::CONFLICT);
    assert_eq!(
        wrong.json::<Value>().await.unwrap()["error"]["reason"],
        "REF_ADVANCED"
    );

    let enabled = client
        .put(&auto_url)
        .bearer_auth(&alice_jwt)
        .json(&json!({"strategy": "squash", "expected_head_sha": reviewed}))
        .send()
        .await
        .unwrap();
    assert_eq!(enabled.status(), StatusCode::OK);
    let outcome: Value = enabled.json().await.unwrap();
    assert_eq!(outcome["expected_head_sha"], reviewed);
    let row = rg_db::ops::pull_request_ops::find_by_id(&db, pr["id"].as_i64().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(row.auto_merge_enabled);
    assert_eq!(
        row.auto_merge_expected_head_sha.as_deref(),
        Some(reviewed.as_str())
    );

    // The branch moves; a push-triggered evaluation for the new commit must
    // cancel the bound auto-merge rather than merge the new commit.
    let moved = commit("agent/bound", "b.txt").await;
    assert_ne!(moved, reviewed);
    let main_before =
        rg_git::ops::try_rev_parse(&root.join("am_bound/amwork.git"), "refs/heads/main")
            .unwrap()
            .unwrap();
    let outcome = rg_core::pull_request::try_auto_merge(&db, &root, "am_bound", "amwork", number)
        .await
        .unwrap();
    assert_eq!(outcome.status, "canceled", "{outcome:?}");
    assert!(outcome.reason.as_deref().unwrap_or("").contains(&reviewed));
    assert!(outcome.merge.is_none());
    assert_eq!(
        rg_git::ops::try_rev_parse(&root.join("am_bound/amwork.git"), "refs/heads/main")
            .unwrap()
            .unwrap(),
        main_before,
        "main must not move"
    );
    let row = rg_db::ops::pull_request_ops::find_by_id(&db, pr["id"].as_i64().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "open");
    assert!(!row.auto_merge_enabled);
    assert!(row.auto_merge_expected_head_sha.is_none());
    let events = rg_db::ops::pr_event_ops::list_by_pr(&db, row.id)
        .await
        .unwrap();
    assert!(events
        .iter()
        .any(|event| event.event_type == "auto_merge_canceled"
            && event.metadata.contains("expected_head_changed")));
}

#[tokio::test]
async fn bound_merge_queue_entry_fails_when_the_head_moves_instead_of_merging() {
    let (base, db, root) = spawn_test_app_on_env_db_with_root().await;
    let client = Client::new();
    let alice_jwt =
        common::register_user(&base, "mq_bound", "mq_bound@example.com", "Qz7$wRtm").await;
    let me: Value = client
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_id = me["id"].as_i64().unwrap();
    let repo_resp = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&alice_jwt)
        .json(&json!({"name": "mqwork", "auto_init": true, "is_private": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(repo_resp.status(), StatusCode::CREATED);
    let repo_id = repo_resp.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let repo = rg_db::entities::repository::Entity::find_by_id(repo_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let commit = |branch: &'static str, path: &'static str| {
        let db = db.clone();
        let root = root.clone();
        async move {
            rg_core::repo::service::create_or_update_file_with(
                &db,
                repo.id,
                "mq_bound",
                "mqwork",
                path,
                "x\n",
                &format!("add {path}"),
                branch,
                None,
                "mq_bound",
                "mq_bound@example.com",
                &root,
                Some(alice_id),
                rg_core::repo::service::FileCommitOptions {
                    expected_tip: None,
                    dry_run: false,
                },
            )
            .await
            .unwrap();
            rg_git::ops::try_rev_parse(
                &root.join("mq_bound/mqwork.git"),
                &format!("refs/heads/{branch}"),
            )
            .unwrap()
            .unwrap()
        }
    };
    protect_main(&base, &alice_jwt, "mq_bound", "mqwork").await;
    let reviewed = commit("agent/queue", "a.txt").await;
    let pr: Value = client
        .post(format!("{base}/api/v1/repos/mq_bound/mqwork/pulls"))
        .bearer_auth(&alice_jwt)
        .json(&json!({"title": "Queued", "head": "agent/queue", "base": "main"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = pr["number"].as_i64().unwrap();
    let queue_url = format!("{base}/api/v1/repos/mq_bound/mqwork/pulls/{number}/merge-queue");

    let wrong = client
        .put(&queue_url)
        .bearer_auth(&alice_jwt)
        .json(&json!({"strategy": "merge", "expected_head_sha": "c".repeat(40)}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::CONFLICT);
    assert!(
        rg_db::ops::merge_queue_ops::find_by_pr(&db, pr["id"].as_i64().unwrap())
            .await
            .unwrap()
            .is_none()
    );

    let queued = client
        .put(&queue_url)
        .bearer_auth(&alice_jwt)
        .json(&json!({"strategy": "merge", "expected_head_sha": reviewed}))
        .send()
        .await
        .unwrap();
    assert_eq!(queued.status(), StatusCode::OK);
    let queued: Value = queued.json().await.unwrap();
    assert_eq!(queued["entry"]["expected_head_sha"], reviewed);

    // Move the head after enqueueing.
    let moved = commit("agent/queue", "b.txt").await;
    assert_ne!(moved, reviewed);
    let main_before =
        rg_git::ops::try_rev_parse(&root.join("mq_bound/mqwork.git"), "refs/heads/main")
            .unwrap()
            .unwrap();
    let processed = rg_core::pull_request::merge_queue::process_repository(&db, &root, &repo)
        .await
        .unwrap();
    assert!(processed.merged.is_empty(), "{processed:?}");
    assert_eq!(processed.failed, vec![pr["id"].as_i64().unwrap()]);
    assert_eq!(
        rg_git::ops::try_rev_parse(&root.join("mq_bound/mqwork.git"), "refs/heads/main")
            .unwrap()
            .unwrap(),
        main_before,
        "main must not move"
    );
    let entry = rg_db::ops::merge_queue_ops::find_by_pr(&db, pr["id"].as_i64().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, "failed");
    let reason = entry.failure_reason.unwrap_or_default();
    assert!(
        reason.contains(&reviewed) && reason.contains(&moved),
        "{reason}"
    );
    let row = rg_db::ops::pull_request_ops::find_by_id(&db, pr["id"].as_i64().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "open");
}
