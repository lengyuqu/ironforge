//! Integration tests for Wiki endpoints + revision history.
//!
//! Guards:
//!   POST   /repos/:o/:r/wiki                   — create page
//!   GET    /repos/:o/:r/wiki                   — list pages
//!   GET    /repos/:o/:r/wiki/:title            — get page
//!   PATCH  /repos/:o/:r/wiki/:title            — update page (saves revision)
//!   DELETE /repos/:o/:r/wiki/:title            — delete page
//!   GET    /repos/:o/:r/wiki/:title/history    — list revisions
//!   GET    /repos/:o/:r/wiki/:title/revisions/:id — get single revision

mod common;

use common::{create_repo, register_user, spawn_test_app};

const PW: &str = "Qz7$wRtm";

async fn version(client: &reqwest::Client, url: &str, token: &str) -> String {
    client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["version"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn setup(suffix: &str) -> (String, String, String, String) {
    let base = spawn_test_app().await;
    let owner = format!("wikiuser{suffix}");
    let token = register_user(&base, &owner, &format!("wikiuser{suffix}@example.com"), PW).await;
    let repo = format!("wikirepo{suffix}");
    create_repo(&base, &token, &repo).await;
    (base, token, owner, repo)
}

#[tokio::test]
async fn test_wiki_create_and_get() {
    let (base, token, owner, repo) = setup("1").await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{}/api/v1/repos/{}/{}/wiki", base, owner, repo))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "Home", "content": "# Welcome"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        201,
        "create wiki page failed: {}",
        resp.status()
    );
    let page: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(page["title"], "Home");
    assert_eq!(page["content"], "# Welcome");

    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/wiki/Home",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let got: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(got["content"], "# Welcome");
}

#[tokio::test]
async fn test_wiki_list_pages() {
    let (base, token, owner, repo) = setup("2").await;
    let client = reqwest::Client::new();

    for title in &["Alpha", "Beta", "Gamma"] {
        client
            .post(format!("{}/api/v1/repos/{}/{}/wiki", base, owner, repo))
            .bearer_auth(&token)
            .json(&serde_json::json!({"title": title, "content": format!("# {}", title)}))
            .send()
            .await
            .unwrap();
    }

    let resp = client
        .get(format!("{}/api/v1/repos/{}/{}/wiki", base, owner, repo))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let pages: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(pages.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn test_wiki_update_page() {
    let (base, token, owner, repo) = setup("3").await;
    let client = reqwest::Client::new();

    client
        .post(format!("{}/api/v1/repos/{}/{}/wiki", base, owner, repo))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "Guide", "content": "v1"}))
        .send()
        .await
        .unwrap();

    let resp = client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/wiki/Guide",
            base, owner, repo
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"content": "v2", "expected_version": version(&client, &format!("{}/api/v1/repos/{}/{}/wiki/Guide", base, owner, repo), &token).await, "message": "Updated guide"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "update failed: {}", resp.status());
    let page: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(page["content"], "v2");
}

#[tokio::test]
async fn test_wiki_revision_history() {
    let (base, token, owner, repo) = setup("4").await;
    let client = reqwest::Client::new();

    // Create page
    client
        .post(format!("{}/api/v1/repos/{}/{}/wiki", base, owner, repo))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "Changelog", "content": "initial"}))
        .send()
        .await
        .unwrap();

    // History should be empty (no edits yet)
    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/wiki/Changelog/history",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let revs: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        revs.as_array().unwrap().len(),
        0,
        "no revisions before first update"
    );

    // Update once → revision of the initial content is saved
    client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/wiki/Changelog",
            base, owner, repo
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"content": "v2 content", "expected_version": version(&client, &format!("{}/api/v1/repos/{}/{}/wiki/Changelog", base, owner, repo), &token).await, "message": "second"}))
        .send()
        .await
        .unwrap();

    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/wiki/Changelog/history",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let revs: serde_json::Value = resp.json().await.unwrap();
    let arr = revs.as_array().unwrap();
    assert_eq!(arr.len(), 1, "expected 1 revision after first update");
    assert_eq!(arr[0]["version"], 1);
    assert_eq!(arr[0]["content"], "initial");

    // Update again → 2 revisions total
    client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/wiki/Changelog",
            base, owner, repo
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"content": "v3 content", "expected_version": version(&client, &format!("{}/api/v1/repos/{}/{}/wiki/Changelog", base, owner, repo), &token).await, "message": "third"}))
        .send()
        .await
        .unwrap();

    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/wiki/Changelog/history",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap();
    let revs2: serde_json::Value = resp.json().await.unwrap();
    let revisions = revs2.as_array().unwrap();
    assert_eq!(revisions.len(), 2, "expected 2 revisions");

    let url = format!("{base}/api/v1/repos/{owner}/{repo}/wiki/Changelog/history");
    for (index, revision) in revisions.iter().enumerate() {
        let summary: serde_json::Value = client
            .get(format!("{url}?summary=true&page={}&per_page=1", index + 1))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(summary["pagination"]["total"], 2);
        let rows = summary["data"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], revision["id"]);
        assert_eq!(rows[0]["version"], revision["version"]);
        assert_eq!(rows[0]["message"], revision["message"]);
        assert!(rows[0].get("content").is_none());
    }
}

