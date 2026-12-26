//! P1 C: pull request search and review-filter semantics.

mod common;

use chrono::Utc;
use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, RequestBuilder, StatusCode};
use rg_db::entities::{pr_review, pr_reviewer_request, pull_request, review_comment};
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};
use serde_json::{json, Value as JsonValue};

fn suffix(tag: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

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

async fn create_org_repo(
    base: &str,
    token: &str,
    owner: &str,
    name: &str,
    org: Option<&str>,
    private: bool,
) -> i64 {
    let mut body = json!({"name": name, "is_private": private});
    if let Some(org) = org {
        body["org"] = json!(org);
    }
    let _ = owner;
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(token)
            .json(&body),
        StatusCode::CREATED,
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

async fn create_milestone(base: &str, token: &str, owner: &str, repo: &str, title: &str) -> i64 {
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/repos/{owner}/{repo}/milestones"))
            .bearer_auth(token)
            .json(&json!({"title": title})),
        StatusCode::CREATED,
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

async fn search(base: &str, token: Option<&str>, query: &str) -> JsonValue {
    let mut request = Client::new().get(format!("{base}/api/v1/search?{query}"));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    json_response(request, StatusCode::OK).await
}

#[allow(clippy::too_many_arguments)]
async fn insert_pr(
    db: &DatabaseConnection,
    repo_id: i64,
    number: i64,
    title: &str,
    body: Option<&str>,
    author_id: i64,
    milestone_id: Option<i64>,
    labels: Option<&str>,
) -> i64 {
    let now = Utc::now();
    let inserted = pull_request::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(repo_id),
        number: Set(number),
        title: Set(title.to_string()),
        body: Set(body.map(str::to_string)),
        state: Set("open".to_string()),
        is_draft: Set(false),
        auto_merge_enabled: Set(false),
        auto_merge_strategy: Set(None),
        auto_merge_enabled_by_id: Set(None),
        auto_merge_enabled_at: Set(None),
        auto_merge_expected_head_sha: Set(None),
        author_id: Set(author_id),
        reviewer_id: Set(None),
        head_branch: Set(format!("topic-{number}")),
        base_branch: Set("main".to_string()),
        head_sha: Set(Some(format!("sha-{number}"))),
        merge_strategy: Set(None),
        merge_commit_sha: Set(None),
        head_repo_id: Set(None),
        milestone_id: Set(milestone_id),
        labels: Set(labels.map(str::to_string)),
        created_at: Set(now),
        updated_at: Set(now),
        closed_at: Set(None),
        merged_at: Set(None),
    }
    .insert(db)
    .await
    .unwrap();
    inserted.id
}

#[tokio::test]
async fn search_pr_conditions_use_real_pr_data() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("prs");
    let owner = format!("prowner-{suffix}");
    let reviewer = format!("prreviewer-{suffix}");
    let (owner_token, owner_id) =
        register_full(&base, &owner, &format!("{owner}@example.com")).await;
    let (reviewer_token, reviewer_id) =
        register_full(&base, &reviewer, &format!("{reviewer}@example.com")).await;
    let repo_name = format!("prrepo-{suffix}");
    let repo_id = create_org_repo(&base, &owner_token, &owner, &repo_name, None, false).await;
    let milestone = create_milestone(&base, &owner_token, &owner, &repo_name, "m1").await;
    let archived_repo = format!("prarch-{suffix}");
    let archived_id =
        create_org_repo(&base, &owner_token, &owner, &archived_repo, None, false).await;
    json_response(
        Client::new()
            .post(format!(
                "{base}/api/v1/repos/{owner}/{archived_repo}/archive"
            ))
            .bearer_auth(&owner_token),
        StatusCode::OK,
    )
    .await;

    let pr_body_mention = insert_pr(
        &db,
        repo_id,
        1,
        "prone body mention",
        Some(&format!("assign @{reviewer} for this")),
        owner_id,
        Some(milestone),
        Some("[\"bug\"]"),
    )
    .await;
    // A PR assignee need not have reviewed, commented on, or authored it.
    let assignee = format!("assigned-{suffix}");
    let (assignee_token, _) =
        register_full(&base, &assignee, &format!("{assignee}@example.test")).await;
    let update = Client::new()
        .post(format!(
            "{base}/api/v1/repos/{owner}/{repo_name}/pulls/1/assignees"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"assignees":[assignee]}))
        .send()
        .await
        .unwrap();
    assert!(
        update.status().is_success(),
        "{}",
        update.text().await.unwrap()
    );
    let hits = search(
        &base,
        Some(&assignee_token),
        &format!("type=prs&participant=@me&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(hits["total"], 1, "{hits}");
    assert_eq!(hits["results"][0]["number"], 1);
    let _ = pr_body_mention;
    let pr_plain = insert_pr(
        &db,
        repo_id,
        2,
        "prtwo plain",
        Some("nothing here"),
        owner_id,
        None,
        None,
    )
    .await;
    let assigned = search(
        &base,
        Some(&assignee_token),
        &format!("type=prs&assignee=@me&repo={owner}/{repo_name}&per_page=1"),
    )
    .await;
    assert_eq!(assigned["total"], 1, "{assigned}");
    assert_eq!(assigned["results"][0]["number"], 1);
    assert!(assigned["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "pr_assignee"));
    let unassigned = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&no_assignee=true&repo={owner}/{repo_name}&per_page=1"),
    )
    .await;
    assert_eq!(unassigned["total"], 1, "{unassigned}");
    assert_eq!(unassigned["results"][0]["number"], 2);
    // A maintained reviewer comment on PR 2 and a requested reviewer on PR 1.
    let now = Utc::now();
    json_response(
        Client::new()
            .post(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/pulls/1/reviewers"
            ))
            .bearer_auth(&owner_token)
            .json(&json!({"username": reviewer})),
        StatusCode::CREATED,
    )
    .await;
    let comment = pr_review::ActiveModel {
        id: sea_orm::NotSet,
        pr_id: Set(pr_plain),
        repo_id: Set(repo_id),
        reviewer_id: Set(reviewer_id),
        action: Set("comment".to_string()),
        body: Set(Some(format!("review mentions @{reviewer}"))),
        commit_id: Set(Some("sha-2".to_string())),
        created_at: Set(now),
    }
    .insert(&db)
    .await
    .unwrap();
    let _ = review_comment::ActiveModel {
        id: sea_orm::NotSet,
        review_id: Set(comment.id),
        pr_id: Set(pr_plain),
        author_id: Set(reviewer_id),
        path: Set("README.md".to_string()),
        position: Set(None),
        line: Set(Some(1)),
        start_line: Set(None),
        side: Set(Some("RIGHT".to_string())),
        start_side: Set(None),
        body: Set("inline note".to_string()),
        suggestion: Set(None),
        suggestion_applied_at: Set(None),
        suggestion_applied_by_id: Set(None),
        suggestion_commit_sha: Set(None),
        commit_id: Set(Some("sha-2".to_string())),
        reply_to_id: Set(None),
        resolved_at: Set(None),
        resolved_by_id: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(&db)
    .await
    .unwrap();
    let _ = pr_reviewer_request::ActiveModel {
        id: sea_orm::NotSet,
        pr_id: Set(pr_plain),
        reviewer_id: Set(reviewer_id),
        requested_by_id: Set(owner_id),
        created_at: Set(now),
    }
    .insert(&db)
    .await
    .unwrap();
    let reviewed = search(
        &base,
        Some(&reviewer_token),
        &format!("type=prs&reviewed_by=@me&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(reviewed["total"], 1, "{reviewed}");
    assert_eq!(reviewed["results"][0]["number"], 2);
    assert!(reviewed["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "reviewed_by"));
    let _ = insert_pr(
        &db,
        archived_id,
        1,
        "pr archived",
        None,
        owner_id,
        None,
        None,
    )
    .await;

    let by_milestone = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&milestone=m1&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(by_milestone["total"], 1);
    assert_eq!(by_milestone["results"][0]["number"], 1);
    assert!(by_milestone["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "milestone"));

    let mentions = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&mentions=prreviewer&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(mentions["total"], 2);
    let mentions_me = search(&base, Some(&reviewer_token), "type=prs&mentions=@me").await;
    assert_eq!(mentions_me["total"], 2);
    let participant = search(
        &base,
        Some(&reviewer_token),
        &format!("type=prs&participant=@me&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(participant["total"], 2);
    assert!(participant["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "participant"));
    let archived = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&archived=true&owner={owner}"),
    )
    .await;
    assert_eq!(archived["total"], 1);
    assert_eq!(archived["results"][0]["title"], "pr archived");
    let owner_scope = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&owner={owner}&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(owner_scope["total"], 2);
    let approval = pr_review::ActiveModel {
        id: sea_orm::NotSet,
        pr_id: Set(pr_body_mention),
        repo_id: Set(repo_id),
        reviewer_id: Set(reviewer_id),
        action: Set("approve".to_string()),
        body: Set(None),
        commit_id: Set(Some("sha-1".to_string())),
        created_at: Set(Utc::now()),
    }
    .insert(&db)
    .await
    .unwrap();
    let approved = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&review_status=approved&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(approved["total"], 1, "{approved}");
    assert_eq!(approved["results"][0]["number"], 1);
    rg_core::review::service::dismiss_review(&db, approval.id, owner_id, "withdrawn".into())
        .await
        .unwrap();
    let after = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&review_status=approved&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(after["total"], 0, "{after}");
    let historical = search(
        &base,
        Some(&reviewer_token),
        &format!("type=prs&reviewed_by=@me&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(historical["total"], 2, "{historical}");
    let decision_time = Utc::now();
    pr_review::ActiveModel {
        id: sea_orm::NotSet,
        pr_id: Set(pr_body_mention),
        repo_id: Set(repo_id),
        reviewer_id: Set(reviewer_id),
        action: Set("approve".to_string()),
        body: Set(None),
        commit_id: Set(Some("sha-1".to_string())),
        created_at: Set(decision_time),
    }
    .insert(&db)
    .await
    .unwrap();
    let changes = pr_review::ActiveModel {
        id: sea_orm::NotSet,
        pr_id: Set(pr_body_mention),
        repo_id: Set(repo_id),
        reviewer_id: Set(reviewer_id),
        action: Set("request_changes".to_string()),
        body: Set(None),
        commit_id: Set(Some("sha-1".to_string())),
        created_at: Set(decision_time),
    }
    .insert(&db)
    .await
    .unwrap();
    let needs_changes = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&review_status=changes_requested&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(needs_changes["total"], 1, "{needs_changes}");
    let superseded = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&review_status=approved&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(superseded["total"], 0, "{superseded}");
    rg_core::review::service::dismiss_review(&db, changes.id, owner_id, "withdrawn".into())
        .await
        .unwrap();
    let required = search(
        &base,
        Some(&owner_token),
        &format!("type=prs&review_status=review_required&repo={owner}/{repo_name}"),
    )
    .await;
    assert_eq!(required["total"], 2, "{required}");
    let _ = pr_body_mention;
}

#[tokio::test]
async fn scoped_git_search_rechecks_access_after_waiting_for_lifecycle_guard() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("guard");
    let owner = format!("guard-owner-{suffix}");
    let reader = format!("guard-reader-{suffix}");
    let (owner_token, _) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
    let (reader_token, reader_id) =
        register_full(&base, &reader, &format!("{reader}@example.com")).await;
    let repo = format!("guard-private-{suffix}");
    create_org_repo(&base, &owner_token, &owner, &repo, None, true).await;
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/repos/{owner}/{repo}/collaborators"))
            .bearer_auth(&owner_token)
            .json(&json!({"username":reader,"permission":"read"})),
        StatusCode::CREATED,
    )
    .await;
    let guard = rg_core::repo::service::lock_repository_lifecycle().await;
    let code_url = format!(
        "{base}/api/v1/ai/repos/{owner}/{repo}/search/code?q=secret&source=git&scoped=true"
    );
    let commit_url =
        format!("{base}/api/v1/repos/{owner}/{repo}/search/commits?q=secret&bounded=true");
    let token = reader_token.clone();
    let code = tokio::spawn(async move {
        Client::new()
            .get(code_url)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    });
    let commit = tokio::spawn(async move {
        Client::new()
            .get(commit_url)
            .bearer_auth(reader_token)
            .send()
            .await
            .unwrap()
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !code.is_finished() && !commit.is_finished(),
        "guarded requests must wait"
    );
    let revoked = Client::new()
        .delete(format!(
            "{base}/api/v1/repos/{owner}/{repo}/collaborators/{reader_id}"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert!(revoked.status().is_success());
    drop(guard);
    for response in [code.await.unwrap(), commit.await.unwrap()] {
        assert!(matches!(
            response.status(),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ));
        let body = response.text().await.unwrap();
        assert!(!body.contains(&repo));
        assert!(!body.contains("secret"));
    }
}

#[tokio::test]
async fn scoped_search_rejects_a_revoked_pat_session_after_waiting() {
    let (base, _db, root) = common::spawn_test_app_on_env_db_with_root().await;
    let owner = format!("pat-{}", suffix("guard"));
    let (owner_token, owner_id) =
        register_full(&base, &owner, &format!("{owner}@example.com")).await;
    let repo = "secret";
    create_org_repo(&base, &owner_token, &owner, repo, None, true).await;

    let worktree = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        rg_git::cli_gateway::global_gateway()
            .as_ref()
            .unwrap()
            .run(args, Some(worktree.path()))
            .unwrap()
            .ensure_success()
            .unwrap();
    };
    git(&["init", "--initial-branch=main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(worktree.path().join("secret.txt"), "secret content\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "secret commit"]);
    git(&[
        "push",
        root.join(&owner).join("secret.git").to_str().unwrap(),
        "main",
    ]);

    let pat = json_response(Client::new().post(format!("{base}/api/v1/users/tokens"))
        .bearer_auth(&owner_token).json(&json!({"name":"limited", "scopes":"repo:read", "repos":[format!("{owner}/{repo}")]})), StatusCode::CREATED).await;
    let token_id = pat["id"].as_i64().unwrap();
    // PAT middleware mints exactly this kind of JWT before the handler waits.
    let session = rg_core::auth::jwt::generate_token_for(
        owner_id,
        &owner,
        "test-secret-key",
        1,
        0,
        Some(token_id),
    )
    .unwrap();
    let urls = [
        format!(
            "{base}/api/v1/ai/repos/{owner}/{repo}/search/code?q=secret&source=git&scoped=true"
        ),
        format!("{base}/api/v1/repos/{owner}/{repo}/search/commits?q=secret&bounded=true"),
    ];
    for url in &urls {
        assert_eq!(
            Client::new()
                .get(url)
                .bearer_auth(pat["token"].as_str().unwrap())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            Client::new()
                .get(url)
                .bearer_auth(&session)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let guard = rg_core::repo::service::lock_repository_lifecycle().await;
    let mut requests = Vec::new();
    for url in urls {
        let session = session.clone();
        requests.push(tokio::spawn(async move {
            Client::new()
                .get(url)
                .bearer_auth(session)
                .send()
                .await
                .unwrap()
        }));
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(requests.iter().all(|request| !request.is_finished()));
    let revoked = Client::new()
        .delete(format!("{base}/api/v1/users/tokens/{token_id}"))
        .bearer_auth(owner_token)
        .send()
        .await
        .unwrap();
    assert!(revoked.status().is_success());
    drop(guard);
    for request in requests {
        let response = request.await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!response.text().await.unwrap().contains("secret"));
    }
}

#[tokio::test]
#[ignore = "exercises the full 30-second scoped server deadline"]
async fn scoped_search_lock_timeout_returns_no_repository_data() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("locktimeout");
    let owner = format!("to-{suffix}");
    let (token, _) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
    let repo = format!("timeout-private-{suffix}");
    create_org_repo(&base, &token, &owner, &repo, None, true).await;
    let guard = rg_core::repo::service::lock_repository_lifecycle().await;
    let response = Client::new()
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo}/search/commits?q=secret&bounded=true"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = response.text().await.unwrap();
    assert!(!body.contains(&repo));
    assert!(!body.contains("secret"));
    drop(guard);
}
