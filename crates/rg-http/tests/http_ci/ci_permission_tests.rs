use crate::common;

use common::{register_full, spawn_test_app_with_db};

async fn create_private_repo(base: &str, token: &str, name: &str) -> i64 {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/api/v1/repos", base))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "name": name,
            "is_private": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create private repo failed");
    resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn private_pipeline_list_requires_read_access() {
    let (base, db) = spawn_test_app_with_db().await;
    let client = reqwest::Client::new();
    let (owner_token, _owner_id) = register_full(&base, "ci_owner", "ci_owner@example.com").await;
    let (other_token, _other_id) = register_full(&base, "ci_other", "ci_other@example.com").await;
    let repo_id = create_private_repo(&base, &owner_token, "private-ci").await;

    rg_db::ops::pipeline_ops::create_pipeline(
        &db,
        repo_id,
        "0123456789012345678901234567890123456789",
        "refs/heads/main",
        "manual",
        None,
    )
    .await
    .unwrap();

    let anon_resp = client
        .get(format!(
            "{}/api/v1/repos/ci_owner/private-ci/pipelines",
            base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(anon_resp.status(), 401);

    let other_resp = client
        .get(format!(
            "{}/api/v1/repos/ci_owner/private-ci/pipelines",
            base
        ))
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert_eq!(other_resp.status(), 403);

    let owner_resp = client
        .get(format!(
            "{}/api/v1/repos/ci_owner/private-ci/pipelines",
            base
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_resp.status(), 200);
    let body: serde_json::Value = owner_resp.json().await.unwrap();
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn cancel_pipeline_requires_write_access() {
    let (base, db) = spawn_test_app_with_db().await;
    let client = reqwest::Client::new();
    let (owner_token, _owner_id) =
        register_full(&base, "ci_cancel_owner", "ci_cancel_owner@example.com").await;
    let (other_token, _other_id) =
        register_full(&base, "ci_cancel_other", "ci_cancel_other@example.com").await;
    let repo_id = create_private_repo(&base, &owner_token, "private-cancel").await;

    let pipeline = rg_db::ops::pipeline_ops::create_pipeline(
        &db,
        repo_id,
        "abcdefabcdefabcdefabcdefabcdefabcdefabcd",
        "refs/heads/main",
        "manual",
        None,
    )
    .await
    .unwrap();

    let other_resp = client
        .post(format!(
            "{}/api/v1/repos/ci_cancel_owner/private-cancel/pipelines/{}/cancel",
            base, pipeline.id
        ))
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert_eq!(other_resp.status(), 403);

    let owner_resp = client
        .post(format!(
            "{}/api/v1/repos/ci_cancel_owner/private-cancel/pipelines/{}/cancel",
            base, pipeline.id
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_resp.status(), 200);
}

#[tokio::test]
async fn manual_job_play_requires_write_access_and_is_atomic() {
    let (base, db) = spawn_test_app_with_db().await;
    let client = reqwest::Client::new();
    let (owner_token, _owner_id) =
        register_full(&base, "ci_play_owner", "ci_play_owner@example.com").await;
    let (other_token, _other_id) =
        register_full(&base, "ci_play_other", "ci_play_other@example.com").await;
    let repo_id = create_private_repo(&base, &owner_token, "private-play").await;
    let pipeline = rg_db::ops::pipeline_ops::create_pipeline(
        &db,
        repo_id,
        "abcdefabcdefabcdefabcdefabcdefabcdefabcd",
        "refs/heads/main",
        "push",
        None,
    )
    .await
    .unwrap();
    let stage = rg_db::ops::pipeline_ops::create_stage(&db, pipeline.id, "deploy", 0)
        .await
        .unwrap();
    let job = rg_db::ops::pipeline_ops::create_job(
        &db,
        stage.id,
        "production",
        "echo deploy",
        None,
        None,
        None,
        None,
        None,
        false,
        None,
        Some("manual"),
        None,
        None,
    )
    .await
    .unwrap();
    rg_db::ops::pipeline_ops::update_stage_status(&db, stage.id, "manual", None, None)
        .await
        .unwrap();
    rg_db::ops::pipeline_ops::update_pipeline_status(&db, pipeline.id, "manual", None, None)
        .await
        .unwrap();
    let url = format!(
        "{base}/api/v1/repos/ci_play_owner/private-play/pipelines/{}/jobs/{}/play",
        pipeline.id, job.id
    );

    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&other_token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        rg_db::ops::pipeline_ops::get_job(&db, job.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
}

#[tokio::test]
async fn protected_environment_requires_authorized_approval_before_release() {
    let (base, db) = spawn_test_app_with_db().await;
    let client = reqwest::Client::new();
    let (owner_token, _owner_id) = register_full(&base, "env_owner", "env_owner@example.com").await;
    let (other_token, _other_id) = register_full(&base, "env_other", "env_other@example.com").await;
    let repo_id = create_private_repo(&base, &owner_token, "protected-deploy").await;
    let environment_response = client
        .post(format!(
            "{base}/api/v1/repos/env_owner/protected-deploy/actions/environments"
        ))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({
            "name": "production",
            "protected": true,
            "required_approvals": 1,
            "allowed_approver_ids": []
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(environment_response.status(), 201);
    let environment_id = environment_response
        .json::<serde_json::Value>()
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let environment = rg_db::ops::ci_environment_ops::find_by_id(&db, environment_id)
        .await
        .unwrap()
        .unwrap();
    let pipeline = rg_db::ops::pipeline_ops::create_pipeline(
        &db,
        repo_id,
        "abcdefabcdefabcdefabcdefabcdefabcdefabcd",
        "refs/heads/main",
        "push",
        None,
    )
    .await
    .unwrap();
    let stage = rg_db::ops::pipeline_ops::create_stage(&db, pipeline.id, "deploy", 0)
        .await
        .unwrap();
    let job = rg_db::ops::pipeline_ops::create_job(
        &db,
        stage.id,
        "production",
        "echo deploy",
        None,
        None,
        None,
        None,
        None,
        false,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    rg_db::ops::ci_environment_ops::attach_job(&db, job.id, Some(&environment), "production")
        .await
        .unwrap();
    assert!(
        rg_db::ops::pipeline_ops::try_pause_stage_at_manual(&db, stage.id)
            .await
            .unwrap()
    );
    let approve_url = format!(
        "{base}/api/v1/repos/env_owner/protected-deploy/pipelines/{}/jobs/{}/approve",
        pipeline.id, job.id
    );

    assert_eq!(
        client
            .post(&approve_url)
            .bearer_auth(&other_token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let approved = client
        .post(&approve_url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(approved.status(), 200);
    assert!(
        approved.json::<serde_json::Value>().await.unwrap()["released"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(
        rg_db::ops::pipeline_ops::get_job(&db, job.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    assert_eq!(
        client
            .delete(format!(
                "{base}/api/v1/repos/env_owner/protected-deploy/actions/environments/{environment_id}"
            ))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
}

/// Regression: the external CI webhook only checked that the caller was logged
/// in. Any authenticated user could publish commit statuses for any repository
/// by name, forging CI results. It must require write access.
#[tokio::test]
async fn external_ci_webhook_requires_write_access() {
    let (base, _db) = spawn_test_app_with_db().await;
    let client = reqwest::Client::new();
    let (owner_token, _owner_id) =
        register_full(&base, "extci_owner", "extci_owner@example.com").await;
    let (other_token, _other_id) =
        register_full(&base, "extci_other", "extci_other@example.com").await;
    // `auto_init` gives the repository a commit for the status to name.
    let resp = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "external-ci", "is_private": true, "auto_init": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create the repository");

    // The status names a commit of the repository: an id it does not have is
    // refused now, so this test would otherwise be measuring that refusal
    // rather than the write-access check it is about.
    let log: serde_json::Value = client
        .get(format!(
            "{base}/api/v1/repos/extci_owner/external-ci/log?limit=1"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sha = log["commits"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(|commit| commit["sha"].as_str())
        .expect("the repository has an initial commit")
        .to_string();

    let payload = serde_json::json!({
        "sha": sha,
        "context": "jenkins/forge",
        "state": "success",
        "description": "forged"
    });
    let url = format!("{base}/api/v1/repos/extci_owner/external-ci/webhooks/external/ci");

    // Anonymous callers cannot publish statuses.
    let anon = client.post(&url).json(&payload).send().await.unwrap();
    assert_eq!(
        anon.status(),
        401,
        "anonymous webhook call must be rejected"
    );

    // A logged-in non-collaborator cannot either.
    let other = client
        .post(&url)
        .bearer_auth(&other_token)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(
        other.status(),
        403,
        "a non-collaborator must not publish commit statuses, got {}: {}",
        other.status(),
        other.text().await.unwrap_or_default()
    );

    // The owner still can.
    let owner = client
        .post(&url)
        .bearer_auth(&owner_token)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(
        owner.status(),
        200,
        "the repository owner must still publish statuses, got {}",
        owner.status()
    );
}
