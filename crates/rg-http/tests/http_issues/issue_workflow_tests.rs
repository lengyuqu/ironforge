//! Issue workflow: pin/unpin, lock/unlock comment permissions, cross-repository
//! transfer (success, rollback and both-ends permissions), development branches
//! and the author/milestone/text list filters.

use crate::common;
use common::{create_repo, register_full, spawn_test_app};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

async fn create_repo_init(base: &str, token: &str, name: &str, private: bool) -> Value {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "auto_init": true, "is_private": private}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json().await.unwrap()
}

async fn add_collaborator(
    base: &str,
    owner: &str,
    repo: &str,
    owner_token: &str,
    user_id: i64,
    permission: &str,
) {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/collaborators"))
        .bearer_auth(owner_token)
        .json(&json!({"user_id": user_id, "permission": permission}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn pin_lock_and_locked_comment_permission() {
    let base = spawn_test_app().await;
    let (owner_token, _) = register_full(&base, "wf_owner", "wf_owner@example.com").await;
    let (reader_token, reader_id) =
        register_full(&base, "wf_reader", "wf_reader@example.com").await;
    let (writer_token, writer_id) =
        register_full(&base, "wf_writer", "wf_writer@example.com").await;
    create_repo(&base, &owner_token, "wf-repo").await;
    add_collaborator(
        &base,
        "wf_owner",
        "wf-repo",
        &owner_token,
        reader_id,
        "read",
    )
    .await;
    add_collaborator(
        &base,
        "wf_owner",
        "wf-repo",
        &owner_token,
        writer_id,
        "write",
    )
    .await;

    let client = Client::new();
    let issues = format!("{base}/api/v1/repos/wf_owner/wf-repo/issues");
    let first: Value = client
        .post(&issues)
        .bearer_auth(&owner_token)
        .json(&json!({"title": "first"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let second: Value = client
        .post(&issues)
        .bearer_auth(&owner_token)
        .json(&json!({"title": "second"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["is_pinned"], false);
    assert_eq!(first["is_locked"], false);
    let second_number = second["number"].as_i64().unwrap();

    // A read-only collaborator cannot pin; a writer can.
    let refused = client
        .post(format!("{issues}/{second_number}/pin"))
        .bearer_auth(&reader_token)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let pinned = client
        .post(format!("{issues}/{second_number}/pin"))
        .bearer_auth(&writer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(pinned.status(), StatusCode::OK);
    let pinned: Value = pinned.json().await.unwrap();
    assert_eq!(pinned["is_pinned"], true);

    // Pinned issues sort before newer ones.
    let listed: Value = client
        .get(&issues)
        .query(&[("state", "all")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = listed["data"].as_array().unwrap();
    assert_eq!(rows[0]["number"], second_number);
    assert_eq!(rows[0]["is_pinned"], true);

    let unpinned = client
        .post(format!("{issues}/{second_number}/unpin"))
        .bearer_auth(&writer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(unpinned.status(), StatusCode::OK);
    assert_eq!(unpinned.json::<Value>().await.unwrap()["is_pinned"], false);

    // Lock and verify comments: read-only user refused, writer/owner allowed.
    let locked = client
        .post(format!("{issues}/{second_number}/lock"))
        .bearer_auth(&writer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(locked.status(), StatusCode::OK);
    assert_eq!(locked.json::<Value>().await.unwrap()["is_locked"], true);

    let comments = format!("{issues}/{second_number}/comments");
    let denied = client
        .post(&comments)
        .bearer_auth(&reader_token)
        .json(&json!({"body": "reader comment"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let allowed = client
        .post(&comments)
        .bearer_auth(&writer_token)
        .json(&json!({"body": "writer comment"}))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::CREATED);
    let owner_comment = client
        .post(&comments)
        .bearer_auth(&owner_token)
        .json(&json!({"body": "owner comment"}))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_comment.status(), StatusCode::CREATED);

    let unlocked = client
        .post(format!("{issues}/{second_number}/unlock"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(unlocked.status(), StatusCode::OK);
    assert_eq!(unlocked.json::<Value>().await.unwrap()["is_locked"], false);
    let after_unlock = client
        .post(&comments)
        .bearer_auth(&reader_token)
        .json(&json!({"body": "open again"}))
        .send()
        .await
        .unwrap();
    assert_eq!(after_unlock.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn issue_transfer_remaps_labels_milestones_and_moves_attachments() {
    let base = spawn_test_app().await;
    let (owner_token, _) = register_full(&base, "tr_owner", "tr_owner@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "tr-source").await;
    let target_repo_id = create_repo(&base, &owner_token, "tr-target").await;

    for repo in ["tr-source", "tr-target"] {
        let resp = client
            .post(format!("{base}/api/v1/repos/tr_owner/{repo}/labels"))
            .bearer_auth(&owner_token)
            .json(&json!({"name": "bug", "color": "#a52648"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }
    let source_milestone: Value = client
        .post(format!("{base}/api/v1/repos/tr_owner/tr-source/milestones"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "v1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_milestone: Value = client
        .post(format!("{base}/api/v1/repos/tr_owner/tr-target/milestones"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "v1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(source_milestone["id"], target_milestone["id"]);

    // Target already has one issue: the transferred issue gets #2.
    client
        .post(format!("{base}/api/v1/repos/tr_owner/tr-target/issues"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "existing target issue"}))
        .send()
        .await
        .unwrap();

    let issue: Value = client
        .post(format!("{base}/api/v1/repos/tr_owner/tr-source/issues"))
        .bearer_auth(&owner_token)
        .json(&json!({
            "title": "move me",
            "labels": ["bug"],
            "milestone_id": source_milestone["id"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = issue["number"].as_i64().unwrap();
    let comment: Value = client
        .post(format!(
            "{base}/api/v1/repos/tr_owner/tr-source/issues/{number}/comments"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"body": "comment follows"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let attachment: Value = client
        .post(format!(
            "{base}/api/v1/repos/tr_owner/tr-source/issues/{number}/assets"
        ))
        .bearer_auth(&owner_token)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(b"transferred evidence".to_vec())
                    .file_name("evidence.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let attachment_id = attachment["id"].as_i64().unwrap();
    let comment_attachment: Value = client
        .post(format!(
            "{base}/api/v1/repos/tr_owner/tr-source/issues/comments/{}/assets",
            comment["id"].as_i64().unwrap()
        ))
        .bearer_auth(&owner_token)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(b"comment evidence".to_vec())
                    .file_name("note.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let comment_attachment_id = comment_attachment["id"].as_i64().unwrap();

    let transferred = client
        .post(format!(
            "{base}/api/v1/repos/tr_owner/tr-source/issues/{number}/transfer"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"new_owner": "tr_owner", "repo_name": "tr-target"}))
        .send()
        .await
        .unwrap();
    let status = transferred.status();
    let body = transferred.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    let moved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(moved["number"], 2);
    assert_eq!(moved["repo_id"], target_repo_id);
    assert_eq!(moved["title"], "move me");
    assert_eq!(moved["original_number"], number);
    assert!(moved["original_repo_id"].is_number());
    // Labels were remapped to the target repository's label (same issue_labels junction).
    let labels: Value = client
        .get(format!(
            "{base}/api/v1/repos/tr_owner/tr-target/issues/2/labels"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names: Vec<String> = labels
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|label| label["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(names, vec!["bug".to_string()]);
    assert_eq!(moved["milestone_id"], target_milestone["id"]);

    // Comments and both attachments followed the issue.
    let comments: Value = client
        .get(format!(
            "{base}/api/v1/repos/tr_owner/tr-target/issues/2/comments"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(comments[0]["body"], "comment follows");
    let download = client
        .get(format!(
            "{base}/api/v1/repos/tr_owner/tr-target/issues/2/assets/{attachment_id}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        download.bytes().await.unwrap().as_ref(),
        b"transferred evidence"
    );
    let comment_download = client
        .get(format!(
            "{base}/api/v1/repos/tr_owner/tr-target/issues/comments/{}/assets/{comment_attachment_id}",
            comment["id"].as_i64().unwrap()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(comment_download.status(), StatusCode::OK);
    assert_eq!(
        comment_download.bytes().await.unwrap().as_ref(),
        b"comment evidence"
    );

    // Old reference redirects to the new location.
    let no_redirect = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let stale = no_redirect
        .get(format!(
            "{base}/api/v1/repos/tr_owner/tr-source/issues/{number}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        stale.headers()["location"],
        "/api/v1/repos/tr_owner/tr-target/issues/2"
    );
    let followed: Value = client
        .get(format!(
            "{base}/api/v1/repos/tr_owner/tr-source/issues/{number}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(followed["number"], 2);
    assert_eq!(followed["title"], "move me");
}

#[tokio::test]
async fn issue_transfer_refusal_rolls_back_and_requires_write_on_both_repos() {
    let base = spawn_test_app().await;
    let (owner_token, _) = register_full(&base, "trb_owner", "trb_owner@example.com").await;
    let (mover_token, mover_id) = register_full(&base, "trb_mover", "trb_mover@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "trb-source").await;
    create_repo(&base, &owner_token, "trb-target").await;
    add_collaborator(
        &base,
        "trb_owner",
        "trb-source",
        &owner_token,
        mover_id,
        "write",
    )
    .await;

    // Target does not have the "needs-target" label: transfer must refuse
    // without changing either repository.
    client
        .post(format!("{base}/api/v1/repos/trb_owner/trb-source/labels"))
        .bearer_auth(&owner_token)
        .json(&json!({"name": "needs-target", "color": "#112233"}))
        .send()
        .await
        .unwrap();
    let issue: Value = client
        .post(format!("{base}/api/v1/repos/trb_owner/trb-source/issues"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "cannot move", "labels": ["needs-target"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = issue["number"].as_i64().unwrap();

    let refused = client
        .post(format!(
            "{base}/api/v1/repos/trb_owner/trb-source/issues/{number}/transfer"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"new_owner": "trb_owner", "repo_name": "trb-target"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let refused_body: Value = refused.json().await.unwrap();
    assert_eq!(refused_body["error"]["code"], "ISSUE_TRANSFER_BLOCKED");
    assert!(refused_body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("needs-target"));
    let still_there: Value = client
        .get(format!(
            "{base}/api/v1/repos/trb_owner/trb-source/issues/{number}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still_there["title"], "cannot move");
    assert_eq!(still_there["number"], number);
    let target_issues: Value = client
        .get(format!("{base}/api/v1/repos/trb_owner/trb-target/issues"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(target_issues["data"].as_array().map(Vec::len), Some(0));

    // Remove the label to make the transfer possible, then verify permissions:
    // mover has write on source but not on target -> 403, and nothing moves.
    let unlabelled: Value = client
        .post(format!("{base}/api/v1/repos/trb_owner/trb-source/issues"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "permission check"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = unlabelled["number"].as_i64().unwrap();
    let denied = client
        .post(format!(
            "{base}/api/v1/repos/trb_owner/trb-source/issues/{number}/transfer"
        ))
        .bearer_auth(&mover_token)
        .json(&json!({"new_owner": "trb_owner", "repo_name": "trb-target"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let still: Value = client
        .get(format!(
            "{base}/api/v1/repos/trb_owner/trb-source/issues/{number}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still["title"], "permission check");

    add_collaborator(
        &base,
        "trb_owner",
        "trb-target",
        &owner_token,
        mover_id,
        "write",
    )
    .await;
    let allowed = client
        .post(format!(
            "{base}/api/v1/repos/trb_owner/trb-source/issues/{number}/transfer"
        ))
        .bearer_auth(&mover_token)
        .json(&json!({"new_owner": "trb_owner", "repo_name": "trb-target"}))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    let moved: Value = allowed.json().await.unwrap();
    assert_eq!(moved["number"], 1);
    assert_eq!(moved["title"], "permission check");
}

#[tokio::test]
async fn issue_develop_creates_and_lists_branches_and_blocks_transfer() {
    let base = spawn_test_app().await;
    let (owner_token, _) = register_full(&base, "dev_owner", "dev_owner@example.com").await;
    let (reader_token, reader_id) =
        register_full(&base, "dev_reader", "dev_reader@example.com").await;
    let client = Client::new();
    create_repo_init(&base, &owner_token, "dev-repo", false).await;
    create_repo(&base, &owner_token, "dev-target").await;
    add_collaborator(
        &base,
        "dev_owner",
        "dev-repo",
        &owner_token,
        reader_id,
        "read",
    )
    .await;

    let issue: Value = client
        .post(format!("{base}/api/v1/repos/dev_owner/dev-repo/issues"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "Add Widget Support"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let number = issue["number"].as_i64().unwrap();

    let denied = client
        .post(format!(
            "{base}/api/v1/repos/dev_owner/dev-repo/issues/{number}/develop"
        ))
        .bearer_auth(&reader_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let created = client
        .post(format!(
            "{base}/api/v1/repos/dev_owner/dev-repo/issues/{number}/develop"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"name": "feature/widget", "base": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.unwrap();
    assert_eq!(created["name"], "feature/widget");
    assert_eq!(created["base"], "main");
    assert_eq!(created["issue_number"], number);
    assert_eq!(created["sha"].as_str().map(str::len), Some(40));

    let branches: Vec<String> = client
        .get(format!("{base}/api/v1/repos/dev_owner/dev-repo/branches"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(branches.contains(&"feature/widget".to_string()));

    let listed: Value = client
        .get(format!(
            "{base}/api/v1/repos/dev_owner/dev-repo/issues/{number}/branches"
        ))
        .bearer_auth(&reader_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["branches"][0]["name"], "feature/widget");

    // Without --name the branch name is issue-<number>-<slug of title>.
    let default_named = client
        .post(format!(
            "{base}/api/v1/repos/dev_owner/dev-repo/issues/{number}/develop"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(default_named.status(), StatusCode::CREATED);
    let default_named: Value = default_named.json().await.unwrap();
    assert_eq!(
        default_named["name"],
        format!("issue-{number}-add-widget-support")
    );

    let duplicate = client
        .post(format!(
            "{base}/api/v1/repos/dev_owner/dev-repo/issues/{number}/develop"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"name": "feature/widget"}))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);

    let invalid = client
        .post(format!(
            "{base}/api/v1/repos/dev_owner/dev-repo/issues/{number}/develop"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"name": "bad name"}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    // A linked development branch cannot be transferred without losing the link.
    let blocked = client
        .post(format!(
            "{base}/api/v1/repos/dev_owner/dev-repo/issues/{number}/transfer"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"new_owner": "dev_owner", "repo_name": "dev-target"}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn issue_list_filters_author_milestone_and_text() {
    let base = spawn_test_app().await;
    let (owner_token, _) = register_full(&base, "flt_owner", "flt_owner@example.com").await;
    let (other_token, _) = register_full(&base, "flt_other", "flt_other@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "flt-repo").await;
    let milestone: Value = client
        .post(format!("{base}/api/v1/repos/flt_owner/flt-repo/milestones"))
        .bearer_auth(&owner_token)
        .json(&json!({"title": "M1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let milestone_id = milestone["id"].as_i64().unwrap();
    let issues = format!("{base}/api/v1/repos/flt_owner/flt-repo/issues");

    let by_owner: Value = client
        .post(&issues)
        .bearer_auth(&owner_token)
        .json(&json!({"title": "alpha needle", "body": "owner body", "milestone_id": milestone_id}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    client
        .post(&issues)
        .bearer_auth(&other_token)
        .json(&json!({"title": "beta needle", "body": "other body"}))
        .send()
        .await
        .unwrap();

    let by_author: Value = client
        .get(&issues)
        .query(&[("author", "flt_other"), ("state", "all")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_author["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(by_author["data"][0]["title"], "beta needle");

    let by_milestone: Value = client
        .get(&issues)
        .query(&[
            ("milestone", milestone_id.to_string().as_str()),
            ("state", "all"),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_milestone["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(by_milestone["data"][0]["number"], by_owner["number"]);

    let by_none: Value = client
        .get(&issues)
        .query(&[("milestone", "none"), ("state", "all")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_none["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(by_none["data"][0]["title"], "beta needle");

    let by_text: Value = client
        .get(&issues)
        .query(&[("q", "needle"), ("author", "flt_owner"), ("state", "all")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_text["data"].as_array().map(Vec::len), Some(1));
    assert_eq!(by_text["data"][0]["title"], "alpha needle");

    let unknown_author = client
        .get(&issues)
        .query(&[("author", "no_such_author")])
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_author.status(), StatusCode::NOT_FOUND);
}
