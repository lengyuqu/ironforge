//! CI triage server filters: `commit` is an exact SHA and `workflow` matches
//! the recorded stable workflow id, both applied before pagination; pipeline
//! responses always serialize `workflow_id` (null when unattributed).

mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::StatusCode;
use rg_db::ops::pipeline_ops;
use serde_json::{json, Value};

async fn create_private_repo(base: &str, token: &str, name: &str) -> i64 {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "is_private": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
}

async fn seed_pipeline(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    sha: &str,
    reference: &str,
    status: &str,
    trigger: &str,
    workflow_id: Option<&str>,
) -> i64 {
    let run = pipeline_ops::create_pipeline(db, repo_id, sha, reference, trigger, None)
        .await
        .unwrap();
    if let Some(workflow) = workflow_id {
        pipeline_ops::set_pipeline_workflow_id(db, run.id, workflow)
            .await
            .unwrap();
    }
    use rg_db::entities::pipeline;
    use rg_db::sea_orm::{sea_query::Expr, ColumnTrait, EntityTrait, QueryFilter};
    pipeline::Entity::update_many()
        .filter(pipeline::Column::Id.eq(run.id))
        .col_expr(pipeline::Column::Status, Expr::value(status))
        .exec(db)
        .await
        .unwrap();
    run.id
}

#[tokio::test]
async fn pipeline_commit_and_workflow_filters_apply_before_pagination() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner, _) = register_full(&base, "triage-owner", "triage-owner@example.test").await;
    let (reader, _) = register_full(&base, "triage-reader", "triage-reader@example.test").await;
    let repo_id = create_private_repo(&base, &owner, "triage-runs").await;
    let other_repo_id = create_private_repo(&base, &owner, "triage-other").await;
    let sha_a = "a".repeat(40);
    let sha_b = "b".repeat(40);
    let release = ".gitea/workflows/release.yml";
    let other = ".gitea/workflows/build.yml";

    // Same branch, newer commit B; only commit A is asked for.
    let a_old = seed_pipeline(
        &db,
        repo_id,
        &sha_a,
        "refs/heads/main",
        "failed",
        "workflow_dispatch",
        Some(release),
    )
    .await;
    let a_push = seed_pipeline(
        &db,
        repo_id,
        &sha_a,
        "refs/heads/main",
        "success",
        "push",
        None,
    )
    .await;
    let b_new = seed_pipeline(
        &db,
        repo_id,
        &sha_b,
        "refs/heads/main",
        "failed",
        "push",
        None,
    )
    .await;
    let a_other_wf = seed_pipeline(
        &db,
        repo_id,
        &sha_a,
        "refs/heads/main",
        "failed",
        "workflow_dispatch",
        Some(other),
    )
    .await;
    let _foreign = seed_pipeline(
        &db,
        other_repo_id,
        &sha_a,
        "refs/heads/main",
        "failed",
        "workflow_dispatch",
        Some(release),
    )
    .await;

    let url = format!("{base}/api/v1/repos/triage-owner/triage-runs/pipelines");
    let client = reqwest::Client::new();

    // Exact SHA: all runs of A, never B (even though B is the same branch).
    let body: Value = client
        .get(&url)
        .bearer_auth(&owner)
        .query(&[("commit", sha_a.as_str()), ("per_page", "2"), ("page", "1")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["pagination"]["total"], 3);
    assert_eq!(body["data"].as_array().unwrap().len(), 2);
    let first_ids: Vec<i64> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(first_ids.len(), 2);
    for row in body["data"].as_array().unwrap() {
        assert_eq!(row["commit_sha"], sha_a);
    }
    assert!(!first_ids.contains(&b_new));
    // Every response row carries the field so clients can detect old servers.
    assert!(body["data"][0]
        .as_object()
        .unwrap()
        .contains_key("workflow_id"));

    let page2: Value = client
        .get(&url)
        .bearer_auth(&owner)
        .query(&[("commit", sha_a.as_str()), ("per_page", "2"), ("page", "2")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page2["pagination"]["total"], 3);
    let mut all_ids = first_ids;
    all_ids.extend(
        page2["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_i64().unwrap()),
    );
    all_ids.sort_unstable();
    let mut expected = vec![a_old, a_push, a_other_wf];
    expected.sort_unstable();
    assert_eq!(all_ids, expected);

    // Workflow filter: stable id only, total reflects the filter before paging.
    let body: Value = client
        .get(&url)
        .bearer_auth(&owner)
        .query(&[("workflow", release), ("per_page", "1")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["pagination"]["total"], 1);
    assert_eq!(body["data"][0]["id"], a_old);
    assert_eq!(body["data"][0]["workflow_id"], release);

    // Combined filters intersect.
    let body: Value = client
        .get(&url)
        .bearer_auth(&owner)
        .query(&[
            ("commit", sha_a.as_str()),
            ("workflow", other),
            ("status", "failed"),
            ("trigger", "workflow_dispatch"),
        ])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["pagination"]["total"], 1);
    assert_eq!(body["data"][0]["id"], a_other_wf);

    // A workflow never attributed to a run yields an empty filtered page.
    let body: Value = client
        .get(&url)
        .bearer_auth(&owner)
        .query(&[("workflow", ".gitea/workflows/absent.yml")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["pagination"]["total"], 0);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);

    // Private repo: unauthenticated and unrelated users stay locked out.
    for request in [
        client.get(&url).query(&[("commit", sha_a.as_str())]),
        client
            .get(&url)
            .bearer_auth(&reader)
            .query(&[("workflow", release)]),
    ] {
        let response = request.send().await.unwrap();
        assert!(matches!(response.status().as_u16(), 401 | 403));
    }
}

#[tokio::test]
async fn pipeline_detail_reports_workflow_id_field() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (owner, _) = register_full(&base, "triage-detail", "triage-detail@example.test").await;
    let repo_id = create_private_repo(&base, &owner, "triage-detail").await;
    let sha = "c".repeat(40);
    let pipeline_id = seed_pipeline(
        &db,
        repo_id,
        &sha,
        "refs/heads/main",
        "success",
        "workflow_dispatch",
        Some(".gitea/workflows/release.yml"),
    )
    .await;
    let detail: Value = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/repos/triage-detail/triage-detail/pipelines/{pipeline_id}"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        detail["pipeline"]["workflow_id"],
        ".gitea/workflows/release.yml"
    );

    let unattributed = seed_pipeline(
        &db,
        repo_id,
        &sha,
        "refs/heads/main",
        "success",
        "push",
        None,
    )
    .await;
    let detail: Value = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/repos/triage-detail/triage-detail/pipelines/{unattributed}"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(detail["pipeline"]
        .as_object()
        .unwrap()
        .contains_key("workflow_id"));
    assert!(detail["pipeline"]["workflow_id"].is_null());
}
