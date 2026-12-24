//! D-group repository operations: fork into an organization, topics, stars
//! and watches, transfer, mirror redaction/validation, autolinks and ref
//! source resolution.

mod common;

use common::{register_full, spawn_test_app_with_root};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};

async fn send_json(request: RequestBuilder, expected: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    assert_eq!(status, expected, "{body}");
    body
}

async fn create_org(base: &str, token: &str, name: &str) {
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/orgs"))
            .bearer_auth(token)
            .json(&json!({"name": name, "display_name": name})),
        StatusCode::CREATED,
    )
    .await;
}

async fn add_member(base: &str, token: &str, org: &str, user_id: i64, role: &str) {
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/orgs/{org}/members"))
            .bearer_auth(token)
            .json(&json!({"user_id": user_id, "role": role})),
        StatusCode::CREATED,
    )
    .await;
}

#[tokio::test]
async fn fork_to_organization_checks_membership_and_keeps_bodyless_compat() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "fo-owner", "fo-owner@example.test").await;
    let (member, member_id) = register_full(&base, "fo-member", "fo-member@example.test").await;
    let (outsider, _) = register_full(&base, "fo-outsider", "fo-outsider@example.test").await;
    create_org(&base, &owner, "fo-acme").await;
    add_member(&base, &owner, "fo-acme", member_id, "member").await;
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "upstream", "auto_init": true, "description": "src"})),
        StatusCode::CREATED,
    )
    .await;

    let source = send_json(
        Client::new()
            .get(format!("{base}/api/v1/repos/fo-owner/upstream"))
            .bearer_auth(&member),
        StatusCode::OK,
    )
    .await;
    assert_eq!(source["supports_org_fork"], true);
    assert_eq!(source["supports_issue_relation_writes"], true);
    assert_eq!(source["supports_release_latest"], true);

    // A member forks into the organization; the directory lands under the org.
    let forked = send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos/fo-owner/upstream/fork"))
            .bearer_auth(&member)
            .json(&json!({"org": "fo-acme"})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(forked["name"], "upstream");
    assert!(forked["org_id"].as_i64().is_some(), "{forked}");
    assert!(forked["origin_repo_id"].as_i64().is_some(), "{forked}");
    assert!(root.join("fo-acme/upstream.git").exists());
    assert!(!root.join("fo-member/upstream.git").exists());

    // Duplicate in the same org is a conflict and leaves the existing repo.
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos/fo-owner/upstream/fork"))
            .bearer_auth(&member)
            .json(&json!({"org": "fo-acme"})),
        StatusCode::CONFLICT,
    )
    .await;

    // An outsider cannot place a fork in the organization.
    let refused = Client::new()
        .post(format!("{base}/api/v1/repos/fo-owner/upstream/fork"))
        .bearer_auth(&outsider)
        .json(&json!({"org": "fo-acme"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(!root.join("fo-outsider/upstream.git").exists());

    // A missing org name is a clean 404, and malformed JSON is a 400.
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos/fo-owner/upstream/fork"))
            .bearer_auth(&member)
            .json(&json!({"org": "fo-missing"})),
        StatusCode::NOT_FOUND,
    )
    .await;
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos/fo-owner/upstream/fork"))
            .bearer_auth(&member)
            .header("content-type", "application/json")
            .body("{not json"),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // The legacy bodyless call still creates a personal fork.
    let personal = send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos/fo-owner/upstream/fork"))
            .bearer_auth(&outsider),
        StatusCode::ACCEPTED,
    )
    .await;
    assert!(personal["org_id"].is_null(), "{personal}");
    assert!(root.join("fo-outsider/upstream.git").exists());
}

