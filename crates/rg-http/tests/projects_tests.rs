//! P2 A-group: personal cross-repository projects.
//!
//! Covers two accounts, two personal private repositories and one
//! organization, same-number issues/PRs across repositories, duplicate add
//! races, optimistic version conflicts, cross-page listing, close/reopen,
//! repository rename/transfer, collaborator and organization revocation,
//! delete + path reuse, repository-limited PATs, and existing repository
//! boards staying intact.
//!
//! SQLite by default; set `IRONFORGE_TEST_DATABASE_URL` to run the same cases
//! on a freshly migrated PostgreSQL or MySQL database.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use common::{create_issue, register_full, spawn_test_app_on_env_db};
use reqwest::{Client, RequestBuilder, StatusCode};
use rg_db::entities::pull_request;
use rg_db::sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

fn tag() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    format!(
        "{:x}{:x}",
        nanos & 0xffff_ffff,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

async fn check(request: RequestBuilder, expected: u16) -> Value {
    let response = request.send().await.expect("request");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    assert_eq!(status, expected, "unexpected status; body: {text}");
    if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))
    }
}

struct Repo {
    id: i64,
}

async fn create_repo(
    base: &str,
    token: &str,
    name: &str,
    is_private: bool,
    org: Option<&str>,
) -> Repo {
    let body = check(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(token)
            .json(&json!({
                "name": name,
                "is_private": is_private,
                "org": org,
            })),
        201,
    )
    .await;
    Repo {
        id: body["id"].as_i64().expect("repo id"),
    }
}

async fn seed_pr(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    author_id: i64,
    number: i64,
    title: &str,
) -> i64 {
    let now = Utc::now();
    let row = pull_request::ActiveModel {
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(title.to_string()),
        body: Set(None),
        state: Set("open".into()),
        is_draft: Set(false),
        auto_merge_enabled: Set(false),
        auto_merge_strategy: Set(None),
        auto_merge_enabled_by_id: Set(None),
        auto_merge_enabled_at: Set(None),
        auto_merge_expected_head_sha: Set(None),
        author_id: Set(author_id),
        reviewer_id: Set(None),
        head_branch: Set("feature".into()),
        base_branch: Set("main".into()),
        head_sha: Set(Some("deadbeef".into())),
        merge_strategy: Set(None),
        merge_commit_sha: Set(None),
        head_repo_id: Set(None),
        milestone_id: Set(None),
        labels: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        closed_at: Set(None),
        merged_at: Set(None),
        ..Default::default()
    };
    row.insert(db).await.expect("seed pull request").id
}

async fn create_project(base: &str, token: &str, name: &str) -> Value {
    check(
        Client::new()
            .post(format!("{base}/api/v1/projects"))
            .bearer_auth(token)
            .json(&json!({"name": name, "description": "cross-repo work"})),
        201,
    )
    .await
}

async fn add_item(
    base: &str,
    token: &str,
    project_id: i64,
    repo: &str,
    kind: &str,
    number: i64,
) -> RequestBuilder {
    Client::new()
        .post(format!("{base}/api/v1/projects/{project_id}/items"))
        .bearer_auth(token)
        .json(&json!({"repo": repo, "type": kind, "number": number}))
}

async fn list_items(base: &str, token: &str, project_id: i64, query: &str) -> Value {
    check(
        Client::new()
            .get(format!("{base}/api/v1/projects/{project_id}/items{query}"))
            .bearer_auth(token),
        200,
    )
    .await
}

async fn get_project(base: &str, token: &str, project_id: i64) -> Value {
    check(
        Client::new()
            .get(format!("{base}/api/v1/projects/{project_id}"))
            .bearer_auth(token),
        200,
    )
    .await
}

