//! P1 B: issue @me resolution, search conditions (milestone, mentions,
//! participant, archived, owner scope), permission-filtered counts/paging and
//! atomic relationship shortcuts on issue create/patch.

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

async fn create_org(base: &str, token: &str, name: &str) {
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/orgs"))
            .bearer_auth(token)
            .json(&json!({"name": name, "display_name": name})),
        StatusCode::CREATED,
    )
    .await;
}

async fn add_org_member(base: &str, token: &str, org: &str, user_id: i64) {
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/orgs/{org}/members"))
            .bearer_auth(token)
            .json(&json!({"user_id": user_id, "role": "member"})),
        StatusCode::CREATED,
    )
    .await;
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

async fn post_issue(
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    body: JsonValue,
) -> JsonValue {
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/repos/{owner}/{repo}/issues"))
            .bearer_auth(token)
            .json(&body),
        StatusCode::CREATED,
    )
    .await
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

async fn add_collaborator(base: &str, owner_token: &str, owner: &str, repo: &str, username: &str) {
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/repos/{owner}/{repo}/collaborators"))
            .bearer_auth(owner_token)
            .json(&json!({"username": username, "permission": "read"})),
        StatusCode::CREATED,
    )
    .await;
}

async fn search(base: &str, token: Option<&str>, query: &str) -> JsonValue {
    let mut request = Client::new().get(format!("{base}/api/v1/search?{query}"));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    json_response(request, StatusCode::OK).await
}

async fn relations(base: &str, token: &str, owner: &str, repo: &str, number: i64) -> JsonValue {
    json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo}/issues/{number}/relations"
            ))
            .bearer_auth(token),
        StatusCode::OK,
    )
    .await
}

async fn patch_issue_json(
    base: &str,
    token: &str,
    owner: &str,
    repo: &str,
    number: i64,
    body: JsonValue,
) -> (StatusCode, JsonValue) {
    let response = Client::new()
        .patch(format!(
            "{base}/api/v1/repos/{owner}/{repo}/issues/{number}"
        ))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let value = response.json().await.unwrap_or(JsonValue::Null);
    (status, value)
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
async fn issue_list_resolves_at_me_and_rejects_anonymous_or_unknown_users() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("atme");
    let owner = format!("owner-{suffix}");
    let reader = format!("reader-{suffix}");
    let (owner_token, _) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
    let (reader_token, _) = register_full(&base, &reader, &format!("{reader}@example.com")).await;
    let repo_name = format!("repo-{suffix}");
    create_org_repo(&base, &owner_token, &owner, &repo_name, None, false).await;

    // Authored by the owner, assigned to the reader.
    let assigned = post_issue(
        &base,
        &owner_token,
        &owner,
        &repo_name,
        json!({"title": "assigned to reader", "assignees": [reader]}),
    )
    .await;
    assert_eq!(assigned["assignees"], json!([reader]));

    let second = post_issue(
        &base,
        &owner_token,
        &owner,
        &repo_name,
        json!({"title":"secondary assignee", "assignees":[owner,reader]}),
    )
    .await;
    let hits = search(
        &base,
        Some(&reader_token),
        &format!("type=issues&assignee=@me&repo={owner}/{repo_name}&per_page=1"),
    )
    .await;
    assert_eq!(hits["total"], 2, "{hits}");
    assert_eq!(hits["results"].as_array().unwrap().len(), 1);

    // Authored by the reader.
    let authored = post_issue(
        &base,
        &reader_token,
        &owner,
        &repo_name,
        json!({"title": "authored by reader"}),
    )
    .await;

    let by_assignee = json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/issues?assignee=@me"
            ))
            .bearer_auth(&reader_token),
        StatusCode::OK,
    )
    .await;
    let numbers: Vec<i64> = by_assignee["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["number"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers.len(), 2);
    assert!(numbers.contains(&assigned["number"].as_i64().unwrap()));
    assert!(numbers.contains(&second["number"].as_i64().unwrap()));

    let by_author = json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/issues?author=@me"
            ))
            .bearer_auth(&reader_token),
        StatusCode::OK,
    )
    .await;
    assert_eq!(by_author["data"].as_array().unwrap().len(), 1);
    assert_eq!(by_author["data"][0]["number"], authored["number"]);

    // Anonymous @me is a client mistake, not an empty page.
    let anonymous = Client::new()
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo_name}/issues?assignee=@me"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::BAD_REQUEST);
    let body: JsonValue = anonymous.json().await.unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("@me"));

    // Unknown explicit usernames keep the 404 error.
    let unknown = Client::new()
        .get(format!(
            "{base}/api/v1/repos/{owner}/{repo_name}/issues?assignee=missing-user"
        ))
        .bearer_auth(&reader_token)
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    for query in ["assignee=", "author=%20"] {
        let empty = Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/issues?{query}"
            ))
            .bearer_auth(&reader_token)
            .send()
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::BAD_REQUEST, "{query}");
    }
    for query in [
        "type=issues&assignee=",
        "type=issues&author=",
        "type=issues&owner=",
        "type=issues&mentions=",
        "type=issues&milestone=",
        "type=prs&participant=",
    ] {
        let empty = Client::new()
            .get(format!("{base}/api/v1/search?{query}"))
            .bearer_auth(&reader_token)
            .send()
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::BAD_REQUEST, "{query}");
    }
}

