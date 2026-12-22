//! P1 group C: collaborative issue edits, comment own-edit/delete, attachment
//! guards. Kept in a group-named module so integration can merge independently.

use crate::common;
use common::{create_issue, create_repo, register_full, spawn_test_app_with_db};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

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

async fn create_label(base: &str, token: &str, owner: &str, repo: &str, name: &str) -> i64 {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/labels"))
        .bearer_auth(token)
        .json(&json!({"name": name, "color": "#a52648"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
}

async fn create_milestone(base: &str, token: &str, owner: &str, repo: &str, title: &str) -> i64 {
    let resp = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/milestones"))
        .bearer_auth(token)
        .json(&json!({"title": title}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
}

#[tokio::test]
async fn incremental_patch_labels_assignees_conflicts_and_version_guard() {
    let base = common::spawn_test_app_on_env_db().await.0;
    let (owner_token, _) = register_full(&base, "p1c_owner", "p1c_owner@example.com").await;
    let (helper_token, _) = register_full(&base, "p1c_helper", "p1c_helper@example.com").await;
    let (_other_token, _) = register_full(&base, "p1c_other", "p1c_other@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "p1c-repo").await;
    let label_bug = create_label(&base, &owner_token, "p1c_owner", "p1c-repo", "bug").await;
    let _label_doc = create_label(&base, &owner_token, "p1c_owner", "p1c-repo", "doc").await;
    let ms = create_milestone(&base, &owner_token, "p1c_owner", "p1c-repo", "v1").await;
    let (_issue_id, number) =
        create_issue(&base, &owner_token, "p1c_owner", "p1c-repo", "task").await;
    let url = format!("{base}/api/v1/repos/p1c_owner/p1c-repo/issues/{number}");

    // Seed a label and an assignee through the legacy incremental fields.
    let seeded = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"add_labels": ["doc"], "add_assignees": ["p1c_helper"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(seeded.status(), StatusCode::OK);
    let seeded: Value = seeded.json().await.unwrap();
    assert_eq!(seeded["labels"], json!("[\"doc\"]"));
    assert_eq!(seeded["assignees"], json!(["p1c_helper"]));
    let version = seeded["updated_at"].as_str().unwrap().to_string();

    // Incremental add/remove in one request.
    let patched = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({
            "add_labels": ["bug"],
            "remove_labels": ["doc"],
            "add_assignees": ["p1c_owner"],
            "remove_assignees": ["p1c_helper"],
            "milestone_id": ms,
            "expected_updated_at": version,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patched.status(), StatusCode::OK);
    let patched: Value = patched.json().await.unwrap();
    assert_eq!(patched["labels"], json!("[\"bug\"]"));
    assert_eq!(patched["assignees"], json!(["p1c_owner"]));
    assert_eq!(patched["milestone_title"], json!("v1"));

    assert_ne!(patched["updated_at"], version);
    let persisted: Value = client
        .get(&url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["updated_at"], persisted["updated_at"]);

    // The old version token is now stale: 409 VERSION_CONFLICT, no overwrite.
    let stale = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"title": "stale overwrite", "expected_updated_at": version}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let stale_body: Value = stale.json().await.unwrap();
    assert_eq!(stale_body["error"]["code"], "VERSION_CONFLICT");
    let current: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    assert_eq!(current["title"], "task");

    // Conflicting combinations are rejected before writing.
    let fresh = current["updated_at"].as_str().unwrap().to_string();
    for bad in [
        json!({"labels": ["bug"], "add_labels": ["doc"]}),
        json!({"add_labels": ["doc"], "remove_labels": ["doc"]}),
        json!({"add_labels": ["bug", "bug"]}),
        json!({"add_assignees": ["p1c_helper"], "remove_assignees": ["p1c_helper"]}),
        json!({"assignee_id": 1, "add_assignees": ["p1c_helper"]}),
    ] {
        let resp = client
            .patch(&url)
            .bearer_auth(&owner_token)
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
    let unknown = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"add_assignees": ["nobody_p1c"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    let unknown_label = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"add_labels": ["missing"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_label.status(), StatusCode::BAD_REQUEST);
    // Cross-repository milestone ids never attach.
    create_repo(&base, &owner_token, "p1c-other-repo").await;
    let other_ms =
        create_milestone(&base, &owner_token, "p1c_owner", "p1c-other-repo", "else").await;
    let cross = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"milestone_id": other_ms, "expected_updated_at": fresh}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::BAD_REQUEST);
    let after: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    assert_eq!(after["id"], current["id"]);
    assert_eq!(after["updated_at"], current["updated_at"]);
    assert_eq!(after["labels"], json!("[\"bug\"]"));
    let _ = (label_bug, helper_token);

    // Explicit clears: labels [], assignees [], milestone null.
    let cleared = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"labels": [], "assignees": [], "milestone_id": null}))
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::OK);
    let cleared: Value = cleared.json().await.unwrap();
    assert_eq!(cleared["labels"], json!("[]"));
    assert_eq!(cleared["assignees"], json!([]));
    assert!(cleared["milestone_id"].is_null());
}

#[tokio::test]
async fn concurrent_patch_has_one_winner_and_one_conflict() {
    let base = common::spawn_test_app_on_env_db().await.0;
    let (owner_token, _) = register_full(&base, "p1c_conc_owner", "p1c_conc@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "p1c-conc").await;
    create_label(&base, &owner_token, "p1c_conc_owner", "p1c-conc", "one").await;
    create_label(&base, &owner_token, "p1c_conc_owner", "p1c-conc", "two").await;
    let (_id, number) =
        create_issue(&base, &owner_token, "p1c_conc_owner", "p1c-conc", "race").await;
    let url = format!("{base}/api/v1/repos/p1c_conc_owner/p1c-conc/issues/{number}");
    // Both clients edit the same version even if the server serializes requests.
    let original: Value = client
        .get(&url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let version = original["updated_at"].as_str().unwrap();
    let first = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"expected_updated_at":version, "add_labels": ["one"]}))
        .send();
    let second = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"expected_updated_at":version, "add_labels": ["two"]}))
        .send();
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    let mut statuses = [first.status(), second.status()];
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let issue: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    let labels = issue["labels"].as_str().unwrap();
    assert!(
        labels == "[\"one\"]" || labels == "[\"two\"]",
        "exactly one concurrent change survives: {labels}"
    );
}

