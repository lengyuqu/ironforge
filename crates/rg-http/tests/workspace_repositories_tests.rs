mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, RequestBuilder, StatusCode};
use rg_db::ops::{org_ops, repo_ops, repo_star_ops, repo_watch_ops};
use serde_json::{json, Value};

async fn read(request: RequestBuilder) -> Value {
    request
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn saved_repositories_filter_visibility_and_relationships_before_paging() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner, owner_id) = register_full(&base, "saved-owner", "saved-owner@example.test").await;
    let (viewer, viewer_id) =
        register_full(&base, "saved-viewer", "saved-viewer@example.test").await;
    let client = Client::new();
    let repo_request = |name: &str, private, org: Option<&str>| {
        client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name":name, "is_private":private, "org":org}))
    };
    let org = org_ops::create_org(&db, "saved-team", None, None, owner_id, "public")
        .await
        .unwrap();
    org_ops::add_org_member(&db, org.id, viewer_id, "member")
        .await
        .unwrap();
    let starred = read(repo_request("public-star", false, None)).await["id"]
        .as_i64()
        .unwrap();
    let followed = read(repo_request("public-watch", false, None)).await["id"]
        .as_i64()
        .unwrap();
    let team_repo = read(repo_request("contract", true, Some("saved-team"))).await["id"]
        .as_i64()
        .unwrap();
    let hidden = read(repo_request("former-access", true, None)).await["id"]
        .as_i64()
        .unwrap();
    let retired = read(repo_request("retired", false, None)).await["id"]
        .as_i64()
        .unwrap();
    let ignored = read(repo_request("muted", false, None)).await["id"]
        .as_i64()
        .unwrap();
    let other = read(repo_request("other-owners-saving", false, None)).await["id"]
        .as_i64()
        .unwrap();
    for id in [starred, team_repo, hidden, retired] {
        repo_star_ops::toggle_star(&db, viewer_id, id)
            .await
            .unwrap();
    }
    for id in [followed, team_repo, hidden, retired] {
        repo_watch_ops::set_watch_state(&db, viewer_id, id, "watching")
            .await
            .unwrap();
    }
    repo_watch_ops::set_watch_state(&db, viewer_id, ignored, "ignoring")
        .await
        .unwrap();
    repo_star_ops::toggle_star(&db, owner_id, other)
        .await
        .unwrap();
    repo_watch_ops::set_watch_state(&db, owner_id, other, "watching")
        .await
        .unwrap();
    repo_ops::soft_delete(&db, retired).await.unwrap();

    let url = format!("{base}/api/v1/users/me/repositories");
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let list = |query: &str| client.get(format!("{url}?{query}")).bearer_auth(&viewer);
    let first = read(list("per_page=1")).await;
    let second = read(list("per_page=1&page=2")).await;
    assert_eq!(first["pagination"]["total"], 2);
    assert_eq!(second["pagination"]["total"], 2);
    let mut ids = [
        first["data"][0]["id"].as_i64().unwrap(),
        second["data"][0]["id"].as_i64().unwrap(),
    ];
    ids.sort_unstable();
    assert_eq!(ids, [starred, team_repo]);

    let watching = read(list("collection=watching")).await;
    assert_eq!(watching["pagination"]["total"], 2);
    let mut ids: Vec<_> = watching["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_i64().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, [followed, team_repo]);
    let searched = read(list("collection=watching&q=SAVED-TEAM%2FCONTRACT")).await;
    assert_eq!(searched["pagination"]["total"], 1);
    assert_eq!(searched["data"][0]["namespace"], "saved-team");
    assert_eq!(searched["data"][0]["is_private"], true);
    assert_eq!(read(list("q=%25")).await["pagination"]["total"], 0);

    let limited = read(
        client
            .post(format!("{base}/api/v1/users/tokens"))
            .bearer_auth(&viewer)
            .json(&json!({
                "name":"only-one-repo", "scopes":"repo:read", "repos":["saved-owner/public-star"]
            })),
    )
    .await;
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(limited["token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}