#[tokio::test]
async fn search_filters_apply_before_paging_and_respect_repository_visibility() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("search");
    let owner = format!("owner-{suffix}");
    let member = format!("member-{suffix}");
    let outsider = format!("outsider-{suffix}");
    let org = format!("org-{suffix}");
    let (owner_token, _owner_id) =
        register_full(&base, &owner, &format!("{owner}@example.com")).await;
    let (member_token, member_id) =
        register_full(&base, &member, &format!("{member}@example.com")).await;
    let (outsider_token, outsider_id) =
        register_full(&base, &outsider, &format!("{outsider}@example.com")).await;
    let _ = outsider_id;
    create_org(&base, &owner_token, &org).await;
    add_org_member(&base, &owner_token, &org, member_id).await;

    let org_repo = format!("team-{suffix}");
    let personal_repo = format!("mine-{suffix}");
    let private_repo = format!("private-{suffix}");
    let archived_repo = format!("archived-{suffix}");
    create_org_repo(&base, &owner_token, &owner, &org_repo, Some(&org), false).await;
    create_org_repo(&base, &owner_token, &owner, &personal_repo, None, false).await;
    let private_id = create_org_repo(&base, &owner_token, &owner, &private_repo, None, true).await;
    let _ = private_id;
    add_collaborator(&base, &owner_token, &owner, &private_repo, &member).await;
    create_org_repo(&base, &owner_token, &owner, &archived_repo, None, false).await;

    let v1 = create_milestone(&base, &owner_token, &org, &org_repo, "v1").await;
    let other_v1 = create_milestone(&base, &owner_token, &owner, &personal_repo, "v1").await;
    assert_ne!(v1, other_v1);

    // Org repository: one issue with milestone/mentions/participants, one bare.
    let alpha = post_issue(
        &base,
        &owner_token,
        &org,
        &org_repo,
        json!({
            "title": "alphaword milestone issue",
            "body": format!("ping @{member} please"),
            "assignees": [member],
            "milestone_id": v1
        }),
    )
    .await;
    let beta = post_issue(
        &base,
        &owner_token,
        &org,
        &org_repo,
        json!({"title": "betaword bare issue"}),
    )
    .await;
    // A comment mentioning member makes beta match mentions too.
    json_response(
        Client::new()
            .post(format!(
                "{base}/api/v1/repos/{org}/{org_repo}/issues/{}/comments",
                beta["number"].as_i64().unwrap()
            ))
            .bearer_auth(&member_token)
            .json(&json!({"body": format!("hello @{member} from comment")})),
        StatusCode::CREATED,
    )
    .await;
    // Commenter participation: member comments on alpha already assigned to
    // them; outsider has no participation anywhere.
    let gamma = post_issue(
        &base,
        &owner_token,
        &owner,
        &personal_repo,
        json!({"title": "gammaword personal issue", "milestone_id": other_v1}),
    )
    .await;
    assert_eq!(gamma["milestone_id"], other_v1);
    // Archived repository issue.
    post_issue(
        &base,
        &owner_token,
        &owner,
        &archived_repo,
        json!({"title": "archivedword issue"}),
    )
    .await;
    json_response(
        Client::new()
            .post(format!(
                "{base}/api/v1/repos/{owner}/{archived_repo}/archive"
            ))
            .bearer_auth(&owner_token),
        StatusCode::OK,
    )
    .await;

    // Milestone title matches only the milestone of that repository.
    let by_milestone = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&milestone=v1&owner={org}"),
    )
    .await;
    assert_eq!(by_milestone["total"], 1);
    assert_eq!(by_milestone["results"][0]["title"], alpha["title"]);
    assert!(by_milestone["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "milestone"));
    assert!(by_milestone["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "owner"));
    let by_none = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&milestone=none&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(by_none["total"], 1);
    assert_eq!(by_none["results"][0]["number"], beta["number"]);
    let by_any = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&milestone=*&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(by_any["total"], 1);

    // Mentions match title/body and comment bodies.
    let mentions = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&mentions=member&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(mentions["total"], 2);
    assert!(mentions["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "mentions"));
    let mentions_me = search(
        &base,
        Some(&member_token),
        &format!("type=issues&mentions=@me&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(mentions_me["total"], 2);
    let mentions_none = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&mentions=outsider&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(mentions_none["total"], 0);

    // Participant covers author, assignee and commenter; outsider matches none.
    let author_member = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&participant={member}&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(author_member["total"], 2);
    assert!(author_member["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "participant"));
    let participant_me = search(
        &base,
        Some(&member_token),
        &format!("type=issues&participant=@me&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(participant_me["total"], 2);
    let outsider_search = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&participant={outsider}&repo={org}/{org_repo}"),
    )
    .await;
    assert_eq!(outsider_search["total"], 0);

    // Repository selector understands organization namespaces and reports the
    // organization as the hit owner.
    assert_eq!(by_milestone["results"][0]["repo_owner"], org);

    // Owner scope matches either namespace and repeats as OR.
    let only_org = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&owner={org}&per_page=1"),
    )
    .await;
    assert_eq!(only_org["total"], 2);
    assert_eq!(only_org["results"].as_array().unwrap().len(), 1);
    let both = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&owner={org}&owner={owner}"),
    )
    .await;
    assert!(both["total"].as_i64().unwrap() >= 3);
    // Active vs archived repositories.
    let archived_only = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&archived=true&owner={owner}&per_page=1"),
    )
    .await;
    assert_eq!(archived_only["total"], 1);
    assert!(archived_only["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value == "archived"));
    let active_only = search(
        &base,
        Some(&owner_token),
        &format!("type=issues&archived=false&owner={owner}"),
    )
    .await;
    assert!(active_only["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["title"] != "archivedword issue"));

    // Private repository visibility before and after revocation, including the
    // total, and across more than one page.
    for i in 0..3 {
        post_issue(
            &base,
            &owner_token,
            &owner,
            &private_repo,
            json!({"title": format!("secretword {i}"), "assignees": [member]}),
        )
        .await;
    }
    let before = search(
        &base,
        Some(&member_token),
        "type=issues&q=secretword&per_page=1&page=1",
    )
    .await;
    assert_eq!(before["total"], 3);
    assert_eq!(before["results"].as_array().unwrap().len(), 1);
    let page3 = search(
        &base,
        Some(&member_token),
        "type=issues&q=secretword&per_page=1&page=3",
    )
    .await;
    assert_eq!(page3["results"].as_array().unwrap().len(), 1);
    let outsider_private = search(&base, Some(&outsider_token), "type=issues&q=secretword").await;
    assert_eq!(outsider_private["total"], 0);
    // Revoke collaborator access: the rows and count disappear immediately.
    json_response(
        Client::new()
            .delete(format!(
                "{base}/api/v1/repos/{owner}/{private_repo}/collaborators/{member_id}"
            ))
            .bearer_auth(&owner_token),
        StatusCode::NO_CONTENT,
    )
    .await;
    let after = search(&base, Some(&member_token), "type=issues&q=secretword").await;
    assert_eq!(after["total"], 0);
    assert_eq!(after["results"], json!([]));
    // Owner still sees them.
    let owner_view = search(&base, Some(&owner_token), "type=issues&q=secretword").await;
    assert_eq!(owner_view["total"], 3);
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
    let _ = pr_body_mention;
}

#[tokio::test]
async fn issue_relations_are_atomic_on_create_and_patch() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("rel");
    let owner = format!("relowner-{suffix}");
    let repo_name = format!("relrepo-{suffix}");
    let (token, _) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
    create_org_repo(&base, &token, &owner, &repo_name, None, false).await;
    for title in ["A", "B", "C", "D"] {
        post_issue(&base, &token, &owner, &repo_name, json!({"title": title})).await;
    }

    // Invalid relationships never leave a new issue behind.
    let before = json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/issues?state=all"
            ))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await["pagination"]["total"]
        .as_i64()
        .unwrap();
    let missing = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues"))
        .bearer_auth(&token)
        .json(&json!({"title": "bad-target", "parent": 9999}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let cycle = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues"))
        .bearer_auth(&token)
        .json(&json!({"title": "bad-cycle", "parent": 1, "children": [1]}))
        .send()
        .await
        .unwrap();
    assert_eq!(cycle.status(), StatusCode::CONFLICT);
    let cycle_body: JsonValue = cycle.json().await.unwrap();
    assert_eq!(cycle_body["error"]["code"], "ISSUE_RELATION_CYCLE");
    let duplicate = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues"))
        .bearer_auth(&token)
        .json(&json!({"title": "bad-dup", "children": [1, 1]}))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::BAD_REQUEST);
    let after = json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/issues?state=all"
            ))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await["pagination"]["total"]
        .as_i64()
        .unwrap();
    assert_eq!(after, before, "rejected relations must not create issues");

    // Atomic create with parent/children/blocks/blocked_by directions.
    let combo = post_issue(
        &base,
        &token,
        &owner,
        &repo_name,
        json!({
            "title": "combo",
            "parent": 1,
            "blocks": [2],
            "blocked_by": [3]
        }),
    )
    .await;
    let combo_number = combo["number"].as_i64().unwrap();
    let combo_rel = relations(&base, &token, &owner, &repo_name, combo_number).await;
    assert_eq!(combo_rel["parent"]["number"], 1);
    assert_eq!(combo_rel["blocks"][0]["number"], 2);
    assert_eq!(combo_rel["blocked_by"][0]["number"], 3);
    assert_eq!(
        relations(&base, &token, &owner, &repo_name, 1).await["children"][0]["number"],
        combo_number
    );
    assert_eq!(
        relations(&base, &token, &owner, &repo_name, 2).await["blocked_by"][0]["number"],
        combo_number
    );
    assert_eq!(
        relations(&base, &token, &owner, &repo_name, 3).await["blocks"][0]["number"],
        combo_number
    );
    // Child shortcut on creation.
    let parent_combo = post_issue(
        &base,
        &token,
        &owner,
        &repo_name,
        json!({"title": "parent combo", "children": [2]}),
    )
    .await;
    let parent_number = parent_combo["number"].as_i64().unwrap();
    assert_eq!(
        relations(&base, &token, &owner, &repo_name, 2).await["parent"]["number"],
        parent_number
    );

    // Patch issue fields and relationships together with a version guard.
    let current = json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/issues/{combo_number}"
            ))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await;
    let version = current["updated_at"].as_str().unwrap().to_string();
    let child_before = json_response(
        Client::new()
            .get(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues/4"))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await["updated_at"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, patched) = patch_issue_json(
        &base,
        &token,
        &owner,
        &repo_name,
        combo_number,
        json!({
            "title": "combo patched",
            "add_children": [4],
            "remove_blocked_by": [3],
            "expected_updated_at": version
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["title"], "combo patched");
    let rel = relations(&base, &token, &owner, &repo_name, combo_number).await;
    assert_eq!(rel["blocked_by"], json!([]));
    assert_eq!(rel["children"][0]["number"], 4);
    // The child whose parent changed has a new version.
    let child_after = json_response(
        Client::new()
            .get(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues/4"))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await;
    assert_ne!(child_after["updated_at"], child_before);

    // Stale version rejects the relationship change and the field change.
    let (stale_status, stale_body) = patch_issue_json(
        &base,
        &token,
        &owner,
        &repo_name,
        combo_number,
        json!({
            "title": "stale",
            "add_blocked_by": [3],
            "expected_updated_at": version
        }),
    )
    .await;
    assert_eq!(stale_status, StatusCode::CONFLICT, "{stale_body}");
    assert_eq!(stale_body["error"]["code"], "VERSION_CONFLICT");
    let rel_after_stale = relations(&base, &token, &owner, &repo_name, combo_number).await;
    assert_eq!(rel_after_stale["blocked_by"], json!([]));
    assert_eq!(
        rel_after_stale["parent"]["number"], 1,
        "stale patch must not apply edges"
    );
    // Patch that would create a cycle fails without changing the graph.
    let (cycle_status, cycle_body) = patch_issue_json(
        &base,
        &token,
        &owner,
        &repo_name,
        1,
        json!({"parent": combo_number}),
    )
    .await;
    assert_eq!(cycle_status, StatusCode::CONFLICT, "{cycle_body}");
    assert_eq!(cycle_body["error"]["code"], "ISSUE_RELATION_CYCLE");
    assert!(relations(&base, &token, &owner, &repo_name, 1).await["parent"].is_null());

    // Transfer refuses issues that still have relationships.
    let other = format!("relother-{suffix}");
    create_org_repo(&base, &token, &owner, &other, None, false).await;
    let transfer = Client::new()
        .post(format!(
            "{base}/api/v1/repos/{owner}/{repo_name}/issues/{combo_number}/transfer"
        ))
        .bearer_auth(&token)
        .json(&json!({"new_owner": owner, "repo_name": other}))
        .send()
        .await
        .unwrap();
    assert_eq!(transfer.status(), StatusCode::CONFLICT);

    // Idempotent create with relationships replays the same issue and adds no
    // duplicate edges.
    let spawn_create = |key: &'static str| {
        Client::new()
            .post(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues"))
            .bearer_auth(&token)
            .header("Idempotency-Key", key)
            .json(&json!({"title": "idem-relation", "parent": 2, "blocked_by": [1]}))
    };
    let first = json_response(spawn_create("rel-key-1"), StatusCode::CREATED).await;
    let second = json_response(spawn_create("rel-key-1"), StatusCode::CREATED).await;
    assert_eq!(first["number"], second["number"]);
    let idem_rel = relations(
        &base,
        &token,
        &owner,
        &repo_name,
        first["number"].as_i64().unwrap(),
    )
    .await;
    assert_eq!(idem_rel["blocked_by"].as_array().unwrap().len(), 1);
    let idem_count = json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{repo_name}/issues?state=all&q=idem-relation"
            ))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await;
    assert_eq!(idem_count["pagination"]["total"], 1);

    // Archived repositories refuse relation creation before inserting rows.
    let archived = format!("relarch-{suffix}");
    create_org_repo(&base, &token, &owner, &archived, None, false).await;
    json_response(
        Client::new()
            .post(format!("{base}/api/v1/repos/{owner}/{archived}/archive"))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await;
    let archived_create = Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{archived}/issues"))
        .bearer_auth(&token)
        .json(&json!({"title": "archived", "parent": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(archived_create.status(), StatusCode::FORBIDDEN);
    let archived_list = json_response(
        Client::new()
            .get(format!(
                "{base}/api/v1/repos/{owner}/{archived}/issues?state=all"
            ))
            .bearer_auth(&token),
        StatusCode::OK,
    )
    .await;
    assert_eq!(archived_list["pagination"]["total"], 0);
}

#[tokio::test]
async fn concurrent_relation_patches_cannot_form_a_cycle() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("concat");
    let owner = format!("concowner-{suffix}");
    let repo_name = format!("concrepo-{suffix}");
    let (token, _) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
    create_org_repo(&base, &token, &owner, &repo_name, None, false).await;
    post_issue(&base, &token, &owner, &repo_name, json!({"title": "one"})).await;
    post_issue(&base, &token, &owner, &repo_name, json!({"title": "two"})).await;

    let first = Client::new()
        .patch(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues/1"))
        .bearer_auth(&token)
        .json(&json!({"add_blocked_by": [2]}))
        .send();
    let second = Client::new()
        .patch(format!("{base}/api/v1/repos/{owner}/{repo_name}/issues/2"))
        .bearer_auth(&token)
        .json(&json!({"add_blocked_by": [1]}))
        .send();
    let (first, second) = tokio::join!(first, second);
    let first = first.unwrap();
    let second = second.unwrap();
    let mut statuses = [first.status(), second.status()];
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let rel1 = relations(&base, &token, &owner, &repo_name, 1).await;
    let rel2 = relations(&base, &token, &owner, &repo_name, 2).await;
    let one_blocked_two = rel1["blocked_by"].as_array().unwrap().len() == 1;
    let two_blocked_one = rel2["blocked_by"].as_array().unwrap().len() == 1;
    assert!(
        one_blocked_two ^ two_blocked_one,
        "exactly one edge must survive: {rel1} / {rel2}"
    );
}

#[tokio::test]
async fn search_requests_without_text_or_with_only_filters_work_across_backends() {
    let (base, _db) = spawn_test_app_on_env_db().await;
    let suffix = suffix("filters-db");
    let owner = format!("fowner-{suffix}");
    let repo_name = format!("frepo-{suffix}");
    let (token, _) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
    create_org_repo(&base, &token, &owner, &repo_name, None, false).await;
    post_issue(
        &base,
        &token,
        &owner,
        &repo_name,
        json!({"title": "db issue", "body": "hi @someone"}),
    )
    .await;
    let hits = search(
        &base,
        Some(&token),
        &format!("type=issues&mentions=someone&participant={owner}&owner={owner}"),
    )
    .await;
    assert_eq!(hits["total"], 1);
    let applied: Vec<&str> = hits["applied_filters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    for key in ["mentions", "participant", "owner"] {
        assert!(applied.contains(&key), "{key} missing: {applied:?}");
    }
}

#[tokio::test]
async fn repository_facets_restrict_item_counts_before_mixed_pagination() {
    use sea_orm::{ConnectionTrait, Statement};
    let (base, db) = spawn_test_app_on_env_db().await;
    let owner = suffix("facets");
    let (token, owner_id) = register_full(&base, &owner, &format!("{owner}@example.com")).await;
    for (repo, private, languages) in [
        ("visible", false, &["Rust", "Rust"][..]),
        ("other", false, &["Go", "Rúst"][..]),
        ("unknown", false, &[][..]),
        ("secret", true, &["Rust"][..]),
    ] {
        let id = create_org_repo(&base, &token, &owner, repo, None, private).await;
        post_issue(&base, &token, &owner, repo, json!({"title":"issue"})).await;
        insert_pr(&db, id, 1, "pull", None, owner_id, None, None).await;
        let backend = db.get_database_backend();
        let sql=rg_db::prepare_sql(backend,"INSERT INTO code_fts (repo_id,file_path,file_name,content,language) VALUES (?, ?, ?, ?, ?)");
        for (idx, language) in languages.iter().enumerate() {
            let file = format!("source{idx}");
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                &sql,
                [
                    id.into(),
                    file.clone().into(),
                    file.into(),
                    "example".into(),
                    (*language).into(),
                ],
            ))
            .await
            .unwrap();
        }
    }
    for kind in ["issues", "prs"] {
        let query = format!("owner={owner}&type={kind}&language=rUsT&visibility=private");
        let hidden = search(&base, None, &query).await;
        assert_eq!(hidden["total"], 0, "{hidden}");
        let found = search(&base, Some(&token), &query).await;
        assert_eq!(found["total"], 1, "{found}");
        assert_eq!(found["results"][0]["repo_name"], "secret");
        for key in ["visibility", "repo_language"] {
            assert!(found["applied_filters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == key));
        }
    }
    // Legacy combined search filters repository rows only. The owner can
    // still read their private issue, while anonymous readers cannot.
    let legacy = format!("owner={owner}&type=all&visibility=public");
    for (actor, expected) in [(Some(token.as_str()), true), (None, false)] {
        let page = search(&base, actor, &legacy).await;
        let rows = page["results"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .any(|row| row["repo_name"] == "secret" && row["result_type"] == "issue"),
            expected
        );
        assert!(!rows
            .iter()
            .any(|row| row["repo_name"] == "secret" && row["result_type"] == "repo"));
    }
    let mut types = std::collections::HashSet::new();
    for page in [1, 2] {
        let query=format!("owner={owner}&type=issues&include_prs=true&q=language:rust%20visibility:public&per_page=1&page={page}");
        let both = search(&base, Some(&token), &query).await;
        assert_eq!(both["total"], 2, "{both}");
        let rows = both["results"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["repo_name"], "visible");
        assert!(types.insert(rows[0]["result_type"].as_str().unwrap().to_string()));
    }
    for query in [
        "type=issues&visibility=internal",
        "type=prs&language=rust&q=language:go",
        "type=issues&language=",
    ] {
        let response = Client::new()
            .get(format!("{base}/api/v1/search?{query}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
    }
}