#[tokio::test]
async fn test_wiki_get_specific_revision() {
    let (base, token, owner, repo) = setup("5").await;
    let client = reqwest::Client::new();

    client
        .post(format!("{}/api/v1/repos/{}/{}/wiki", base, owner, repo))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "Notes", "content": "original text"}))
        .send()
        .await
        .unwrap();

    client
        .patch(format!(
            "{}/api/v1/repos/{}/{}/wiki/Notes",
            base, owner, repo
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({"content": "updated text", "expected_version": version(&client, &format!("{}/api/v1/repos/{}/{}/wiki/Notes", base, owner, repo), &token).await}))
        .send()
        .await
        .unwrap();

    // Fetch history to get revision id
    let revs: serde_json::Value = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/wiki/Notes/history",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev_id = revs[0]["id"].as_i64().unwrap();

    // Fetch that specific revision
    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/wiki/Notes/revisions/{}",
            base, owner, repo, rev_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let rev: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(rev["content"], "original text");
    assert_eq!(rev["id"], rev_id);
}

#[tokio::test]
async fn test_revision_must_belong_to_authorized_repository_and_page() {
    let base = spawn_test_app().await;
    common::register_bootstrap_admin(&base).await;
    let owner_token = register_user(&base, "wikiauthor", "wikiauthor@example.com", PW).await;
    let visitor_token = register_user(&base, "wikivisitor", "wikivisitor@example.com", PW).await;
    let client = reqwest::Client::new();
    for (token, name) in [(&owner_token, "private"), (&visitor_token, "own")] {
        let response = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(token)
            .json(&serde_json::json!({"name":name,"is_private":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
    }
    let private = format!("{base}/api/v1/repos/wikiauthor/private/wiki");
    let visitor = format!("{base}/api/v1/repos/wikivisitor/own/wiki");
    for (root, token, title, text) in [
        (&private, &owner_token, "Secret", "private old content"),
        (&private, &owner_token, "Other", "same repo other page"),
        (&visitor, &visitor_token, "Own", "visitor page"),
    ] {
        let response = client
            .post(root)
            .bearer_auth(token)
            .json(&serde_json::json!({"title":title,"content":text}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
    }
    assert_eq!(
        client
            .patch(format!("{private}/Secret"))
            .bearer_auth(&owner_token)
            .json(&serde_json::json!({"content":"private new content", "expected_version": version(&client, &format!("{private}/Secret"), &owner_token).await}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let revisions: serde_json::Value = client
        .get(format!("{private}/Secret/history"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = revisions[0]["id"].as_i64().unwrap();
    let denied_summary = client
        .get(format!("{private}/Secret/history?summary=true"))
        .bearer_auth(&visitor_token)
        .send()
        .await
        .unwrap();
    assert_eq!(denied_summary.status(), 403);
    let response = client
        .get(format!("{private}/Secret/revisions/{id}"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["content"],
        "private old content"
    );
    for (url, token) in [
        (format!("{visitor}/Own/revisions/{id}"), &visitor_token),
        (format!("{visitor}/Missing/revisions/{id}"), &visitor_token),
        (format!("{private}/Other/revisions/{id}"), &owner_token),
        (format!("{private}/Missing/revisions/{id}"), &owner_token),
        (
            format!("{private}/Secret/revisions/{}", i64::MAX),
            &owner_token,
        ),
    ] {
        let response = client.get(url).bearer_auth(token).send().await.unwrap();
        assert_eq!(response.status(), 404);
        assert!(!response
            .text()
            .await
            .unwrap()
            .contains("private old content"));
    }
    let response = client
        .get(format!("{private}/Secret/revisions/{id}"))
        .bearer_auth(&visitor_token)
        .send()
        .await
        .unwrap();
    assert!([
        reqwest::StatusCode::FORBIDDEN,
        reqwest::StatusCode::NOT_FOUND
    ]
    .contains(&response.status()));
    assert!(!response
        .text()
        .await
        .unwrap()
        .contains("private old content"));
}

#[tokio::test]
async fn test_wiki_delete_page() {
    let (base, token, owner, repo) = setup("6").await;
    let client = reqwest::Client::new();

    client
        .post(format!("{}/api/v1/repos/{}/{}/wiki", base, owner, repo))
        .bearer_auth(&token)
        .json(&serde_json::json!({"title": "Temp", "content": "delete me"}))
        .send()
        .await
        .unwrap();

    let resp = client
        .delete(format!(
            "{}/api/v1/repos/{}/{}/wiki/Temp",
            base, owner, repo
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "delete failed: {}",
        resp.status()
    );

    // Should be 404 now
    let resp = client
        .get(format!(
            "{}/api/v1/repos/{}/{}/wiki/Temp",
            base, owner, repo
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn simultaneous_wiki_edits_require_a_current_version() {
    let (base, _db) = common::spawn_test_app_on_env_db().await;
    let owner = "wiki_race_owner".to_string();
    let repo = "wiki_race_repo".to_string();
    let token = register_user(&base, &owner, "wiki_race@example.com", PW).await;
    create_repo(&base, &token, &repo).await;
    let client = reqwest::Client::new();
    let root = format!("{base}/api/v1/repos/{owner}/{repo}/wiki");
    let created: serde_json::Value = client
        .post(&root)
        .bearer_auth(&token)
        .json(&serde_json::json!({"title":"Race","content":"original"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let page = format!("{root}/Race");
    let old_version = created["version"].as_str().unwrap();
    let a = client
        .patch(&page)
        .bearer_auth(&token)
        .json(&serde_json::json!({"content":"first", "expected_version":old_version}))
        .send();
    let b = client
        .patch(&page)
        .bearer_auth(&token)
        .json(&serde_json::json!({"content":"second", "expected_version":old_version}))
        .send();
    let (a, b) = tokio::join!(a, b);
    let mut statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    let current: serde_json::Value = client
        .get(&page)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(current["version"], old_version);
    assert!(["first", "second"].contains(&current["content"].as_str().unwrap()));
    let history: serde_json::Value = client
        .get(format!("{page}/history"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["content"], "original");
    assert_eq!(
        client
            .patch(&page)
            .bearer_auth(&token)
            .json(&serde_json::json!({"content":"missing version"}))
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
}

#[tokio::test]
async fn legacy_out_of_order_revision_numbers_advance_from_the_maximum() {
    let (base, db) = common::spawn_test_app_on_env_db().await;
    let token = register_user(&base, "wiki_legacy_owner", "wiki_legacy@example.com", PW).await;
    create_repo(&base, &token, "legacy").await;
    let client = reqwest::Client::new();
    let root = format!("{base}/api/v1/repos/wiki_legacy_owner/legacy/wiki");
    let created: serde_json::Value = client
        .post(&root)
        .bearer_auth(&token)
        .json(&serde_json::json!({"title":"Home", "content":"current"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let page_id = created["id"].as_i64().unwrap();
    for number in [5, 3] {
        rg_db::ops::wiki_revision_ops::create(
            &db,
            rg_db::entities::wiki_revision::ActiveModel {
                id: sea_orm::NotSet,
                wiki_page_id: sea_orm::Set(page_id),
                content: sea_orm::Set(format!("old {number}")),
                message: sea_orm::Set(None),
                author_id: sea_orm::Set(None),
                version: sea_orm::Set(number),
                created_at: sea_orm::Set(chrono::Utc::now()),
            },
        )
        .await
        .unwrap();
    }
    let page = format!("{root}/Home");
    let version = version(&client, &page, &token).await;
    assert_eq!(
        client
            .patch(&page)
            .bearer_auth(&token)
            .json(&serde_json::json!({"content":"new", "expected_version":version}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let history: serde_json::Value = client
        .get(format!("{page}/history"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history[0]["version"], 6);
    assert_eq!(history[0]["content"], "current");
}
