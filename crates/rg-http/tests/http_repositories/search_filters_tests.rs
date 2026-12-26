//! Qualifier handling on the global search endpoint: repository, author,
//! `@me`, state, label, date range, sort and the pull-request split between
//! open, closed, merged and draft.

use crate::common;

use common::{register_full, spawn_test_app_with_db};
use serde_json::Value;

async fn search_raw(base: &str, token: Option<&str>, query: &str) -> (u16, Value) {
    let mut request = reqwest::Client::new().get(format!("{base}/api/v1/search?{query}"));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.expect("search request");
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

async fn search(base: &str, token: &str, query: &str) -> Value {
    let (status, body) = search_raw(base, Some(token), query).await;
    assert_eq!(status, 200, "search '{query}': {body}");
    body
}

fn titles(body: &Value) -> Vec<String> {
    body["results"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["title"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

struct Env {
    base: String,
    owner: String,
    other: String,
}

async fn env() -> Env {
    let (base, _db) = spawn_test_app_with_db().await;
    let (owner, _) = register_full(&base, "q-owner", "q-owner@example.com").await;
    let (other, _) = register_full(&base, "q-other", "q-other@example.com").await;
    Env { base, owner, other }
}

async fn create_repo(env: &Env, token: &str, name: &str, private: bool) -> i64 {
    let created = reqwest::Client::new()
        .post(format!("{}/api/v1/repos", env.base))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "name": name,
            "is_private": private,
            "description": format!("qneedle {name}")
        }))
        .send()
        .await
        .expect("create repo");
    assert_eq!(created.status(), 201, "create {name}");
    created.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

async fn create_issue(env: &Env, token: &str, repo: &str, title: &str) -> Value {
    let created = reqwest::Client::new()
        .post(format!("{}/api/v1/repos/q-owner/{repo}/issues", env.base))
        .bearer_auth(token)
        .json(&serde_json::json!({ "title": title, "body": "qneedle body" }))
        .send()
        .await
        .expect("create issue");
    assert_eq!(created.status(), 201, "create issue {title}");
    created.json::<Value>().await.unwrap()
}

async fn create_repo_with_branch(env: &Env, branch: &str) {
    let client = reqwest::Client::new();
    let repo = client
        .post(format!("{}/api/v1/repos", env.base))
        .bearer_auth(&env.owner)
        .json(&serde_json::json!({"name":"qalpha", "auto_init":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(repo.status(), 201);
    let commit = client
        .post(format!(
            "{}/api/v1/repos/q-owner/qalpha/contents/seed.txt",
            env.base
        ))
        .bearer_auth(&env.owner)
        .json(&serde_json::json!({"branch":branch,"message":"seed","content":"eA=="}))
        .send()
        .await
        .unwrap();
    assert_eq!(commit.status(), 200);
}

#[tokio::test]
async fn repo_qualifier_and_parameter_narrow_to_one_repository() {
    let env = env().await;
    create_repo(&env, &env.owner, "qalpha", false).await;
    create_repo(&env, &env.owner, "qbeta", false).await;
    create_issue(&env, &env.owner, "qalpha", "qneedle alpha one").await;
    create_issue(&env, &env.owner, "qbeta", "qneedle beta one").await;

    let both = search(&env.base, &env.owner, "q=qneedle&type=issues").await;
    assert_eq!(both["total"], 2, "{both}");

    let qualified = search(
        &env.base,
        &env.owner,
        "q=qneedle%20repo:q-owner/qalpha&type=issues",
    )
    .await;
    assert_eq!(titles(&qualified), vec!["qneedle alpha one"]);
    assert_eq!(qualified["total"], 1);

    let parameter = search(
        &env.base,
        &env.owner,
        "q=qneedle&type=issues&repo=q-owner/qbeta",
    )
    .await;
    assert_eq!(titles(&parameter), vec!["qneedle beta one"]);
}

#[tokio::test]
async fn a_repo_parameter_that_contradicts_the_qualifier_is_rejected() {
    let env = env().await;
    create_repo(&env, &env.owner, "qalpha", false).await;
    create_repo(&env, &env.owner, "qbeta", false).await;
    let (status, body) = search_raw(
        &env.base,
        Some(&env.owner),
        "q=qneedle%20repo:q-owner/qalpha&repo=q-owner/qbeta",
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("conflicts"),
        "{body}"
    );
}

#[tokio::test]
async fn author_me_resolves_to_the_caller_and_anonymous_me_is_rejected() {
    let env = env().await;
    create_repo(&env, &env.owner, "qalpha", false).await;
    create_issue(&env, &env.owner, "qalpha", "qneedle by owner").await;

    let mine = search(&env.base, &env.owner, "q=qneedle&type=issues&author=@me").await;
    assert_eq!(titles(&mine), vec!["qneedle by owner"]);

    let theirs = search(&env.base, &env.other, "q=qneedle&type=issues&author=@me").await;
    assert!(titles(&theirs).is_empty(), "{theirs}");

    let (status, body) = search_raw(&env.base, None, "q=qneedle&type=issues&author=@me").await;
    assert_eq!(status, 400, "anonymous @me has no identity: {body}");

    let (status, body) = search_raw(&env.base, Some(&env.owner), "q=qneedle&author=%40me").await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn state_and_label_filter_issues() {
    let env = env().await;
    create_repo(&env, &env.owner, "qalpha", false).await;
    let issue = create_issue(&env, &env.owner, "qalpha", "qneedle open one").await;
    let number = issue["number"].as_i64().unwrap();

    let label = reqwest::Client::new()
        .post(format!("{}/api/v1/repos/q-owner/qalpha/labels", env.base))
        .bearer_auth(&env.owner)
        .json(&serde_json::json!({ "name": "qbug", "color": "ff0000" }))
        .send()
        .await
        .expect("create label");
    assert!(label.status().is_success(), "label: {}", label.status());
    // Labels are attached through the issue update body, which is the one
    // endpoint that sets them.
    let labelled = reqwest::Client::new()
        .patch(format!(
            "{}/api/v1/repos/q-owner/qalpha/issues/{number}",
            env.base
        ))
        .bearer_auth(&env.owner)
        .json(&serde_json::json!({ "labels": ["qbug"] }))
        .send()
        .await
        .expect("add label");
    assert!(
        labelled.status().is_success(),
        "add label: {} {}",
        labelled.status(),
        labelled.text().await.unwrap_or_default()
    );

    let open = search(&env.base, &env.owner, "q=qneedle&type=issues&state=open").await;
    assert_eq!(open["total"], 1, "{open}");
    let closed = search(&env.base, &env.owner, "q=qneedle&type=issues&state=closed").await;
    assert_eq!(closed["total"], 0, "{closed}");

    let by_label = search(&env.base, &env.owner, "q=qneedle%20label:qbug&type=issues").await;
    assert_eq!(by_label["total"], 1, "{by_label}");
    let wrong = search(
        &env.base,
        &env.owner,
        "q=qneedle%20label:nosuch&type=issues",
    )
    .await;
    assert_eq!(wrong["total"], 0, "{wrong}");
}

#[tokio::test]
async fn an_unknown_qualifier_value_is_a_bad_request() {
    let env = env().await;
    create_repo(&env, &env.owner, "qalpha", false).await;
    for query in [
        "q=qneedle&type=issues&state=nonsense",
        "q=qneedle&sort=nonsense",
        "q=qneedle&order=sideways",
        "q=qneedle&created=not-a-date",
        "q=qneedle%20state:nonsense&type=issues",
    ] {
        let (status, body) = search_raw(&env.base, Some(&env.owner), query).await;
        assert_eq!(status, 400, "'{query}' must be rejected: {body}");
    }
}

#[tokio::test]
async fn a_quoted_value_with_spaces_is_one_token() {
    let env = env().await;
    create_repo(&env, &env.owner, "qalpha", false).await;
    // A label name with a space is only addressable when the quotes hold it
    // together; without them the search would silently look for two words.
    let (status, body) = search_raw(
        &env.base,
        Some(&env.owner),
        "q=qneedle%20label:%22good%20first%20issue%22&type=issues",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["total"], 0, "no issue carries that label yet: {body}");

    let (status, body) = search_raw(
        &env.base,
        Some(&env.owner),
        "q=qneedle%20label:%22unterminated&type=issues",
    )
    .await;
    assert_eq!(status, 400, "an unterminated quote is ambiguous: {body}");
}

#[tokio::test]
async fn pull_requests_are_searched_by_their_own_type_and_split_by_state() {
    let env = env().await;
    create_repo_with_branch(&env, "feature-open").await;

    let client = reqwest::Client::new();
    let created = client
        .post(format!("{}/api/v1/repos/q-owner/qalpha/pulls", env.base))
        .bearer_auth(&env.owner)
        .json(&serde_json::json!({
            "title": "qneedle open pull",
            "body": "qneedle body",
            "head": "feature-open",
            "base": "main"
        }))
        .send()
        .await
        .expect("create pull");
    assert!(
        created.status().is_success(),
        "create pull: {} {}",
        created.status(),
        created.text().await.unwrap_or_default()
    );

    // Pull requests stay out of the default scope.
    let all = search(&env.base, &env.owner, "q=qneedle").await;
    assert!(
        !titles(&all).iter().any(|title| title.contains("pull")),
        "the default search must not start returning pull requests: {all}"
    );

    let pulls = search(&env.base, &env.owner, "q=qneedle&type=prs").await;
    assert_eq!(titles(&pulls), vec!["qneedle open pull"]);
    assert_eq!(pulls["results"][0]["result_type"], "pull");
    assert_eq!(pulls["results"][0]["state"], "open");

    let open = search(&env.base, &env.owner, "q=qneedle&type=prs&state=open").await;
    assert_eq!(open["total"], 1, "{open}");
    let closed = search(&env.base, &env.owner, "q=qneedle&type=prs&state=closed").await;
    assert_eq!(closed["total"], 0, "{closed}");
    let merged = search(&env.base, &env.owner, "q=qneedle&type=prs&state=merged").await;
    assert_eq!(merged["total"], 0, "{merged}");
}

#[tokio::test]
async fn a_pull_request_and_an_issue_with_the_same_number_are_not_confused() {
    let env = env().await;
    create_repo_with_branch(&env, "feature-one").await;
    let issue = create_issue(&env, &env.owner, "qalpha", "qneedle issue one").await;
    assert_eq!(issue["number"], 1);

    let created = reqwest::Client::new()
        .post(format!("{}/api/v1/repos/q-owner/qalpha/pulls", env.base))
        .bearer_auth(&env.owner)
        .json(&serde_json::json!({
            "title": "qneedle pull one",
            "body": "qneedle body",
            "head": "feature-one",
            "base": "main"
        }))
        .send()
        .await
        .expect("create pull");
    assert!(created.status().is_success());
    let pull: Value = created.json().await.unwrap();
    assert_eq!(pull["number"], 1, "both start at 1 in their own sequence");

    let issues = search(&env.base, &env.owner, "q=qneedle&type=issues").await;
    assert_eq!(issues["results"][0]["result_type"], "issue");
    assert_eq!(issues["results"][0]["number"], 1);
    let pulls = search(&env.base, &env.owner, "q=qneedle&type=prs").await;
    assert_eq!(pulls["results"][0]["result_type"], "pull");
    assert_eq!(pulls["results"][0]["number"], 1);
    // Both are #1 in their own sequence, so the number alone cannot tell them
    // apart: the result_type and the table they came from must.
    assert_ne!(
        issues["results"][0]["result_type"],
        pulls["results"][0]["result_type"]
    );
}

#[tokio::test]
async fn an_author_filter_hides_what_the_caller_cannot_read() {
    let env = env().await;
    create_repo(&env, &env.owner, "qsecret", true).await;
    create_issue(&env, &env.owner, "qsecret", "qneedle secret one").await;

    let outsider = search(
        &env.base,
        &env.other,
        "q=qneedle&type=issues&author=q-owner",
    )
    .await;
    assert!(
        titles(&outsider).is_empty(),
        "a filter must not reveal a private repository's rows: {outsider}"
    );
    assert_eq!(outsider["total"], 0, "total is post-visibility: {outsider}");

    let owner = search(
        &env.base,
        &env.owner,
        "q=qneedle&type=issues&author=q-owner",
    )
    .await;
    assert_eq!(titles(&owner), vec!["qneedle secret one"]);
}

#[tokio::test]
async fn an_anonymous_caller_cannot_use_author_to_probe_private_rows() {
    let env = env().await;
    create_repo(&env, &env.owner, "qsecret", true).await;
    create_issue(&env, &env.owner, "qsecret", "qneedle secret two").await;
    let (status, body) = search_raw(&env.base, None, "q=qneedle&type=issues&author=q-owner").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["total"], 0, "{body}");
    assert!(titles(&body).is_empty(), "{body}");
}