#[tokio::test]
async fn topics_update_is_versioned_normalized_and_filtered_before_pagination() {
    let (base, _db, _root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "tp-owner", "tp-owner@example.test").await;
    let api = format!("{base}/api/v1/repos");
    let client = Client::new();

    let created = send_json(
        client
            .post(&api)
            .bearer_auth(&owner)
            .json(&json!({"name": "alpha", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await;
    let version = created["settings_version"].as_str().unwrap().to_string();
    let updated = send_json(
        client
            .patch(format!("{api}/tp-owner/alpha"))
            .bearer_auth(&owner)
            .json(&json!({
                "expected_version": version,
                "topics": ["Rust", "CLI", "rust", "git-ops"]
            })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(updated["topics"], json!(["rust", "cli", "git-ops"]));

    // Stale version is refused and leaves the topics untouched.
    send_json(
        client
            .patch(format!("{api}/tp-owner/alpha"))
            .bearer_auth(&owner)
            .json(&json!({"expected_version": version, "topics": ["other"]})),
        StatusCode::CONFLICT,
    )
    .await;
    let reread = send_json(
        client
            .get(format!("{api}/tp-owner/alpha"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(reread["topics"], json!(["rust", "cli", "git-ops"]));

    // Invalid topics are rejected before anything changes.
    for invalid in [
        json!(["has space"]),
        json!([""]),
        json!(["<script>"]),
        json!([
            "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok",
            "ok", "ok", "ok", "ok", "ok", "ok", "overflow"
        ]),
    ] {
        let version = reread["settings_version"].as_str().unwrap();
        send_json(
            client
                .patch(format!("{api}/tp-owner/alpha"))
                .bearer_auth(&owner)
                .json(&json!({"expected_version": version, "topics": invalid})),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }

    // Create other repositories: one matches the topic, two do not. A topic
    // query with per_page=1 must return the matching repo, not the first repo.
    for (name, topics) in [
        ("beta", Some(json!(["rust"]))),
        ("gamma", Some(json!(["cli"]))),
        ("delta", None),
    ] {
        let created = send_json(
            client
                .post(&api)
                .bearer_auth(&owner)
                .json(&json!({"name": name, "auto_init": true})),
            StatusCode::CREATED,
        )
        .await;
        if let Some(topics) = topics {
            let version = created["settings_version"].as_str().unwrap();
            send_json(
                client
                    .patch(format!("{api}/tp-owner/{name}"))
                    .bearer_auth(&owner)
                    .json(&json!({"expected_version": version, "topics": topics})),
                StatusCode::OK,
            )
            .await;
        }
    }
    let page = send_json(
        client
            .get(format!("{api}/tp-owner?topic=RUST&per_page=1&page=1"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(page["pagination"]["total"], 2, "{page}");
    assert_eq!(page["data"].as_array().unwrap().len(), 1);
    assert_eq!(page["data"][0]["name"], "alpha");
    assert!(page["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "topic"));
    let page2 = send_json(
        client
            .get(format!("{api}/tp-owner?topic=rust&per_page=1&page=2"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(page2["data"][0]["name"], "beta");

    // A missing filter key on an older server is what the CLI guards against;
    // the new server always confirms `topic`.
    let no_match = send_json(
        client
            .get(format!("{api}/tp-owner?topic=absent"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(no_match["pagination"]["total"], 0);
    send_json(
        client.get(format!("{api}/tp-owner?topic=has%20space")),
        StatusCode::BAD_REQUEST,
    )
    .await;
}

#[tokio::test]
async fn stars_and_watches_are_idempotent_and_list_only_active_people() {
    let (base, _db, _root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "sw-owner", "sw-owner@example.test").await;
    let (fan, fan_id) = register_full(&base, "sw-fan", "sw-fan@example.test").await;
    let (other, other_id) = register_full(&base, "sw-other", "sw-other@example.test").await;
    let api = format!("{base}/api/v1/repos/sw-owner/swrepo/starred");
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "swrepo", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await;
    let client = Client::new();

    // Unstar on an unstarred repo is a no-op, then star (toggle) and remove.
    let value = send_json(
        client
            .delete(format!("{base}/api/v1/repos/sw-owner/swrepo/star"))
            .bearer_auth(&fan),
        StatusCode::OK,
    )
    .await;
    assert_eq!(value["starred"], false);
    let value = send_json(
        client
            .put(format!("{base}/api/v1/repos/sw-owner/swrepo/star"))
            .bearer_auth(&fan),
        StatusCode::OK,
    )
    .await;
    assert_eq!(value["starred"], true);
    // Two clients that observed an unstarred repository may both submit
    // the desired state. Neither may undo the other's star.
    let set = || {
        send_json(
            client
                .put(format!(
                    "{base}/api/v1/repos/sw-owner/swrepo/star?starred=true"
                ))
                .bearer_auth(&fan),
            StatusCode::OK,
        )
    };
    let (first, second) = tokio::join!(set(), set());
    assert_eq!(first["starred"], true);
    assert_eq!(second["starred"], true);
    let status = send_json(client.get(&api).bearer_auth(&fan), StatusCode::OK).await;
    assert_eq!(status["starred"], true);
    let list = send_json(
        client.get(format!("{base}/api/v1/repos/sw-owner/swrepo/stargazers")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["pagination"]["total"], 1);
    assert_eq!(list["data"][0]["username"], "sw-fan");
    assert_eq!(list["data"][0]["user_id"], fan_id);
    let value = send_json(
        client
            .delete(format!("{base}/api/v1/repos/sw-owner/swrepo/star"))
            .bearer_auth(&fan),
        StatusCode::OK,
    )
    .await;
    assert_eq!(value["starred"], false);
    // Deleting again stays false.
    let value = send_json(
        client
            .delete(format!("{base}/api/v1/repos/sw-owner/swrepo/star"))
            .bearer_auth(&fan),
        StatusCode::OK,
    )
    .await;
    assert_eq!(value["starred"], false);
    // Anonymous star is refused.
    let unauthorized = client
        .put(format!("{base}/api/v1/repos/sw-owner/swrepo/star"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    // Watchers list only `watching`, not `ignoring` or unwatched users.
    let watch = |token: &str, state: &str| {
        client
            .put(format!("{base}/api/v1/repos/sw-owner/swrepo/watch"))
            .bearer_auth(token)
            .json(&json!({"state": state}))
    };
    send_json(watch(&fan, "watching"), StatusCode::OK).await;
    send_json(watch(&other, "ignoring"), StatusCode::OK).await;
    let listed = send_json(
        client.get(format!("{base}/api/v1/repos/sw-owner/swrepo/watchers")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["pagination"]["total"], 1);
    assert_eq!(listed["data"][0]["username"], "sw-fan");
    assert_ne!(listed["data"][0]["user_id"], other_id);
    let state = send_json(
        client
            .get(format!("{base}/api/v1/repos/sw-owner/swrepo/watch"))
            .bearer_auth(&fan),
        StatusCode::OK,
    )
    .await;
    assert_eq!(state["watch_state"], "watching");
    let stopped = send_json(
        client
            .delete(format!("{base}/api/v1/repos/sw-owner/swrepo/watch"))
            .bearer_auth(&fan),
        StatusCode::OK,
    )
    .await;
    assert_eq!(stopped["watch_state"], "not_watching");
    let listed = send_json(
        client.get(format!("{base}/api/v1/repos/sw-owner/swrepo/watchers")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["pagination"]["total"], 0);
}

#[tokio::test]
async fn transfer_moves_the_repo_and_old_route_does_not_reach_the_new_one() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "trf-owner", "trf-owner@example.test").await;
    let _new_owner = register_full(&base, "trf-dest", "trf-dest@example.test")
        .await
        .0;
    create_org(&base, &owner, "trf-org").await;
    let created = send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "movable", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await;
    let old_id = created["id"].as_i64().unwrap();
    let moved = send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos/trf-owner/movable/transfer"))
            .bearer_auth(&owner)
            .json(&json!({"new_owner": "trf-org"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(moved["id"], old_id);
    assert!(moved["org_id"].as_i64().is_some());
    assert!(root.join("trf-org/movable.git").exists());
    assert!(!root.join("trf-owner/movable.git").exists());

    // A new repository at the old path gets a different id and does not show
    // the moved repository's contents.
    let replacement = send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "movable"})),
        StatusCode::CREATED,
    )
    .await;
    assert_ne!(replacement["id"].as_i64().unwrap(), old_id);
    let old_view = send_json(
        Client::new()
            .get(format!("{base}/api/v1/repos/trf-owner/movable"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(old_view["id"], replacement["id"]);
    let moved_view = send_json(
        Client::new()
            .get(format!("{base}/api/v1/repos/trf-org/movable"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(moved_view["id"], old_id);

    // An account cannot move into another personal account.
    let refused = Client::new()
        .post(format!("{base}/api/v1/repos/trf-owner/movable/transfer"))
        .bearer_auth(&owner)
        .json(&json!({"new_owner": "trf-dest"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn mirrors_reject_credentials_in_urls_and_never_echo_the_password() {
    let (base, _db, _root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "mr-owner", "mr-owner@example.test").await;
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "mirrored"})),
        StatusCode::CREATED,
    )
    .await;
    let client = Client::new();
    let mirror = format!("{base}/api/v1/repos/mr-owner/mirrored/mirror");
    let push = format!("{base}/api/v1/repos/mr-owner/mirrored/push-mirror");

    // Embedded credentials are refused without echoing the URL secret.
    for url in [
        "http://user:supersecret@127.0.0.1:9/upstream.git",
        "https://token@example.invalid/upstream.git",
    ] {
        let response = client
            .post(&mirror)
            .bearer_auth(&owner)
            .json(&json!({"url": url, "sync_interval_seconds": 3600}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let text = response.text().await.unwrap();
        assert!(!text.contains("supersecret"), "{text}");
    }
    let response = client
        .post(&push)
        .bearer_auth(&owner)
        .json(&json!({"url": "http://user:pushsecret@127.0.0.1:9/target.git"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = response.text().await.unwrap();
    assert!(!text.contains("pushsecret"), "{text}");

    // The stored password ciphertext is never returned by create/get/update.
    let created = send_json(
        client.post(&mirror).bearer_auth(&owner).json(&json!({
            "url": "http://127.0.0.1:9/upstream.git",
            "username": "reader",
            "password": "mirror-secret",
            "sync_interval_seconds": 3600
        })),
        StatusCode::CREATED,
    )
    .await;
    assert!(created.get("password_encrypted").is_none(), "{created}");
    assert_eq!(created["has_password"], true);
    let text = created.to_string();
    assert!(!text.contains("mirror-secret"), "{text}");

    let fetched = send_json(client.get(&mirror).bearer_auth(&owner), StatusCode::OK).await;
    assert!(fetched.get("password_encrypted").is_none(), "{fetched}");
    assert_eq!(fetched["has_password"], true);
    let updated = send_json(
        client
            .patch(&mirror)
            .bearer_auth(&owner)
            .json(&json!({"url": "http://127.0.0.1:9/upstream2.git"})),
        StatusCode::OK,
    )
    .await;
    assert!(updated.get("password_encrypted").is_none(), "{updated}");

    // A reader without write access cannot read or change mirror settings.
    let (reader, _) = register_full(&base, "mr-reader", "mr-reader@example.test").await;
    let denied = client
        .get(&mirror)
        .bearer_auth(&reader)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    send_json(
        client.delete(&mirror).bearer_auth(&owner),
        StatusCode::NO_CONTENT,
    )
    .await;
    send_json(
        client.delete(&push).bearer_auth(&owner),
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn autolinks_validate_crud_and_follow_repository_renames() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "al-owner", "al-owner@example.test").await;
    let (other, _) = register_full(&base, "al-other", "al-other@example.test").await;
    let client = Client::new();
    let created = send_json(
        client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "links", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await;
    let version = created["settings_version"].as_str().unwrap();
    let base_path = format!("{base}/api/v1/repos/al-owner/links/autolinks");

    // Invalid prefixes and templates are refused before remembering anything.
    for body in [
        json!({"key_prefix": "bad prefix", "url_template": "https://x.test/{number}"}),
        json!({"key_prefix": "-bad", "url_template": "https://x.test/{number}"}),
        json!({"key_prefix": "OK", "url_template": "ftp://x.test/{number}"}),
        json!({"key_prefix": "OK", "url_template": "https://x.test/number"}),
        json!({"key_prefix": "OK", "url_template": "https://user:pw@x.test/{number}"}),
        json!({"key_prefix": "OK", "url_template": "https://x.test/{number}?a={other}"}),
        json!({"key_prefix": "OK", "url_template": "https://x.test/a b/{number}"}),
    ] {
        let response = client
            .post(&base_path)
            .bearer_auth(&owner)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
    }
    assert!(!root
        .join("al-owner/links.git/ironforge-autolinks.json")
        .exists());

    // Non-admins can read public configuration but cannot write it.
    let denied = client
        .post(&base_path)
        .bearer_auth(&other)
        .json(&json!({"key_prefix": "TN", "url_template": "https://tracker.test/{number}"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let preview = send_json(
        client.post(&base_path).bearer_auth(&owner).json(&json!({
            "key_prefix": "TN",
            "url_template": "https://tracker.test/{number}",
            "dry_run": true
        })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["would_create"]["key_prefix"], "TN");
    let empty = send_json(client.get(&base_path).bearer_auth(&other), StatusCode::OK).await;
    assert_eq!(empty, json!([]));

    let rule = send_json(
        client.post(&base_path).bearer_auth(&owner).json(&json!({
            "key_prefix": "TN",
            "url_template": "https://tracker.test/{number}",
            "is_alphanumeric": true
        })),
        StatusCode::CREATED,
    )
    .await;
    let id = rule["id"].as_i64().unwrap();
    assert!(id >= 1, "created autolink IDs start at 1: {rule}");
    assert_eq!(rule["is_alphanumeric"], true);
    send_json(
        client
            .post(&base_path)
            .bearer_auth(&owner)
            .json(&json!({"key_prefix": "tn", "url_template": "https://other.test/{number}"})),
        StatusCode::CONFLICT,
    )
    .await;

    let preview = send_json(
        client
            .patch(format!("{base_path}/{id}"))
            .bearer_auth(&owner)
            .json(&json!({"key_prefix": "TICKET", "dry_run": true})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["would_update"]["key_prefix"], "TICKET");
    let updated = send_json(
        client
            .patch(format!("{base_path}/{id}"))
            .bearer_auth(&owner)
            .json(&json!({"key_prefix": "TICKET"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(updated["key_prefix"], "TICKET");
    assert_eq!(updated["url_template"], "https://tracker.test/{number}");

    // Rename moves the bare directory and its autolink configuration with it;
    // the old route no longer resolves.
    let moved = send_json(
        client
            .post(format!("{base}/api/v1/repos/al-owner/links/rename"))
            .bearer_auth(&owner)
            .json(&json!({"new_name": "renamed-links", "expected_version": version})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(moved["name"], "renamed-links");
    let renamed_path = format!("{base}/api/v1/repos/al-owner/renamed-links/autolinks");
    let listed = send_json(client.get(&renamed_path), StatusCode::OK).await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["key_prefix"], "TICKET");
    send_json(client.get(&base_path), StatusCode::NOT_FOUND).await;

    // Archived repositories keep reads but refuse writes.
    let archived = send_json(
        client
            .post(format!(
                "{base}/api/v1/repos/al-owner/renamed-links/archive"
            ))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(archived["archived"], true);
    let _ = send_json(client.get(&renamed_path), StatusCode::OK).await;
    send_json(
        client
            .post(&renamed_path)
            .bearer_auth(&owner)
            .json(&json!({"key_prefix": "NO", "url_template": "https://x.test/{number}"})),
        StatusCode::FORBIDDEN,
    )
    .await;
    send_json(
        client
            .post(format!(
                "{base}/api/v1/repos/al-owner/renamed-links/unarchive"
            ))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;

    // Delete previews first and only removes on the real call.
    let preview = send_json(
        client
            .delete(format!("{renamed_path}/{id}?dry_run=true"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["dry_run"], true);
    let listed = send_json(client.get(&renamed_path), StatusCode::OK).await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let deleted = send_json(
        client
            .delete(format!("{renamed_path}/{id}"))
            .bearer_auth(&owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(deleted, json!({"id": id, "deleted": true}));
    let removed = serde_json::from_slice::<Value>(
        &client
            .get(format!("{renamed_path}/{id}"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(removed["error"].is_object());
}

#[tokio::test]
async fn ref_sources_accept_short_names_but_reject_ambiguity() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "rf-owner", "rf-owner@example.test").await;
    send_json(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "refs", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await;
    let repo = format!("{base}/api/v1/repos/rf-owner/refs");
    let client = Client::new();
    let base_sha = rg_git::ops::try_rev_parse(&root.join("rf-owner/refs.git"), "refs/heads/main")
        .unwrap()
        .unwrap();

    // Short branch name resolves like the full ref.
    let branch = send_json(
        client
            .post(format!("{repo}/refs/branches"))
            .bearer_auth(&owner)
            .json(&json!({"name": "short/from-main", "source": "main"})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(branch["sha"], base_sha);

    // Short tag name resolves; full ref is distinct from a short name.
    let tag = send_json(
        client
            .post(format!("{repo}/refs/tags"))
            .bearer_auth(&owner)
            .json(&json!({"name": "v1", "source": "refs/heads/main"})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(tag["sha"], base_sha);
    let from_tag = send_json(
        client
            .post(format!("{repo}/refs/branches"))
            .bearer_auth(&owner)
            .json(&json!({"name": "from-tag", "source": "v1"})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(from_tag["sha"], base_sha);

    // Make a branch and tag with the same short name pointing at different
    // commits; using the bare name must be refused, full refs still work.
    let gateway = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    let path = root.join("rf-owner/refs.git");
    for args in [
        vec!["update-ref", "refs/tags/same", &base_sha],
        vec!["checkout", "--detach", &base_sha],
    ] {
        let _ = gateway.run(&args, Some(&path));
    }
    // Create a second commit through the contents API on a branch named `same`.
    send_json(
        client
            .post(format!("{repo}/refs/branches"))
            .bearer_auth(&owner)
            .json(&json!({"name": "same", "source": "refs/heads/main"})),
        StatusCode::CREATED,
    )
    .await;
    let committed = send_json(
        client
            .post(format!("{repo}/contents/a.txt"))
            .bearer_auth(&owner)
            .json(&json!({"branch": "same", "message": "second", "content": "x"})),
        StatusCode::OK,
    )
    .await;
    let second = committed["commit_sha"].as_str().unwrap().to_string();
    assert_ne!(second, base_sha);
    let ambiguous = client
        .post(format!("{repo}/refs/branches"))
        .bearer_auth(&owner)
        .json(&json!({"name": "amb", "source": "same"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ambiguous.status(), StatusCode::BAD_REQUEST);
    let qualified = send_json(
        client
            .post(format!("{repo}/refs/branches"))
            .bearer_auth(&owner)
            .json(&json!({"name": "amb-branch", "source": "refs/heads/same"})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(qualified["sha"], second);
    let qualified_tag = send_json(
        client
            .post(format!("{repo}/refs/branches"))
            .bearer_auth(&owner)
            .json(&json!({"name": "amb-tag", "source": "refs/tags/same"})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(qualified_tag["sha"], base_sha);

    // A full commit ID still works and is distinguished from a ref name.
    let from_commit = send_json(
        client
            .post(format!("{repo}/refs/tags"))
            .bearer_auth(&owner)
            .json(&json!({"name": "from-sha", "source": second})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(from_commit["sha"], second);

    // Deleting a tag requires the expected SHA for a real delete; dry-run can
    // preview it, and a stale SHA is refused.
    let preview = send_json(
        client
            .post(format!("{repo}/refs/tags/delete"))
            .bearer_auth(&owner)
            .json(&json!({"name": "v1", "dry_run": true})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["sha"], base_sha);
    send_json(
        client
            .post(format!("{repo}/refs/tags/delete"))
            .bearer_auth(&owner)
            .json(&json!({"name": "v1"})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    send_json(
        client
            .post(format!("{repo}/refs/tags/delete"))
            .bearer_auth(&owner)
            .json(&json!({"name": "v1", "expected_sha": second})),
        StatusCode::CONFLICT,
    )
    .await;
    // The same rules apply to branch rename previews.
    let moved = send_json(
        client
            .post(format!("{repo}/refs/branches/rename"))
            .bearer_auth(&owner)
            .json(
                &json!({"name": "short/from-main", "new_name": "short/renamed", "dry_run": true}),
            ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(moved["sha"], base_sha);
}

#[tokio::test]
async fn repo_ops_work_on_the_configured_database_backend() {
    // Runs on SQLite by default and on PostgreSQL/MySQL when
    // IRONFORGE_TEST_DATABASE_URL points at a disposable migrated database.
    let (base, _db, root) = common::spawn_test_app_on_env_db_with_root().await;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let owner_name = format!("db-owner-{stamp}");
    let member_name = format!("db-member-{stamp}");
    let org_name = format!("db-org-{stamp}");
    let (owner, _) = register_full(&base, &owner_name, "db-owner@example.test").await;
    let (member, member_id) = register_full(&base, &member_name, "db-member@example.test").await;
    create_org(&base, &owner, &org_name).await;
    add_member(&base, &owner, &org_name, member_id, "member").await;

    let client = Client::new();
    let created = send_json(
        client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "topic-repo", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await;
    let version = created["settings_version"].as_str().unwrap();
    let updated = send_json(
        client
            .patch(format!("{base}/api/v1/repos/{owner_name}/topic-repo"))
            .bearer_auth(&owner)
            .json(&json!({"expected_version": version, "topics": ["Database", "ops"]})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(updated["topics"], json!(["database", "ops"]));
    let listed = send_json(
        client.get(format!(
            "{base}/api/v1/repos/{owner_name}?topic=database&per_page=1"
        )),
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["pagination"]["total"], 1, "{listed}");
    assert_eq!(listed["data"][0]["name"], "topic-repo");

    let forked = send_json(
        client
            .post(format!("{base}/api/v1/repos/{owner_name}/topic-repo/fork"))
            .bearer_auth(&member)
            .json(&json!({"org": org_name})),
        StatusCode::ACCEPTED,
    )
    .await;
    assert!(forked["org_id"].as_i64().is_some());
    assert!(root.join(format!("{org_name}/topic-repo.git")).exists());

    send_json(
        client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "transfer-repo", "auto_init": true})),
        StatusCode::CREATED,
    )
    .await;
    let moved = send_json(
        client
            .post(format!(
                "{base}/api/v1/repos/{owner_name}/transfer-repo/transfer"
            ))
            .bearer_auth(&owner)
            .json(&json!({"new_owner": org_name})),
        StatusCode::OK,
    )
    .await;
    assert!(moved["org_id"].as_i64().is_some());
    assert!(root.join(format!("{org_name}/transfer-repo.git")).exists());
}
