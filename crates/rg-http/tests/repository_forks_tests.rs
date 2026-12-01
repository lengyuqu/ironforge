mod common;

use common::{create_repo, register_full, spawn_test_app_on_env_db};
use rg_db::{
    entities::{repo_collaborator, repository},
    ops::{org_ops, repo_collaborator_ops, repo_ops},
};
use sea_orm::Set;
use serde_json::Value;

#[tokio::test]
async fn fork_rows_and_totals_follow_the_viewers_repository_grants() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (origin, origin_owner) =
        register_full(&base, "origin-owner", "origin-owner@example.com").await;
    let (forker, forker_id) = register_full(&base, "fork-maker", "fork-maker@example.com").await;
    let (reader, reader_id) = register_full(&base, "fork-reader", "fork-reader@example.com").await;
    let repo_id = create_repo(&base, &origin, "upstream").await;
    let org = org_ops::create_org(&db, "fork-namespace", None, None, forker_id, "public")
        .await
        .unwrap();
    org_ops::add_org_member(&db, org.id, reader_id, "member")
        .await
        .unwrap();

    let timestamp = chrono::Utc::now();
    let fork = |name: &str, is_private, org_id, deleted: bool| repository::ActiveModel {
        owner_id: Set(forker_id),
        name: Set(name.to_string()),
        is_private: Set(is_private),
        default_branch: Set("main".to_string()),
        stars_count: Set(0),
        forks_count: Set(0),
        org_id: Set(org_id),
        created_at: Set(timestamp),
        updated_at: Set(timestamp),
        deleted_at: Set(deleted.then_some(timestamp)),
        origin_repo_id: Set(Some(repo_id)),
        ..Default::default()
    };
    repo_ops::create(&db, fork("public-copy", false, None, false))
        .await
        .unwrap();
    let shared = repo_ops::create(&db, fork("shared-copy", true, None, false))
        .await
        .unwrap();
    repo_ops::create(&db, fork("org-copy", true, Some(org.id), false))
        .await
        .unwrap();
    repo_ops::create(&db, fork("personal-copy", true, None, false))
        .await
        .unwrap();
    repo_ops::create(&db, fork("archived-copy", false, None, true))
        .await
        .unwrap();

    let grant = |user_id| repo_collaborator::ActiveModel {
        repo_id: Set(shared.id),
        user_id: Set(user_id),
        permission: Set("read".to_string()),
        created_at: Set(timestamp),
        ..Default::default()
    };
    repo_collaborator_ops::create(&db, grant(reader_id))
        .await
        .unwrap();

    let url = format!("{base}/api/v1/repos/origin-owner/upstream/forks");
    let client = reqwest::Client::new();
    for token in [None, Some(&origin)] {
        let mut request = client.get(&url);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let body: Value = request
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["pagination"]["total"], 1);
        assert_eq!(body["data"].as_array().unwrap().len(), 1);
        assert_eq!(body["data"][0]["owner_name"], "fork-maker");
        assert_eq!(body["data"][0]["name"], "public-copy");
        assert_eq!(body["data"][0]["origin_repo_id"], repo_id);
    }

    for (page, namespace, name) in [
        (1, "fork-maker", "public-copy"),
        (2, "fork-maker", "shared-copy"),
        (3, "fork-namespace", "org-copy"),
    ] {
        let body: Value = client
            .get(&url)
            .query(&[("page", page), ("per_page", 1)])
            .bearer_auth(&reader)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["pagination"]["total"], 3);
        assert_eq!(body["data"].as_array().unwrap().len(), 1);
        assert_eq!(body["data"][0]["owner_name"], namespace);
        assert_eq!(body["data"][0]["name"], name);
    }
    let maker: Value = client
        .get(&url)
        .bearer_auth(&forker)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(maker["pagination"]["total"], 4);
    assert_eq!(maker["data"][3]["name"], "personal-copy");

    let agent = rg_core::agent::create_agent(&db, origin_owner, "fork-reader", None)
        .await
        .unwrap();
    repo_collaborator_ops::create(&db, grant(agent.id))
        .await
        .unwrap();
    let (_, total) = rg_core::repo::service::list_forks(&db, repo_id, Some(agent.id), 0, 20)
        .await
        .unwrap();
    assert_eq!(total, 1);
    repo_collaborator_ops::create(&db, grant(origin_owner))
        .await
        .unwrap();
    let (rows, total) = rg_core::repo::service::list_forks(&db, repo_id, Some(agent.id), 0, 20)
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(rows[1].repository.id, shared.id);
}
