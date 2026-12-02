mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, StatusCode};
use rg_db::{
    entities::{issue, repo_collaborator},
    ops::{milestone_ops, org_ops, repo_collaborator_ops, repo_ops, repo_watch_ops},
};
use sea_orm::{sea_query::Expr, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{json, Value};

async fn create_repo(
    client: &Client,
    base: &str,
    token: &str,
    name: &str,
    private: bool,
    org: Option<&str>,
) -> i64 {
    let response = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({ "name": name, "is_private": private, "org": org }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn workspace_milestones_filter_readable_relationships_before_paging() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner, owner_id) =
        register_full(&base, "milestone-owner", "milestone-owner@example.test").await;
    let (viewer, viewer_id) =
        register_full(&base, "milestone-viewer", "milestone-viewer@example.test").await;
    let client = Client::new();
    let watches = create_repo(&client, &base, &owner, "watched", false, None).await;
    let private = create_repo(&client, &base, &owner, "stale-watch", true, None).await;
    let collab = create_repo(&client, &base, &owner, "collaboration", true, None).await;
    create_repo(&client, &base, &owner, "unrelated", false, None).await;
    let deleted = create_repo(&client, &base, &viewer, "retired", false, None).await;
    create_repo(&client, &base, &viewer, "personal", true, None).await;
    let org = org_ops::create_org(&db, "milestone-org", None, None, owner_id, "public")
        .await
        .unwrap();
    org_ops::add_org_member(&db, org.id, viewer_id, "member")
        .await
        .unwrap();
    create_repo(
        &client,
        &base,
        &owner,
        "team-repo",
        true,
        Some("milestone-org"),
    )
    .await;
    for repo in [watches, private] {
        repo_watch_ops::set_watch_state(&db, viewer_id, repo, "watching")
            .await
            .unwrap();
    }
    let grant = |repo_id, user_id| repo_collaborator::ActiveModel {
        repo_id: Set(repo_id),
        user_id: Set(user_id),
        permission: Set("read".to_string()),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    };
    repo_collaborator_ops::create(&db, grant(collab, viewer_id))
        .await
        .unwrap();

    let mut personal = 0;
    for (repo, token, title, state, due_date) in [
        (
            "milestone-owner/watched",
            &owner,
            "Watched milestone",
            "open",
            None,
        ),
        (
            "milestone-owner/watched",
            &owner,
            "Closed milestone",
            "closed",
            None,
        ),
        (
            "milestone-owner/stale-watch",
            &owner,
            "Former private watch",
            "open",
            None,
        ),
        (
            "milestone-owner/collaboration",
            &owner,
            "Collaboration milestone",
            "open",
            None,
        ),
        (
            "milestone-owner/unrelated",
            &owner,
            "Unrelated milestone",
            "open",
            None,
        ),
        (
            "milestone-viewer/retired",
            &viewer,
            "Deleted repository milestone",
            "open",
            None,
        ),
        (
            "milestone-viewer/personal",
            &viewer,
            "Personal milestone",
            "open",
            Some("2026-03-01T00:00:00Z"),
        ),
        (
            "milestone-org/team-repo",
            &owner,
            "Organization milestone",
            "open",
            Some("2026-02-01T00:00:00Z"),
        ),
    ] {
        let response = client
            .post(format!("{base}/api/v1/repos/{repo}/milestones"))
            .bearer_auth(token)
            .json(&json!({ "title": title, "state": state, "due_date": due_date }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED, "{repo}");
        if repo.ends_with("/personal") {
            personal = response.json::<Value>().await.unwrap()["id"]
                .as_i64()
                .unwrap();
        }
    }
    repo_ops::soft_delete(&db, deleted).await.unwrap();
    for title in ["Active issue", "Retired issue"] {
        let response = client
            .post(format!(
                "{base}/api/v1/repos/milestone-viewer/personal/issues"
            ))
            .bearer_auth(&viewer)
            .json(&json!({ "title": title, "milestone_id": personal }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        if title == "Retired issue" {
            let id = response.json::<Value>().await.unwrap()["id"]
                .as_i64()
                .unwrap();
            issue::Entity::update_many()
                .filter(issue::Column::Id.eq(id))
                .col_expr(issue::Column::DeletedAt, Expr::value(chrono::Utc::now()))
                .exec(&db)
                .await
                .unwrap();
        }
    }

    let endpoint = format!("{base}/api/v1/users/me/milestones");
    assert_eq!(
        client.get(&endpoint).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let list = |query: &str| {
        client
            .get(format!("{endpoint}{query}"))
            .bearer_auth(&viewer)
    };
    let first: Value = list("?per_page=2")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["pagination"]["total"], 4);
    assert_eq!(first["data"][0]["title"], "Organization milestone");
    assert_eq!(first["data"][0]["namespace"], "milestone-org");
    assert_eq!(first["data"][1]["title"], "Personal milestone");
    assert_eq!(first["data"][1]["open_issues"], 1);
    let second: Value = list("?per_page=2&page=2")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["data"][0]["title"], "Collaboration milestone");
    assert_eq!(second["data"][1]["title"], "Watched milestone");
    let closed: Value = list("?state=closed")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(closed["pagination"]["total"], 1);
    assert_eq!(closed["data"][0]["title"], "Closed milestone");
    let searched: Value = list("?state=all&q=MILESTONE-ORG%2Fteam-repo")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(searched["pagination"]["total"], 1);
    assert_eq!(searched["data"][0]["repository"], "team-repo");

    let agent = rg_core::agent::create_agent(&db, viewer_id, "milestone-viewer", None)
        .await
        .unwrap();
    repo_collaborator_ops::create(&db, grant(private, agent.id))
        .await
        .unwrap();
    let readers = rg_core::repo::service::private_repo_readers(&db, Some(agent.id))
        .await
        .unwrap();
    let (milestones, total) =
        milestone_ops::list_workspace_milestones(&db, agent.id, &readers, None, None, 0, 20)
            .await
            .unwrap();
    assert_eq!(total, 0);
    assert!(milestones.is_empty());
}