#[tokio::test]
async fn cross_repo_projects_visibility_versions_and_compatibility() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let id = tag();
    let alice_name = format!("pa-{id}");
    let bob_name = format!("pb-{id}");
    let org = format!("po-{id}");
    let (alice, alice_id) =
        register_full(&base, &alice_name, &format!("{alice_name}@example.test")).await;
    let (bob, bob_id) = register_full(&base, &bob_name, &format!("{bob_name}@example.test")).await;
    let api = format!("{base}/api/v1");

    // ── Two personal private repos owned by alice + one org private repo ──
    let alpha = create_repo(&base, &alice, "alpha", true, None).await;
    let beta = create_repo(&base, &alice, "beta", true, None).await;
    check(
        Client::new()
            .post(format!("{api}/orgs"))
            .bearer_auth(&alice)
            .json(&json!({"name": org, "display_name": "Projects Org"})),
        201,
    )
    .await;
    check(
        Client::new()
            .post(format!("{api}/orgs/{org}/members"))
            .bearer_auth(&alice)
            .json(&json!({"user_id": bob_id, "role": "member"})),
        201,
    )
    .await;
    let gamma = create_repo(&base, &alice, "gamma", true, Some(&org)).await;

    let alice_ref = alice_name.clone();
    let org_ref = org.clone();
    let alpha_path = format!("{alice_ref}/alpha");
    let beta_path = format!("{alice_ref}/beta");
    let gamma_path = format!("{org_ref}/gamma");

    // Same issue/PR number in every repository: #1 in each.
    let (alpha_issue_1, _) =
        create_issue(&base, &alice, &alice_name, "alpha", "Alpha issue one").await;
    let (beta_issue_1, _) =
        create_issue(&base, &alice, &alice_name, "beta", "Beta issue one").await;
    let (gamma_issue_1, _) = create_issue(&base, &alice, &org, "gamma", "Gamma issue one").await;
    let alpha_pr_1 = seed_pr(&db, alpha.id, alice_id, 1, "Alpha PR one").await;
    let beta_pr_1 = seed_pr(&db, beta.id, alice_id, 1, "Beta PR one").await;
    let gamma_pr_1 = seed_pr(&db, gamma.id, alice_id, 1, "Gamma PR one").await;

    // ── Create project and add six same-number items across three repos ──
    let project = create_project(&base, &alice, "Roadmap").await;
    let project_id = project["id"].as_i64().unwrap();
    assert_eq!(project["state"], "open");
    assert_eq!(project["version"], 1);
    assert_eq!(project["item_count"], 0);

    let alpha_issue_item = check(
        add_item(&base, &alice, project_id, &alpha_path, "issue", 1).await,
        201,
    )
    .await;
    assert_eq!(alpha_issue_item["source_repo_id"], alpha.id);
    assert_eq!(alpha_issue_item["object_type"], "issue");
    assert_eq!(alpha_issue_item["object_id"], alpha_issue_1);
    assert_eq!(alpha_issue_item["number"], 1);
    assert_eq!(alpha_issue_item["title"], "Alpha issue one");
    assert_eq!(alpha_issue_item["repo_owner"], alice_name);
    assert_eq!(alpha_issue_item["repo_name"], "alpha");
    assert_eq!(alpha_issue_item["status"], "todo");
    assert_eq!(alpha_issue_item["version"], 1);
    let alpha_issue_item_id = alpha_issue_item["id"].as_i64().unwrap();

    for (path, kind, number, repo_id, object_id) in [
        (&alpha_path, "pr", 1, alpha.id, alpha_pr_1),
        (&beta_path, "issue", 1, beta.id, beta_issue_1),
        (&beta_path, "pr", 1, beta.id, beta_pr_1),
        (&gamma_path, "issue", 1, gamma.id, gamma_issue_1),
        (&gamma_path, "pr", 1, gamma.id, gamma_pr_1),
    ] {
        let added = check(
            add_item(&base, &alice, project_id, path, kind, number).await,
            201,
        )
        .await;
        assert_eq!(added["source_repo_id"], repo_id);
        assert_eq!(added["object_id"], object_id);
        assert_eq!(added["number"], 1);
    }

    // Duplicate add is rejected by the stable association, not by number.
    let duplicate = check(
        add_item(&base, &alice, project_id, &alpha_path, "issue", 1).await,
        409,
    )
    .await;
    assert_eq!(duplicate["error"]["code"], "ITEM_ALREADY_EXISTS");
    // Same number in another repository is a different object and succeeds.
    let beta_existing = list_items(
        &base,
        &alice,
        project_id,
        format!("?repo={}", beta_path.replace('/', "%2F")).as_str(),
    )
    .await;
    assert_eq!(beta_existing["pagination"]["total"], 2);

    let view = get_project(&base, &alice, project_id).await;
    assert_eq!(view["item_count"], 6);
    assert_eq!(
        view["status_counts"],
        json!({"todo": 6, "in_progress": 0, "done": 0})
    );

    // ── Status flow with optimistic version checks ──
    let moved = check(
        Client::new()
            .patch(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&alice)
            .json(&json!({"status": "In Progress", "expected_version": 1})),
        200,
    )
    .await;
    assert_eq!(moved["status"], "in_progress");
    assert_eq!(moved["version"], 2);

    let stale = check(
        Client::new()
            .patch(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&alice)
            .json(&json!({"status": "done", "expected_version": 1})),
        409,
    )
    .await;
    assert_eq!(stale["error"]["code"], "VERSION_CONFLICT");
    assert_eq!(stale["error"]["details"]["current_version"], 2);

    // note edit + explicit null clear
    let noted = check(
        Client::new()
            .patch(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&alice)
            .json(&json!({"note": "waiting on review", "expected_version": 2})),
        200,
    )
    .await;
    assert_eq!(noted["note"], "waiting on review");
    assert_eq!(noted["version"], 3);
    let cleared = check(
        Client::new()
            .patch(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&alice)
            .json(&json!({"note": null, "expected_version": 3})),
        200,
    )
    .await;
    assert!(cleared["note"].is_null());
    assert_eq!(cleared["version"], 4);

    let completed = check(
        Client::new()
            .patch(format!(
                "{api}/projects/{project_id}/items/{}",
                list_items(&base, &alice, project_id, "?type=pr").await["data"][0]["id"]
                    .as_i64()
                    .unwrap()
            ))
            .bearer_auth(&alice)
            .json(&json!({"status": "done", "expected_version": 1})),
        200,
    )
    .await;
    assert_eq!(completed["status"], "done");

    let view = get_project(&base, &alice, project_id).await;
    assert_eq!(
        view["status_counts"],
        json!({"todo": 4, "in_progress": 1, "done": 1})
    );

    // ── Cross-page listing, filters and post-visibility statistics ──
    let page1 = list_items(&base, &alice, project_id, "?per_page=2&page=1").await;
    let page2 = list_items(&base, &alice, project_id, "?per_page=2&page=2").await;
    let page3 = list_items(&base, &alice, project_id, "?per_page=2&page=3").await;
    for page in [&page1, &page2, &page3] {
        assert_eq!(page["pagination"]["total"], 6);
        assert_eq!(page["pagination"]["total_pages"], 3);
        assert_eq!(page["pagination"]["per_page"], 2);
        assert_eq!(page["data"].as_array().unwrap().len(), 2);
        assert_eq!(page["item_count"], 6);
        assert_eq!(
            page["status_counts"],
            json!({"todo": 4, "in_progress": 1, "done": 1})
        );
    }
    let mut seen: Vec<i64> = [&page1, &page2, &page3]
        .iter()
        .flat_map(|page| page["data"].as_array().unwrap())
        .map(|item| item["id"].as_i64().unwrap())
        .collect();
    let seen_count = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 6, "pages must not overlap or skip items");
    assert_eq!(seen_count, 6);

    let issues_only = list_items(&base, &alice, project_id, "?type=issue").await;
    assert_eq!(issues_only["pagination"]["total"], 3);
    assert_eq!(
        issues_only["item_count"], 6,
        "stats are independent of filters"
    );
    let in_progress_only = list_items(&base, &alice, project_id, "?status=in_progress").await;
    assert_eq!(in_progress_only["pagination"]["total"], 1);
    assert_eq!(in_progress_only["data"][0]["id"], alpha_issue_item_id);
    let repo_only = list_items(
        &base,
        &alice,
        project_id,
        &format!("?repo={}", beta_path.replace('/', "%2F")),
    )
    .await;
    assert_eq!(repo_only["pagination"]["total"], 2);

    // ── Project edit with version + description clear ──
    let edited = check(
        Client::new()
            .patch(format!("{api}/projects/{project_id}"))
            .bearer_auth(&alice)
            .json(&json!({"name": "Roadmap 2027", "description": null, "expected_version": 1})),
        200,
    )
    .await;
    assert_eq!(edited["name"], "Roadmap 2027");
    assert!(edited["description"].is_null());
    assert_eq!(edited["version"], 2);
    let stale_project = check(
        Client::new()
            .patch(format!("{api}/projects/{project_id}"))
            .bearer_auth(&alice)
            .json(&json!({"name": "stale", "expected_version": 1})),
        409,
    )
    .await;
    assert_eq!(stale_project["error"]["code"], "VERSION_CONFLICT");
    assert_eq!(stale_project["error"]["details"]["current_version"], 2);

    // ── Permissions: bob cannot see or touch alice's project ──
    check(
        Client::new()
            .get(format!("{api}/projects/{project_id}"))
            .bearer_auth(&bob),
        403,
    )
    .await;
    let bob_projects = check(
        Client::new()
            .get(format!("{api}/projects"))
            .bearer_auth(&bob),
        200,
    )
    .await;
    assert!(bob_projects["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|project| project["id"] != project_id));
    check(
        Client::new()
            .get(format!("{api}/projects/{project_id}/items"))
            .bearer_auth(&bob),
        403,
    )
    .await;
    check(
        add_item(&base, &bob, project_id, &alpha_path, "issue", 1).await,
        403,
    )
    .await;
    check(
        Client::new()
            .get(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&bob),
        403,
    )
    .await;
    check(
        Client::new().get(format!("{api}/projects/{project_id}")),
        401,
    )
    .await;

    // ── Close / reopen: closed projects refuse every item write ──
    let closed = check(
        Client::new()
            .post(format!("{api}/projects/{project_id}/close"))
            .bearer_auth(&alice)
            .json(&json!({"expected_version": 2})),
        200,
    )
    .await;
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["version"], 3);
    let stale_close = check(
        Client::new()
            .post(format!("{api}/projects/{project_id}/close"))
            .bearer_auth(&alice)
            .json(&json!({"expected_version": 2})),
        409,
    )
    .await;
    assert_eq!(stale_close["error"]["code"], "VERSION_CONFLICT");
    let (beta_issue_2, _) =
        create_issue(&base, &alice, &alice_name, "beta", "Beta issue two").await;
    assert!(beta_issue_2 > 0);
    let blocked_add = check(
        add_item(&base, &alice, project_id, &beta_path, "issue", 2).await,
        409,
    )
    .await;
    assert_eq!(blocked_add["error"]["code"], "PROJECT_CLOSED");
    let blocked_edit = check(
        Client::new()
            .patch(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&alice)
            .json(&json!({"status": "done", "expected_version": 4})),
        409,
    )
    .await;
    assert_eq!(blocked_edit["error"]["code"], "PROJECT_CLOSED");
    let blocked_remove = check(
        Client::new()
            .delete(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}?expected_version=4"
            ))
            .bearer_auth(&alice),
        409,
    )
    .await;
    assert_eq!(blocked_remove["error"]["code"], "PROJECT_CLOSED");
    let closed_only = check(
        Client::new()
            .get(format!("{api}/projects?state=closed"))
            .bearer_auth(&alice),
        200,
    )
    .await;
    assert!(closed_only["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|project| project["id"] == project_id));
    let open_only = check(
        Client::new()
            .get(format!("{api}/projects?state=open"))
            .bearer_auth(&alice),
        200,
    )
    .await;
    assert!(open_only["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|project| project["id"] != project_id));

    let reopened = check(
        Client::new()
            .post(format!("{api}/projects/{project_id}/reopen"))
            .bearer_auth(&alice)
            .json(&json!({"expected_version": 3})),
        200,
    )
    .await;
    assert_eq!(reopened["state"], "open");
    assert_eq!(reopened["version"], 4);
    let added_after_reopen = check(
        add_item(&base, &alice, project_id, &beta_path, "issue", 2).await,
        201,
    )
    .await;
    assert_eq!(added_after_reopen["title"], "Beta issue two");
    let removed = check(
        Client::new()
            .delete(format!(
                "{api}/projects/{project_id}/items/{}?expected_version=1",
                added_after_reopen["id"].as_i64().unwrap()
            ))
            .bearer_auth(&alice),
        204,
    )
    .await;
    assert!(removed.is_null());
    check(
        Client::new()
            .get(format!(
                "{api}/projects/{project_id}/items/{}",
                added_after_reopen["id"].as_i64().unwrap()
            ))
            .bearer_auth(&alice),
        404,
    )
    .await;

    // ── Org membership revocation hides a source object and its counts ──
    let bob_project = create_project(&base, &bob, "Bob plan").await;
    let bob_project_id = bob_project["id"].as_i64().unwrap();
    let bob_gamma_item = check(
        add_item(&base, &bob, bob_project_id, &gamma_path, "issue", 1).await,
        201,
    )
    .await;
    let bob_gamma_item_id = bob_gamma_item["id"].as_i64().unwrap();
    let bob_view = get_project(&base, &bob, bob_project_id).await;
    assert_eq!(bob_view["item_count"], 1);
    assert_eq!(
        bob_view["status_counts"],
        json!({"todo": 1, "in_progress": 0, "done": 0})
    );

    check(
        Client::new()
            .delete(format!("{api}/orgs/{org}/members/{bob_id}"))
            .bearer_auth(&alice),
        200,
    )
    .await;
    let bob_view = get_project(&base, &bob, bob_project_id).await;
    assert_eq!(
        bob_view["item_count"], 0,
        "revoked source must drop out of totals"
    );
    assert_eq!(
        bob_view["status_counts"],
        json!({"todo": 0, "in_progress": 0, "done": 0})
    );
    let bob_items = list_items(&base, &bob, bob_project_id, "").await;
    assert_eq!(bob_items["pagination"]["total"], 0);
    assert!(bob_items["data"].as_array().unwrap().is_empty());
    assert_eq!(bob_items["item_count"], 0);
    let bob_filtered = list_items(
        &base,
        &bob,
        bob_project_id,
        "?archived=false&object_state=open",
    )
    .await;
    assert_eq!(bob_filtered["pagination"]["total"], 0);
    assert_eq!(bob_filtered["item_count"], 0);
    check(
        Client::new()
            .get(format!(
                "{api}/projects/{bob_project_id}/items/{bob_gamma_item_id}"
            ))
            .bearer_auth(&bob),
        404,
    )
    .await;
    check(
        Client::new()
            .patch(format!(
                "{api}/projects/{bob_project_id}/items/{bob_gamma_item_id}"
            ))
            .bearer_auth(&bob)
            .json(&json!({"status": "done", "expected_version": 1})),
        404,
    )
    .await;
    check(
        Client::new()
            .delete(format!(
                "{api}/projects/{bob_project_id}/items/{bob_gamma_item_id}?expected_version=1"
            ))
            .bearer_auth(&bob),
        404,
    )
    .await;
    check(
        add_item(&base, &bob, bob_project_id, &gamma_path, "issue", 1).await,
        403,
    )
    .await;
    // The hidden project's list must not leak the title either.
    let bob_projects = check(
        Client::new()
            .get(format!("{api}/projects"))
            .bearer_auth(&bob),
        200,
    )
    .await;
    let bob_row = bob_projects["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|project| project["id"] == bob_project_id)
        .unwrap();
    assert_eq!(bob_row["item_count"], 0);

    // ── Collaborator grant, repository rename, then collaborator revocation ──
    check(
        Client::new()
            .post(format!("{api}/repos/{alice_name}/alpha/collaborators"))
            .bearer_auth(&alice)
            .json(&json!({"user_id": bob_id, "permission": "read"})),
        201,
    )
    .await;
    let (alpha_issue_2, _) =
        create_issue(&base, &alice, &alice_name, "alpha", "Alpha issue two").await;
    let bob_alpha_item = check(
        add_item(&base, &bob, bob_project_id, &alpha_path, "issue", 2).await,
        201,
    )
    .await;
    let bob_alpha_item_id = bob_alpha_item["id"].as_i64().unwrap();
    assert_eq!(bob_alpha_item["object_id"], alpha_issue_2);
    let bob_view = get_project(&base, &bob, bob_project_id).await;
    assert_eq!(bob_view["item_count"], 1);

    let repo_view = check(
        Client::new()
            .get(format!("{api}/repos/{alice_name}/alpha"))
            .bearer_auth(&alice),
        200,
    )
    .await;
    let settings_version = repo_view["settings_version"].as_str().unwrap().to_string();
    check(
        Client::new()
            .post(format!("{api}/repos/{alice_name}/alpha/rename"))
            .bearer_auth(&alice)
            .json(&json!({"new_name": "alpha-renamed", "expected_version": settings_version})),
        200,
    )
    .await;
    let renamed_path = format!("{alice_name}/alpha-renamed");

    // Association is unchanged; only the reported current path moves.
    let bob_view = get_project(&base, &bob, bob_project_id).await;
    assert_eq!(
        bob_view["item_count"], 1,
        "rename keeps visibility and counts"
    );
    let renamed = list_items(&base, &bob, bob_project_id, "").await;
    assert_eq!(renamed["data"][0]["id"], bob_alpha_item_id);
    assert_eq!(renamed["data"][0]["repo_name"], "alpha-renamed");
    assert_eq!(renamed["data"][0]["repo_owner"], alice_name);
    assert_eq!(renamed["data"][0]["source_repo_id"], alpha.id);
    assert_eq!(renamed["data"][0]["object_id"], alpha_issue_2);
    // Alice's project also reports the new path for its alpha-renamed item.
    let alice_views = list_items(&base, &alice, project_id, "").await;
    let alpha_issue_row = alice_views["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == alpha_issue_item_id)
        .unwrap();
    assert_eq!(alpha_issue_row["repo_name"], "alpha-renamed");
    assert_eq!(alpha_issue_row["source_repo_id"], alpha.id);

    check(
        Client::new()
            .delete(format!(
                "{api}/repos/{alice_name}/alpha-renamed/collaborators/{bob_id}"
            ))
            .bearer_auth(&alice),
        204,
    )
    .await;
    let bob_view = get_project(&base, &bob, bob_project_id).await;
    assert_eq!(
        bob_view["item_count"], 0,
        "collaborator removal hides the item"
    );
    check(
        Client::new()
            .get(format!(
                "{api}/projects/{bob_project_id}/items/{bob_alpha_item_id}"
            ))
            .bearer_auth(&bob),
        404,
    )
    .await;
    let bob_items = list_items(&base, &bob, bob_project_id, "").await;
    assert_eq!(bob_items["pagination"]["total"], 0);

    // ── Repository transfer to the organization keeps the association ──
    check(
        Client::new()
            .post(format!("{api}/repos/{alice_name}/beta/transfer"))
            .bearer_auth(&alice)
            .json(&json!({"new_owner": org})),
        200,
    )
    .await;
    let beta_issue_row = list_items(
        &base,
        &alice,
        project_id,
        &format!(
            "?type=issue&repo={}",
            format!("{org}/beta").replace('/', "%2F")
        ),
    )
    .await;
    assert_eq!(beta_issue_row["pagination"]["total"], 1);
    let beta_row = &beta_issue_row["data"][0];
    assert_eq!(beta_row["repo_owner"], org);
    assert_eq!(beta_row["repo_name"], "beta");
    assert_eq!(beta_row["source_repo_id"], beta.id);
    assert_eq!(beta_row["object_id"], beta_issue_1);
    let alice_view = get_project(&base, &alice, project_id).await;
    assert_eq!(
        alice_view["item_count"], 6,
        "transfer does not drop or duplicate items"
    );

    // ── Repository delete + same-path reuse: old items stay hidden ──
    check(
        Client::new()
            .delete(format!("{api}/repos/{alice_name}/alpha-renamed"))
            .bearer_auth(&alice),
        200,
    )
    .await;
    let alice_view = get_project(&base, &alice, project_id).await;
    assert_eq!(
        alice_view["item_count"], 4,
        "deleted source items are hidden from totals"
    );
    assert_eq!(
        alice_view["status_counts"],
        json!({"todo": 3, "in_progress": 0, "done": 1})
    );
    check(
        Client::new()
            .get(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&alice),
        404,
    )
    .await;
    let after_delete = list_items(&base, &alice, project_id, "").await;
    assert!(after_delete["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["title"] != "Alpha issue one"
            && item["title"] != "Alpha PR one"
            && item["repo_name"] != "alpha-renamed"));

    let recreated = create_repo(&base, &alice, "alpha-renamed", true, None).await;
    assert_ne!(
        recreated.id, alpha.id,
        "recreating a path allocates a new repository id"
    );
    let (recreated_issue, _) =
        create_issue(&base, &alice, &alice_name, "alpha-renamed", "Fresh issue").await;
    let alice_view = get_project(&base, &alice, project_id).await;
    assert_eq!(
        alice_view["item_count"], 4,
        "old items stay hidden after path reuse"
    );
    check(
        Client::new()
            .post(format!("{api}/projects/{project_id}/items"))
            .bearer_auth(&alice)
            .json(&json!({"repo": renamed_path, "type": "issue", "number": 1})),
        201,
    )
    .await;
    let alice_view = get_project(&base, &alice, project_id).await;
    assert_eq!(alice_view["item_count"], 5);
    let after_reuse = list_items(&base, &alice, project_id, "").await;
    let fresh = after_reuse["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["title"] == "Fresh issue")
        .expect("new repo item is visible");
    assert_eq!(fresh["source_repo_id"], recreated.id);
    assert_eq!(fresh["object_id"], recreated_issue);
    assert!(after_reuse["data"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["title"] != "Alpha issue two"));

    // ── Repository-limited PAT: per-item filtering and writes ──
    let limited_pat = check(
        Client::new()
            .post(format!("{api}/users/tokens"))
            .bearer_auth(&alice)
            .json(&json!({
                "name": "projects-limited",
                "scopes": "repo:write",
                "repos": [renamed_path],
            })),
        201,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let limited_projects = check(
        Client::new()
            .get(format!("{api}/projects"))
            .bearer_auth(&limited_pat),
        200,
    )
    .await;
    assert_eq!(
        limited_projects["data"][0]["item_count"], 1,
        "limited PAT sees only items of its listed repository"
    );
    assert_eq!(
        limited_projects["data"][0]["status_counts"],
        json!({"todo": 1, "in_progress": 0, "done": 0})
    );
    let limited_items = check(
        Client::new()
            .get(format!("{api}/projects/{project_id}/items?per_page=100"))
            .bearer_auth(&limited_pat),
        200,
    )
    .await;
    assert_eq!(limited_items["pagination"]["total"], 1);
    assert_eq!(limited_items["item_count"], 1);
    assert_eq!(limited_items["data"][0]["title"], "Fresh issue");
    let limited_filtered = check(
        Client::new()
            .get(format!(
                "{api}/projects/{project_id}/items?archived=false&object_state=open&per_page=100"
            ))
            .bearer_auth(&limited_pat),
        200,
    )
    .await;
    assert_eq!(limited_filtered["pagination"]["total"], 1);
    assert_eq!(limited_filtered["item_count"], 1);
    assert_eq!(limited_filtered["data"][0]["title"], "Fresh issue");
    // Items from other repositories are 404 to the limited token...
    check(
        Client::new()
            .get(format!(
                "{api}/projects/{project_id}/items/{alpha_issue_item_id}"
            ))
            .bearer_auth(&limited_pat),
        404,
    )
    .await;
    let beta_item = alice_views["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["repo_name"] == "beta" && item["object_type"] == "issue")
        .unwrap();
    check(
        Client::new()
            .get(format!(
                "{api}/projects/{project_id}/items/{}",
                beta_item["id"].as_i64().unwrap()
            ))
            .bearer_auth(&limited_pat),
        404,
    )
    .await;
    // ...and adding an unlisted repository is refused.
    check(
        add_item(
            &base,
            &limited_pat,
            project_id,
            &format!("{org}/beta"),
            "issue",
            1,
        )
        .await,
        403,
    )
    .await;

    // A read-only token can read projects but cannot write items.
    let read_pat = check(
        Client::new()
            .post(format!("{api}/users/tokens"))
            .bearer_auth(&alice)
            .json(&json!({
                "name": "projects-read",
                "scopes": "repo:read",
                "repos": [renamed_path],
            })),
        201,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    check(
        Client::new()
            .get(format!("{api}/projects/{project_id}"))
            .bearer_auth(&read_pat),
        200,
    )
    .await;
    check(
        add_item(&base, &read_pat, project_id, &renamed_path, "issue", 1).await,
        403,
    )
    .await;

    // A token limited to the old path no longer matches after the rename.
    let old_path_pat = check(
        Client::new()
            .post(format!("{api}/users/tokens"))
            .bearer_auth(&alice)
            .json(&json!({
                "name": "projects-old-path",
                "scopes": "repo:write",
                "repos": [alpha_path],
            })),
        201,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_string();
    let old_path_items = check(
        Client::new()
            .get(format!("{api}/projects/{project_id}/items"))
            .bearer_auth(&old_path_pat),
        200,
    )
    .await;
    assert_eq!(old_path_items["pagination"]["total"], 0);
    assert_eq!(old_path_items["item_count"], 0);

    // ── Existing repository boards keep working unchanged ──
    let board = check(
        Client::new()
            .post(format!("{api}/repos/{alice_name}/alpha-renamed/boards"))
            .bearer_auth(&alice)
            .json(&json!({"name": "Legacy board"})),
        201,
    )
    .await;
    assert_eq!(board["repo_id"], recreated.id);
    let boards = check(
        Client::new()
            .get(format!("{api}/repos/{alice_name}/alpha-renamed/boards"))
            .bearer_auth(&alice),
        200,
    )
    .await;
    assert!(boards
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["id"] == board["id"]));
    let board_view = check(
        Client::new()
            .get(format!(
                "{api}/repos/{alice_name}/alpha-renamed/boards/{}",
                board["id"].as_i64().unwrap()
            ))
            .bearer_auth(&alice),
        200,
    )
    .await;
    assert_eq!(board_view["columns"].as_array().unwrap().len(), 3);
    assert!(board_view["columns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|column| column["column"]["name"] == "In Progress"));
    // The legacy `ifg project` target is still the repository board route.
    let card = check(
        Client::new()
            .post(format!(
                "{api}/repos/{alice_name}/alpha-renamed/boards/{}/columns/{}/cards",
                board["id"].as_i64().unwrap(),
                board_view["columns"][0]["column"]["id"].as_i64().unwrap()
            ))
            .bearer_auth(&alice)
            .json(&json!({"note": "legacy card"})),
        201,
    )
    .await;
    assert_eq!(card["note"], "legacy card");
    assert_eq!(card["issue_id"], Value::Null);

    // Clean up the board's card via the legacy route.
    check(
        Client::new()
            .delete(format!(
                "{api}/repos/{alice_name}/alpha-renamed/boards/{}/cards/{}",
                board["id"].as_i64().unwrap(),
                card["id"].as_i64().unwrap()
            ))
            .bearer_auth(&alice),
        204,
    )
    .await;
    check(
        Client::new()
            .delete(format!(
                "{api}/repos/{alice_name}/alpha-renamed/boards/{}",
                board["id"].as_i64().unwrap()
            ))
            .bearer_auth(&alice),
        204,
    )
    .await;

    // Sanity: the database handles stay valid and the item rows are intact
    // (hidden, not deleted) for the deleted repository.
    let hidden_alpha_items = rg_db::entities::project_item::Entity::find()
        .filter(rg_db::entities::project_item::Column::SourceRepoId.eq(alpha.id))
        .filter(rg_db::entities::project_item::Column::ProjectId.eq(project_id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(
        hidden_alpha_items.len(),
        2,
        "visibility hides rows without deleting them"
    );
}

#[tokio::test]
async fn concurrent_duplicate_add_is_settled_by_the_unique_index() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let id = tag();
    let name = format!("pc-{id}");
    let (token, _) = register_full(&base, &name, &format!("{name}@example.test")).await;
    let api = format!("{base}/api/v1");
    let _repo = create_repo(&base, &token, "race", true, None).await;
    create_issue(&base, &token, &name, "race", "Race issue").await;
    let project = create_project(&base, &token, "Race project").await;
    let project_id = project["id"].as_i64().unwrap();
    let path = format!("{name}/race");

    let client_a = Client::new();
    let client_b = Client::new();
    let body_a = json!({"repo": path, "type": "issue", "number": 1});
    let body_b = body_a.clone();
    let url = format!("{api}/projects/{project_id}/items");
    let (a, b) = tokio::join!(
        client_a.post(&url).bearer_auth(&token).json(&body_a).send(),
        client_b.post(&url).bearer_auth(&token).json(&body_b).send(),
    );
    let a = a.unwrap();
    let b = b.unwrap();
    let sa = a.status().as_u16();
    let sb = b.status().as_u16();
    let ta = a.text().await.unwrap();
    let tb = b.text().await.unwrap();
    let mut statuses = [sa, sb];
    statuses.sort_unstable();
    assert_eq!(
        statuses,
        [201, 409],
        "exactly one insert wins: a={sa} {ta}, b={sb} {tb}"
    );
    let loser = if sa == 409 { ta } else { tb };
    let loser: Value = serde_json::from_str(&loser).unwrap();
    assert_eq!(loser["error"]["code"], "ITEM_ALREADY_EXISTS");

    let items = list_items(&base, &token, project_id, "").await;
    assert_eq!(items["pagination"]["total"], 1);
    assert_eq!(
        items["status_counts"],
        json!({"todo": 1, "in_progress": 0, "done": 0})
    );

    // And a normal retry after the race reports the same stable conflict.
    let retry = check(
        add_item(&base, &token, project_id, &path, "issue", 1).await,
        409,
    )
    .await;
    assert_eq!(retry["error"]["code"], "ITEM_ALREADY_EXISTS");
    let _ = StatusCode::CONFLICT;
}

#[tokio::test]
async fn transfer_preserves_logical_project_items_and_reserves_every_hop() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let name = format!("mov-{}", tag());
    let (token, uid) = register_full(&base, &name, &format!("{name}@example.test")).await;
    let a = create_repo(&base, &token, "src", false, None).await;
    let b = create_repo(&base, &token, "dest", true, None).await;
    let api = format!("{base}/api/v1");
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let issues = |repo: &str, n: i64| format!("{api}/repos/{name}/{repo}/issues/{n}");
    let transfer = |from: &str, n: i64, to: &str| {
        client
            .post(format!("{}/transfer", issues(from, n)))
            .bearer_auth(&token)
            .json(&json!({"new_owner":name,"repo_name":to}))
    };
    let (id, _) = create_issue(&base, &token, &name, "src", "follow").await;
    create_issue(&base, &token, &name, "dest", "other").await;
    seed_pr(&db, a.id, uid, 1, "stay").await;
    let project = create_project(&base, &token, "moves").await["id"]
        .as_i64()
        .unwrap();
    let purl = format!("{api}/projects/{project}");
    let item=check(client.post(format!("{purl}/items")).bearer_auth(&token).json(&json!({
        "repo":format!("{name}/src"),"type":"issue","number":1,"note":"important","status":"in_progress"
    })),201).await;
    let iurl = format!("{purl}/items/{}", item["id"]);
    check(
        client
            .patch(&iurl)
            .bearer_auth(&token)
            .json(&json!({"archived":true,"expected_version":1})),
        200,
    )
    .await;
    let pr = check(
        add_item(&base, &token, project, &format!("{name}/src"), "pr", 1).await,
        201,
    )
    .await;
    let limited = check(
        client
            .post(format!("{api}/users/tokens"))
            .bearer_auth(&token)
            .json(&json!({
                "name":"source only","scopes":"repo:write","repos":[format!("{name}/src")]
            })),
        201,
    )
    .await;
    let limited = limited["token"].as_str().unwrap();
    check(
        client
            .post(format!("{}/transfer", issues("src", 1)))
            .bearer_auth(limited)
            .json(&json!({"new_owner":name,"repo_name":"dest"})),
        403,
    )
    .await;
    let closed = check(
        client
            .post(format!("{purl}/close"))
            .bearer_auth(&token)
            .json(&json!({"expected_version":1})),
        200,
    )
    .await;
    let moved = check(transfer("src", 1, "dest"), 200).await;
    assert_eq!(moved["number"], 2);
    assert_eq!(moved["id"], id);
    let (_, fresh) = create_issue(&base, &token, &name, "src", "new issue").await;
    assert_eq!(fresh, 2, "source URL must stay reserved");
    let old = issues("src", 1);
    for request in [client.get(&old), client.get(&old).bearer_auth(limited)] {
        let hidden = request.send().await.unwrap();
        assert_eq!(hidden.status(), 404);
        assert!(!hidden.headers().contains_key("location"));
    }
    let get_old = || client.get(&old).bearer_auth(&token);
    let redirect = get_old().send().await.unwrap();
    assert_eq!(redirect.status(), 308);
    assert_eq!(
        redirect.headers()["location"],
        format!("/api/v1/repos/{name}/dest/issues/2")
    );
    assert_eq!(redirect.headers()["cache-control"], "private, no-store");
    let list = list_items(&base, limited, project, "").await;
    assert_eq!(list["item_count"], 1);
    assert_eq!(list["data"][0]["id"], pr["id"]);
    let current = check(client.get(&iurl).bearer_auth(&token), 200).await;
    let identity = rg_db::ops::project_ops::find_item_by_identity(&db, project, "issue", id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identity.id, item["id"].as_i64().unwrap());
    assert_eq!(current["source_repo_id"], b.id);
    assert_eq!(current["object_id"], id);
    assert_eq!(current["status"], "in_progress");
    assert_eq!(current["note"], "important");
    assert_eq!(current["archived"], true);
    assert_eq!(current["version"], 3);
    check(
        client
            .post(format!("{purl}/reopen"))
            .bearer_auth(&token)
            .json(&json!({"expected_version":closed["version"]})),
        200,
    )
    .await;
    check(
        add_item(&base, &token, project, &format!("{name}/dest"), "issue", 2).await,
        409,
    )
    .await;
    let change = |v| {
        client
            .patch(&iurl)
            .bearer_auth(&token)
            .json(&json!({"expected_version":v,"note":"updated","status":"done"}))
    };
    check(change(1), 409).await;
    check(change(3), 200).await;
    let returned = check(transfer("dest", 2, "src"), 200).await;
    assert_eq!(returned["number"], 3);
    for (r, n) in [("src", 1), ("dest", 2)] {
        let resp = client
            .get(issues(r, n))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 308);
        assert_eq!(
            resp.headers()["location"],
            format!("/api/v1/repos/{name}/src/issues/3")
        );
    }
    let after = check(client.get(&iurl).bearer_auth(&token), 200).await;
    let identity = rg_db::ops::project_ops::find_item_by_identity(&db, project, "issue", id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identity.id, item["id"].as_i64().unwrap());
    assert_eq!(after["version"], 5);
    assert_eq!(after["archived"], true);
    assert_eq!(after["note"], "updated");
    assert_eq!(after["status"], "done");
    assert_eq!(after["source_repo_id"], a.id);
    assert_eq!(get_project(&base, &token, project).await["item_count"], 2);
    assert_eq!(
        create_issue(&base, &token, &name, "dest", "after return")
            .await
            .1,
        3
    );
    // A stale PATCH must neither close the moved issue nor hit a new one.
    check(
        client
            .patch(old)
            .bearer_auth(&token)
            .json(&json!({"state":"closed"})),
        404,
    )
    .await;
    for number in [2, 3] {
        assert_eq!(
            check(client.get(issues("src", number)).bearer_auth(&token), 200).await["state"],
            "open"
        );
    }
}

#[tokio::test]
async fn concurrent_create_and_opposite_transfers_share_one_number_allocator() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let name = format!("mx-{}", tag());
    let (token, _) = register_full(&base, &name, &format!("{name}@example.test")).await;
    for repo in ["one", "two"] {
        create_repo(&base, &token, repo, true, None).await;
        create_issue(&base, &token, &name, repo, "moving").await;
    }
    let client = Client::new();
    let move_one = |a: &str, b: &str| {
        client
            .post(format!("{base}/api/v1/repos/{name}/{a}/issues/1/transfer"))
            .bearer_auth(&token)
            .json(&json!({"new_owner":name,"repo_name":b}))
    };
    let (ab, ba, c, d) = tokio::join!(
        check(move_one("one", "two"), 200),
        check(move_one("two", "one"), 200),
        create_issue(&base, &token, &name, "one", "new"),
        create_issue(&base, &token, &name, "two", "new")
    );
    for mut pair in [
        [ab["number"].as_i64().unwrap(), d.1],
        [ba["number"].as_i64().unwrap(), c.1],
    ] {
        pair.sort();
        assert_eq!(pair, [2, 3]);
    }
}

#[tokio::test]
async fn ambiguous_legacy_number_cannot_select_or_mutate_an_issue() {
    use rg_db::entities::issue_number_claim as claim;
    use rg_db::sea_orm::sea_query::Expr;
    let (base, db) = spawn_test_app_on_env_db().await;
    let name = format!("amb-{}", tag());
    let (token, _) = register_full(&base, &name, &format!("{name}@example.test")).await;
    let repo = create_repo(&base, &token, "src", true, None).await;
    create_repo(&base, &token, "dst", true, None).await;
    let (id, number) = create_issue(&base, &token, &name, "src", "untouched").await;
    claim::Entity::update_many()
        .filter(claim::Column::RepoId.eq(repo.id))
        .filter(claim::Column::Number.eq(number))
        .col_expr(claim::Column::IssueId, Expr::value(Option::<i64>::None))
        .exec(&db)
        .await
        .unwrap();
    let url = format!("{base}/api/v1/repos/{name}/src/issues/{number}");
    let client = Client::new();
    for req in [
        client.get(&url),
        client.patch(&url).json(&json!({"state":"closed"})),
        client
            .post(format!("{url}/transfer"))
            .json(&json!({"new_owner":name,"repo_name":"dst"})),
    ] {
        let error = check(req.bearer_auth(&token), 409).await;
        assert_eq!(error["error"]["code"], "ISSUE_NUMBER_AMBIGUOUS");
    }
    let project_id = create_project(&base, &token, "ambiguous item").await["id"]
        .as_i64()
        .unwrap();
    let request = Client::new().post(format!("{base}/api/v1/projects/{project_id}/items")).bearer_auth(&token).json(&json!({"repo":format!("{name}/src"),"type":"issue","number":number,"expected_object_id":id}));
    let error = check(request, 409).await;
    assert_eq!(error["error"]["code"], "ISSUE_NUMBER_AMBIGUOUS");
    assert_eq!(
        list_items(&base, &token, project_id, "").await["pagination"]["total"],
        0
    );
    let issue = rg_db::ops::issue_ops::find_by_id(&db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(issue.repo_id, repo.id);
    assert_eq!(issue.state, "open");
    assert_eq!(
        create_issue(&base, &token, &name, "src", "after").await.1,
        number + 1
    );
}

#[tokio::test]
async fn item_archive_preserves_identity_and_obeys_version_and_project_state() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let name = format!("ar-{}", tag());
    let (token, _) = register_full(&base, &name, &format!("{name}@example.test")).await;
    create_repo(&base, &token, "source", true, None).await;
    create_issue(&base, &token, &name, "source", "Archived work").await;
    let project = create_project(&base, &token, "archive test").await;
    let project_id = project["id"].as_i64().unwrap();
    let item = check(
        add_item(
            &base,
            &token,
            project_id,
            &format!("{name}/source"),
            "issue",
            1,
        )
        .await,
        201,
    )
    .await;
    assert_eq!(item["archived"], false);
    let item_id = item["id"].as_i64().unwrap();
    let url = format!("{base}/api/v1/projects/{project_id}/items/{item_id}");
    let archived = check(
        Client::new()
            .patch(&url)
            .bearer_auth(&token)
            .json(&json!({"archived":true,"expected_version":1})),
        200,
    )
    .await;
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["id"], item["id"]);
    assert_eq!(archived["object_id"], item["object_id"]);
    assert_eq!(archived["version"], 2);
    check(
        Client::new()
            .patch(&url)
            .bearer_auth(&token)
            .json(&json!({"archived":false,"expected_version":1})),
        409,
    )
    .await;
    let restored = check(
        Client::new()
            .patch(&url)
            .bearer_auth(&token)
            .json(&json!({"archived":false,"expected_version":2})),
        200,
    )
    .await;
    assert_eq!(restored["archived"], false);
    assert_eq!(restored["version"], 3);
    let first = Client::new()
        .patch(&url)
        .bearer_auth(&token)
        .json(&json!({"archived":true,"expected_version":3}));
    let second = Client::new()
        .patch(&url)
        .bearer_auth(&token)
        .json(&json!({"archived":true,"expected_version":3}));
    let (first, second) = tokio::join!(first.send(), second.send());
    let mut statuses = vec![
        first.unwrap().status().as_u16(),
        second.unwrap().status().as_u16(),
    ];
    statuses.sort_unstable();
    assert_eq!(statuses, vec![200, 409]);
    check(
        Client::new()
            .post(format!("{base}/api/v1/projects/{project_id}/close"))
            .bearer_auth(&token)
            .json(&json!({"expected_version":1})),
        200,
    )
    .await;
    check(
        Client::new()
            .patch(&url)
            .bearer_auth(&token)
            .json(&json!({"archived":true,"expected_version":4})),
        409,
    )
    .await;
}

#[tokio::test]
async fn item_filters_apply_before_pagination_and_counts() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let name = format!("fl-{}", tag());
    let (token, _) = register_full(&base, &name, &format!("{name}@example.test")).await;
    create_repo(&base, &token, "source", true, None).await;
    let root = format!("{base}/api/v1/repos/{name}/source");
    check(
        Client::new()
            .post(format!("{root}/labels"))
            .bearer_auth(&token)
            .json(&json!({"name":"bug","color":"#3874de"})),
        201,
    )
    .await;
    for title in ["matching one", "matching two", "unmatched"] {
        let wanted = title.starts_with("matching");
        let issue = check(Client::new().post(format!("{root}/issues")).bearer_auth(&token).json(&json!({"title":title,"labels":if wanted {vec!["bug"]} else {vec![]},"assignees":if wanted {vec![name.as_str()]} else {vec![]}})), 201).await;
        if wanted {
            check(
                Client::new()
                    .patch(format!("{root}/issues/{}", issue["number"]))
                    .bearer_auth(&token)
                    .json(&json!({"state":"closed"})),
                200,
            )
            .await;
        }
    }
    let project_id = create_project(&base, &token, "filter test").await["id"]
        .as_i64()
        .unwrap();
    for number in 1..=3 {
        check(
            add_item(
                &base,
                &token,
                project_id,
                &format!("{name}/source"),
                "issue",
                number,
            )
            .await,
            201,
        )
        .await;
    }
    let page = list_items(
        &base,
        &token,
        project_id,
        "?assignee=%40me&label=bug&object_state=closed&archived=false&per_page=1&page=2",
    )
    .await;
    assert_eq!(page["pagination"]["total"], 2);
    assert_eq!(page["data"].as_array().unwrap().len(), 1);
    assert_eq!(page["item_count"], 2);
    assert_eq!(page["status_counts"]["todo"], 2);
}

#[tokio::test]
async fn item_add_rejects_stale_object_identity_before_write() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let name = format!("st-{}", tag());
    let (token, _) = register_full(&base, &name, &format!("{name}@example.test")).await;
    create_repo(&base, &token, "source", true, None).await;
    let (issue_id, _) = create_issue(&base, &token, &name, "source", "Stable identity").await;
    let p = create_project(&base, &token, "stable").await;
    assert_eq!(p["supports_stable_item_write"], true);
    let project_id = p["id"].as_i64().unwrap();
    let url = format!("{base}/api/v1/projects/{project_id}/items");
    let body = json!({"repo":format!("{name}/source"),"type":"issue","number":1,"expected_object_id":issue_id + 1});
    check(
        Client::new().post(&url).bearer_auth(&token).json(&body),
        409,
    )
    .await;
    assert_eq!(
        list_items(&base, &token, project_id, "").await["pagination"]["total"],
        0
    );
    let mut body = body;
    body["expected_object_id"] = json!(issue_id);
    let item = check(
        Client::new().post(&url).bearer_auth(&token).json(&body),
        201,
    )
    .await;
    assert_eq!(item["object_id"], issue_id);
}