#[tokio::test]
async fn permissions_archived_and_create_atomic_validation() {
    let base = spawn_test_app_with_db().await.0;
    let (owner_token, _) = register_full(&base, "p1c_perm_owner", "p1c_perm@example.com").await;
    let (reader_token, reader_id) =
        register_full(&base, "p1c_perm_reader", "p1c_perm_r@example.com").await;
    let (writer_token, writer_id) =
        register_full(&base, "p1c_perm_writer", "p1c_perm_w@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "p1c-perm").await;
    add_collaborator(
        &base,
        "p1c_perm_owner",
        "p1c-perm",
        &owner_token,
        reader_id,
        "read",
    )
    .await;
    add_collaborator(
        &base,
        "p1c_perm_owner",
        "p1c-perm",
        &owner_token,
        writer_id,
        "write",
    )
    .await;
    create_label(&base, &owner_token, "p1c_perm_owner", "p1c-perm", "triage").await;
    let issues = format!("{base}/api/v1/repos/p1c_perm_owner/p1c-perm/issues");

    // A reader cannot create an issue with management fields; no issue is left.
    let refused = client
        .post(&issues)
        .bearer_auth(&reader_token)
        .json(&json!({"title": "nope", "labels": ["triage"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let listed: Value = client
        .get(&issues)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["data"].as_array().map(Vec::len), Some(0));

    // Duplicate/unknown assignees reject creation atomically (no partial issue).
    let dup = client
        .post(&issues)
        .bearer_auth(&writer_token)
        .json(&json!({"title": "dup", "assignees": ["p1c_perm_writer", "p1c_perm_writer"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), StatusCode::BAD_REQUEST);
    let unknown = client
        .post(&issues)
        .bearer_auth(&writer_token)
        .json(&json!({"title": "unknown", "assignees": ["ghost_p1c"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    let listed: Value = client
        .get(&issues)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["data"].as_array().map(Vec::len), Some(0));

    // Writer creates with assignees + milestone atomically.
    let ms = create_milestone(&base, &owner_token, "p1c_perm_owner", "p1c-perm", "m").await;
    let created = client
        .post(&issues)
        .bearer_auth(&writer_token)
        .json(&json!({
            "title": "ok",
            "labels": ["triage"],
            "assignees": ["p1c_perm_reader", "p1c_perm_writer"],
            "milestone_id": ms,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.unwrap();
    assert_eq!(
        created["assignees"],
        json!(["p1c_perm_reader", "p1c_perm_writer"])
    );
    assert_eq!(created["milestone_title"], json!("m"));
    let number = created["number"].as_i64().unwrap();
    let url = format!("{issues}/{number}");

    // Reader cannot patch management fields on their own issue.
    let own = client
        .post(&issues)
        .bearer_auth(&reader_token)
        .json(&json!({"title": "reader issue"}))
        .send()
        .await
        .unwrap();
    assert_eq!(own.status(), StatusCode::CREATED);
    let own_number = own.json::<Value>().await.unwrap()["number"]
        .as_i64()
        .unwrap();
    let denied = client
        .patch(format!("{issues}/{own_number}"))
        .bearer_auth(&reader_token)
        .json(&json!({"add_labels": ["triage"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // Archiving turns every issue/attachment write into 403, including the owner.
    let archived = client
        .post(format!(
            "{base}/api/v1/repos/p1c_perm_owner/p1c-perm/archive"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(archived.status(), StatusCode::OK);
    let patch_archived = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"title": "blocked"}))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_archived.status(), StatusCode::FORBIDDEN);
    let archived_message = patch_archived.json::<Value>().await.unwrap()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        archived_message.starts_with("repository is archived"),
        "{archived_message}"
    );
    let new_issue = client
        .post(&issues)
        .bearer_auth(&owner_token)
        .json(&json!({"title": "blocked"}))
        .send()
        .await
        .unwrap();
    assert_eq!(new_issue.status(), StatusCode::FORBIDDEN);
    let upload = client
        .post(format!("{issues}/{number}/assets"))
        .bearer_auth(&owner_token)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(b"data".to_vec())
                    .file_name("a.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn comment_edit_delete_only_by_author_and_scoped_to_repo() {
    let base = spawn_test_app_with_db().await.0;
    let (owner_token, _) = register_full(&base, "p1c_cc_owner", "p1c_cc_o@example.com").await;
    let (other_token, _) = register_full(&base, "p1c_cc_other", "p1c_cc_x@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "p1c-cc").await;
    create_repo(&base, &other_token, "p1c-public").await;
    let (_id, number) = create_issue(&base, &owner_token, "p1c_cc_owner", "p1c-cc", "topic").await;
    let comments = format!("{base}/api/v1/repos/p1c_cc_owner/p1c-cc/issues/{number}/comments");
    let first = client
        .post(&comments)
        .bearer_auth(&owner_token)
        .json(&json!({"body": "mine"}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::CREATED);
    let first: Value = first.json().await.unwrap();
    let first_id = first["id"].as_i64().unwrap();
    let second = client
        .post(&comments)
        .bearer_auth(&other_token)
        .json(&json!({"body": "theirs"}))
        .send()
        .await
        .unwrap();
    let second_id = second.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let own_url = format!("{base}/api/v1/repos/p1c_cc_owner/p1c-cc/issues/comments/{first_id}");
    let other_url = format!("{base}/api/v1/repos/p1c_cc_owner/p1c-cc/issues/comments/{second_id}");

    // The author edits their own comment; other accounts get 403.
    let edited = client
        .patch(&own_url)
        .bearer_auth(&owner_token)
        .json(&json!({"body": "edited"}))
        .send()
        .await
        .unwrap();
    assert_eq!(edited.status(), StatusCode::OK);
    let edited: Value = edited.json().await.unwrap();
    assert_eq!(edited["body"], "edited");
    assert_eq!(edited["id"], first_id);
    let denied_other = client
        .patch(&own_url)
        .bearer_auth(&other_token)
        .json(&json!({"body": "hijack"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_other.status(), StatusCode::FORBIDDEN);
    let denied_owner = client
        .patch(&other_url)
        .bearer_auth(&owner_token)
        .json(&json!({"body": "moderate"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_owner.status(), StatusCode::FORBIDDEN);

    // Comment ids cannot be reached through another repository's path.
    let cross = client
        .patch(format!(
            "{base}/api/v1/repos/p1c_cc_other/p1c-public/issues/comments/{first_id}"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"body": "cross"}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::NOT_FOUND);

    // Empty edits are refused; own delete is 204 and removes the row.
    let empty = client
        .patch(&own_url)
        .bearer_auth(&owner_token)
        .json(&json!({"body": "   "}))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    let denied_delete = client
        .delete(&own_url)
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert_eq!(denied_delete.status(), StatusCode::FORBIDDEN);
    let deleted = client
        .delete(&own_url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let left: Vec<Value> = client
        .get(&comments)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["id"], second_id);
}

#[tokio::test]
async fn attachment_validation_rejects_bad_names_empty_files_and_foreign_targets() {
    let base = spawn_test_app_with_db().await.0;
    let (owner_token, _) = register_full(&base, "p1c_att_owner", "p1c_att_o@example.com").await;
    let (other_token, _) = register_full(&base, "p1c_att_other", "p1c_att_x@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "p1c-att").await;
    create_repo(&base, &other_token, "p1c-att-pub").await;
    let (_id, number) = create_issue(&base, &owner_token, "p1c_att_owner", "p1c-att", "t").await;
    let (_other_id, other_number) =
        create_issue(&base, &owner_token, "p1c_att_owner", "p1c-att", "t2").await;
    let url = format!("{base}/api/v1/repos/p1c_att_owner/p1c-att/issues/{number}/assets");

    let empty = client
        .post(&url)
        .bearer_auth(&owner_token)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(Vec::new())
                    .file_name("empty.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    for bad_name in ["../evil.txt", "payload.exe", "a/b.txt"] {
        let resp = client
            .post(&url)
            .query(&[("name", bad_name)])
            .bearer_auth(&owner_token)
            .multipart(
                Form::new().part(
                    "attachment",
                    Part::bytes(b"hello".to_vec())
                        .file_name("ok.txt")
                        .mime_str("text/plain")
                        .unwrap(),
                ),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{bad_name}");
    }
    let uploaded = client
        .post(&url)
        .bearer_auth(&owner_token)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(b"hello".to_vec())
                    .file_name("ok.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), StatusCode::CREATED);
    let attachment_id = uploaded.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    // A stranger cannot upload to or download from the target.
    let stranger_upload = client
        .post(&url)
        .bearer_auth(&other_token)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(b"x".to_vec())
                    .file_name("x.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(stranger_upload.status(), StatusCode::FORBIDDEN);
    let stranger_get = client
        .get(format!(
            "{base}/api/v1/repos/p1c_att_other/p1c-att-pub/issues/{other_number}/assets/{attachment_id}"
        ))
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert_eq!(stranger_get.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn concurrent_assignee_patch_has_one_winner_and_one_conflict() {
    let base = common::spawn_test_app_on_env_db().await.0;
    let (owner_token, _) = register_full(&base, "p1c_rac_owner", "p1c_rac_o@example.com").await;
    let (_a_token, _) = register_full(&base, "p1c_rac_a", "p1c_rac_a@example.com").await;
    let (_b_token, _) = register_full(&base, "p1c_rac_b", "p1c_rac_b@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "p1c-rac").await;
    let (_id, number) = create_issue(&base, &owner_token, "p1c_rac_owner", "p1c-rac", "race").await;
    let url = format!("{base}/api/v1/repos/p1c_rac_owner/p1c-rac/issues/{number}");
    // Both clients edit the same version even if the server serializes requests.
    let original: Value = client
        .get(&url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let version = original["updated_at"].as_str().unwrap();
    let first = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"expected_updated_at":version, "add_assignees": ["p1c_rac_a"]}))
        .send();
    let second = client
        .patch(&url)
        .bearer_auth(&owner_token)
        .json(&json!({"expected_updated_at":version, "add_assignees": ["p1c_rac_b"]}))
        .send();
    let (first, second) = tokio::join!(first, second);
    let mut statuses = [first.unwrap().status(), second.unwrap().status()];
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let issue: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    let assignees = issue["assignees"].as_array().unwrap();
    assert_eq!(
        assignees.len(),
        1,
        "one concurrent assignment survives: {assignees:?}"
    );
    assert!(
        assignees[0] == "p1c_rac_a" || assignees[0] == "p1c_rac_b",
        "{assignees:?}"
    );
}

#[tokio::test]
async fn idempotency_key_replays_comment_and_attachment_without_duplicates() {
    let base = spawn_test_app_with_db().await.0;
    let (owner_token, _) = register_full(&base, "p1c_idem_owner", "p1c_idem@example.com").await;
    let client = Client::new();
    create_repo(&base, &owner_token, "p1c-idem").await;
    let (_id, number) = create_issue(&base, &owner_token, "p1c_idem_owner", "p1c-idem", "t").await;

    // Same comment request + same key replays the first response.
    let comment_url =
        format!("{base}/api/v1/repos/p1c_idem_owner/p1c-idem/issues/{number}/comments");
    let post_comment = || {
        client
            .post(&comment_url)
            .bearer_auth(&owner_token)
            .header("Idempotency-Key", "p1c-comment-1")
            .json(&json!({"body": "only once"}))
            .send()
    };
    let first = post_comment().await.unwrap();
    let second = post_comment().await.unwrap();
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(second.status(), StatusCode::CREATED);
    let first: Value = first.json().await.unwrap();
    let second: Value = second.json().await.unwrap();
    assert_eq!(first["id"], second["id"]);
    let comments: Vec<Value> = client
        .get(&comment_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(comments.len(), 1);

    // Same multipart upload + same key replays the attachment response.
    let assets_url = format!("{base}/api/v1/repos/p1c_idem_owner/p1c-idem/issues/{number}/assets");
    let upload = || {
        client
            .post(&assets_url)
            .bearer_auth(&owner_token)
            .header("Idempotency-Key", "p1c-asset-1")
            .multipart(
                Form::new().part(
                    "attachment",
                    Part::bytes(b"same bytes".to_vec())
                        .file_name("once.txt")
                        .mime_str("text/plain")
                        .unwrap(),
                ),
            )
            .send()
    };
    let first = upload().await.unwrap();
    let second = upload().await.unwrap();
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(second.status(), StatusCode::CREATED);
    let first_id = first.json::<Value>().await.unwrap()["id"].as_i64();
    let second_id = second.json::<Value>().await.unwrap()["id"].as_i64();
    assert_eq!(first_id, second_id);
    let listed: Vec<Value> = client
        .get(&assets_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
}

async fn make_pat(base: &str, jwt: &str, scopes: &str) -> String {
    let resp = Client::new()
        .post(format!("{base}/api/v1/users/tokens"))
        .bearer_auth(jwt)
        .json(&json!({"name": format!("p1c-{scopes}"), "scopes": scopes}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn restricted_pat_scopes_guard_comment_and_attachment_writes() {
    let base = spawn_test_app_with_db().await.0;
    let (jwt, _) = register_full(&base, "p1c_pat_owner", "p1c_pat@example.com").await;
    let client = Client::new();
    create_repo(&base, &jwt, "p1c-pat").await;
    let (_id, number) = create_issue(&base, &jwt, "p1c_pat_owner", "p1c-pat", "t").await;
    let comment: Value = client
        .post(format!(
            "{base}/api/v1/repos/p1c_pat_owner/p1c-pat/issues/{number}/comments"
        ))
        .bearer_auth(&jwt)
        .json(&json!({"body": "initial"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let comment_id = comment["id"].as_i64().unwrap();
    let comment_url =
        format!("{base}/api/v1/repos/p1c_pat_owner/p1c-pat/issues/comments/{comment_id}");
    let assets_url = format!("{base}/api/v1/repos/p1c_pat_owner/p1c-pat/issues/{number}/assets");
    let read_pat = make_pat(&base, &jwt, "repo:read").await;
    let write_pat = make_pat(&base, &jwt, "repo:write").await;

    // Read-only PAT can read comments but cannot edit/delete or upload.
    let read_comments = client
        .get(format!(
            "{base}/api/v1/repos/p1c_pat_owner/p1c-pat/issues/{number}/comments"
        ))
        .bearer_auth(&read_pat)
        .send()
        .await
        .unwrap();
    assert_eq!(read_comments.status(), StatusCode::OK);
    let read_edit = client
        .patch(&comment_url)
        .bearer_auth(&read_pat)
        .json(&json!({"body": "nope"}))
        .send()
        .await
        .unwrap();
    assert_eq!(read_edit.status(), StatusCode::FORBIDDEN);
    let read_upload = client
        .post(&assets_url)
        .bearer_auth(&read_pat)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(b"x".to_vec())
                    .file_name("x.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(read_upload.status(), StatusCode::FORBIDDEN);

    // Write PAT can edit, delete and upload.
    let edit = client
        .patch(&comment_url)
        .bearer_auth(&write_pat)
        .json(&json!({"body": "edited"}))
        .send()
        .await
        .unwrap();
    assert_eq!(edit.status(), StatusCode::OK);
    let upload = client
        .post(&assets_url)
        .bearer_auth(&write_pat)
        .multipart(
            Form::new().part(
                "attachment",
                Part::bytes(b"x".to_vec())
                    .file_name("x.txt")
                    .mime_str("text/plain")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::CREATED);
    let delete = client
        .delete(&comment_url)
        .bearer_auth(&write_pat)
        .send()
        .await
        .unwrap();
    assert_eq!(delete.status(), StatusCode::NO_CONTENT);
}
