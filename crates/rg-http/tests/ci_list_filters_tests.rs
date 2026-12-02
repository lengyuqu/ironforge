mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::StatusCode;
use rg_db::{entities::pipeline, ops::pipeline_ops};
use sea_orm::{sea_query::Expr, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

#[tokio::test]
async fn pipeline_filters_scope_refs_and_count_before_pagination() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner, owner_id) =
        register_full(&base, "ci-filter-owner", "ci-filter-owner@example.test").await;
    let (other, _) = register_full(&base, "ci-filter-peer", "ci-filter-peer@example.test").await;
    let client = reqwest::Client::new();
    let mut repositories = Vec::new();
    for name in ["private-runs", "another-repository"] {
        let response = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({ "name": name, "is_private": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        repositories.push(
            response.json::<Value>().await.unwrap()["id"]
                .as_i64()
                .unwrap(),
        );
    }
    let (repo_id, other_repo_id) = (repositories[0], repositories[1]);
    let timestamp = "2026-01-02T03:04:00Z"
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap()
        .naive_utc();
    let mut ids = Vec::new();
    for (repo, name, trigger, status) in [
        (repo_id, "refs/heads/feature/ship+qa", "manual", "failed"),
        (repo_id, "feature/ship+qa", "manual", "error"),
        (repo_id, "refs/heads/Feature/ship+qa", "manual", "failed"),
        (repo_id, "refs/tags/feature/ship+qa", "manual", "failed"),
        (repo_id, "refs/heads/feature/ship+qa", "push", "failed"),
        (repo_id, "refs/heads/feature/ship+qa", "manual", "success"),
        (
            other_repo_id,
            "refs/heads/feature/ship+qa",
            "manual",
            "failed",
        ),
    ] {
        let run = pipeline_ops::create_pipeline(
            &db,
            repo,
            &"a".repeat(40),
            name,
            trigger,
            Some(owner_id),
        )
        .await
        .unwrap();
        pipeline::Entity::update_many()
            .filter(pipeline::Column::Id.eq(run.id))
            .col_expr(pipeline::Column::Status, Expr::value(status))
            .col_expr(pipeline::Column::CreatedAt, Expr::value(timestamp))
            .exec(&db)
            .await
            .unwrap();
        ids.push(run.id);
    }

    let url = format!("{base}/api/v1/repos/ci-filter-owner/private-runs/pipelines");
    for request in [client.get(&url), client.get(&url).bearer_auth(other)] {
        let response = request.query(&[("status", "failed")]).send().await.unwrap();
        assert!(matches!(response.status().as_u16(), 401 | 403));
    }
    for (reference, page, count, expected) in [
        ("feature/ship+qa", "1", 2, ids[1]),
        ("feature/ship+qa", "2", 2, ids[0]),
        ("refs/heads/feature/ship+qa", "1", 1, ids[0]),
        ("refs/tags/feature/ship+qa", "1", 1, ids[3]),
    ] {
        let result: Value = client
            .get(&url)
            .bearer_auth(&owner)
            .query(&[
                ("status", "failed"),
                ("trigger", "manual"),
                ("ref", reference),
                ("page", page),
                ("per_page", "1"),
            ])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["pagination"]["total"], count);
        assert_eq!(result["data"].as_array().unwrap().len(), 1);
        assert_eq!(result["data"][0]["id"], expected);
    }
}
