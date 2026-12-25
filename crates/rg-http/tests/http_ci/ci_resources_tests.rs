use crate::common;

use common::{register_full, spawn_test_app_with_db};
use sea_orm::{ActiveModelTrait, Set};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

async fn create_repo(base: &str, token: &str, name: &str, private: bool) -> i64 {
    let response = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&json!({"name": name, "is_private": private}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    response.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

async fn add_writer(base: &str, owner_token: &str, owner: &str, repo: &str, username: &str) {
    let response = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/collaborators"))
        .bearer_auth(owner_token)
        .json(&json!({"username": username, "permission": "write"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
}

async fn assigned_job(
    db: &rg_db::DatabaseConnection,
    repo_id: i64,
    runner_id: i64,
    cache_key: Option<&str>,
) -> (i64, i64) {
    let pipeline = rg_db::ops::pipeline_ops::create_pipeline(
        db,
        repo_id,
        "1234567890123456789012345678901234567890",
        "refs/heads/main",
        "manual",
        None,
    )
    .await
    .unwrap();
    let stage = rg_db::ops::pipeline_ops::create_stage(db, pipeline.id, "test", 0)
        .await
        .unwrap();
    let job = rg_db::ops::pipeline_ops::create_job(
        db,
        stage.id,
        "build",
        "echo ok",
        None,
        None,
        None,
        cache_key,
        cache_key.map(|_| r#"["target"]"#),
        false,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    if runner_id > 0 {
        rg_db::ops::pipeline_ops::assign_job(db, job.id, runner_id)
            .await
            .unwrap();
    }
    (pipeline.id, job.id)
}

#[tokio::test]
async fn variables_crud_permissions_names_and_environment_scope() {
    let (base, _db) = spawn_test_app_with_db().await;
    let (owner_token, _) = register_full(&base, "var_owner", "var_owner@example.com").await;
    let (writer_token, _) = register_full(&base, "var_writer", "var_writer@example.com").await;
    let (other_token, _) = register_full(&base, "var_other", "var_other@example.com").await;
    create_repo(&base, &owner_token, "vars", true).await;
    add_writer(&base, &owner_token, "var_owner", "vars", "var_writer").await;
    let client = reqwest::Client::new();
    let base_url = format!("{base}/api/v1/repos/var_owner/vars/actions/variables");

    // Non-admin cannot write; other owner cannot read a private repo.
    let denied = client
        .put(format!("{base_url}/MODE"))
        .bearer_auth(&writer_token)
        .json(&json!({"value": "repo"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let other = client
        .get(&base_url)
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 403);

    // Invalid / reserved / oversized / NUL values are rejected.
    for (name, value) in [
        ("lowercase", json!("x")),
        ("CI_JOB_TOKEN", json!("x")),
        ("HOME", json!("x")),
        ("IRONFORGE_CI_OUTPUT_STEP", json!("x")),
        ("TOKEN", json!("x".repeat(65_537))),
        ("TOKEN", json!("a\u{0}b")),
    ] {
        let response = client
            .put(format!("{base_url}/{name}"))
            .bearer_auth(&owner_token)
            .json(&json!({"value": value}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{name}");
    }

    // Repository-wide and environment-scoped values coexist.
    for (name, value, environment) in [
        ("MODE", "repo", None),
        ("MODE", "prod", Some("production")),
        ("ONLY_REPO", "r", None),
        ("ONLY_ENV", "e", Some("production")),
    ] {
        let mut body = json!({"value": value});
        if let Some(environment) = environment {
            body["environment"] = json!(environment);
        }
        let response = client
            .put(format!("{base_url}/{name}"))
            .bearer_auth(&owner_token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201, "{name} {environment:?}");
        let payload: Value = response.json().await.unwrap();
        assert_eq!(payload["value"], value);
        assert_eq!(payload["environment"], json!(environment));
    }

    let all: Vec<Value> = client
        .get(&base_url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all.len(), 4);
    let prod: Vec<Value> = client
        .get(format!("{base_url}?environment=production"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prod.len(), 2);
    let repo_only: Vec<Value> = client
        .get(format!("{base_url}?environment="))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repo_only.len(), 2);

    // get: default repository scope, explicit environment override.
    let repo_mode: Value = client
        .get(format!("{base_url}/MODE"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repo_mode["value"], "repo");
    assert_eq!(repo_mode["environment"], Value::Null);
    let env_mode: Value = client
        .get(format!("{base_url}/MODE?environment=production"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(env_mode["value"], "prod");
    assert_eq!(env_mode["environment"], "production");
    assert_eq!(
        client
            .get(format!("{base_url}/MISSING"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Updating keeps one row and overwrites the value.
    let updated = client
        .put(format!("{base_url}/MODE?environment=production"))
        .bearer_auth(&owner_token)
        .json(&json!({"value": "prod2", "environment": "production"}))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 201);
    let all: Vec<Value> = client
        .get(&base_url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all.len(), 4);

    // Delete needs admin and the right scope.
    assert_eq!(
        client
            .delete(format!("{base_url}/MODE?environment=production"))
            .bearer_auth(&writer_token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .delete(format!("{base_url}/MODE"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    // The environment value is still there.
    assert_eq!(
        client
            .get(format!("{base_url}/MODE?environment=production"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .delete(format!("{base_url}/MODE"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

#[tokio::test]
async fn poll_job_injects_scoped_variables_and_secrets_win() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner_token, _) = register_full(&base, "inject_owner", "inject@example.com").await;
    let (other_token, _) = register_full(&base, "inject_other", "inject2@example.com").await;
    let repo_id = create_repo(&base, &owner_token, "inject", true).await;
    let other_repo_id = create_repo(&base, &other_token, "other", true).await;
    let client = reqwest::Client::new();

    for (name, value, env) in [
        ("MODE", "repo", None),
        ("MODE", "prod", Some("production")),
        ("REPO_ONLY", "repo-value", None),
        ("ENV_ONLY", "env-value", Some("production")),
        ("DEPLOY_TOKEN", "variable-loses", None),
        ("OTHER_SCOPE", "dev-only", Some("development")),
    ] {
        let mut body = json!({"value": value});
        if let Some(env) = env {
            body["environment"] = json!(env);
        }
        let response = client
            .put(format!(
                "{base}/api/v1/repos/inject_owner/inject/actions/variables/{name}"
            ))
            .bearer_auth(&owner_token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 201);
    }
    // A variable in another repository must never reach this job either.
    let response = client
        .put(format!(
            "{base}/api/v1/repos/inject_other/other/actions/variables/MODE"
        ))
        .bearer_auth(&other_token)
        .json(&json!({"value": "cross-repo"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    // Secret with the same name wins over a variable of any scope.
    let response = client
        .put(format!(
            "{base}/api/v1/repos/inject_owner/inject/actions/secrets/DEPLOY_TOKEN"
        ))
        .bearer_auth(&owner_token)
        .json(&json!({"value": "secret-wins"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    assert_eq!(
        client
            .put(format!(
                "{base}/api/v1/repos/inject_other/other/actions/secrets/DEPLOY_TOKEN"
            ))
            .bearer_auth(&other_token)
            .json(&json!({"value": "other-secret"}))
            .send()
            .await
            .unwrap()
            .status(),
        201
    );

    let registered =
        rg_db::ops::runner_ops::register_runner(&db, "inject-runner", "[]", None, None, None)
            .await
            .unwrap();
    let other_runner =
        rg_db::ops::runner_ops::register_runner(&db, "other-runner", "[]", None, None, None)
            .await
            .unwrap();
    let _other_job = assigned_job(&db, other_repo_id, other_runner.runner.id, None).await;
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
    let stage = rg_db::ops::pipeline_ops::create_stage(&db, pipeline.id, "test", 0)
        .await
        .unwrap();
    let job = rg_db::ops::pipeline_ops::create_job(
        &db,
        stage.id,
        "build",
        "echo $$MODE",
        None,
        None,
        Some(r#"{"MODE":"job","JOB_ONLY":"job-value","DEPLOY_TOKEN":"job-loses"}"#),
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
    rg_db::ops::ci_environment_ops::attach_job(&db, job.id, None, "production")
        .await
        .unwrap();

    let polled = client
        .get(format!(
            "{base}/api/v1/runners/{}/jobs/poll?timeout=1",
            registered.runner.id
        ))
        .bearer_auth(&registered.token)
        .send()
        .await
        .unwrap();
    assert_eq!(polled.status(), 200);
    let body: Value = polled.json().await.unwrap();
    assert_eq!(body["job_id"].as_i64(), Some(job.id));
    let variables = &body["variables"];
    assert_eq!(
        variables["MODE"], "prod",
        "environment overrides repository and job config"
    );
    assert_eq!(variables["REPO_ONLY"], "repo-value");
    assert_eq!(variables["ENV_ONLY"], "env-value");
    assert_eq!(variables["JOB_ONLY"], "job-value");
    assert_eq!(
        variables["DEPLOY_TOKEN"], "secret-wins",
        "secret overrides variable"
    );
    assert_eq!(
        variables["OTHER_SCOPE"],
        Value::Null,
        "other environments stay out"
    );
    assert_eq!(variables["CI"], "true");
}

fn cache_hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

async fn upload_cache(
    client: &reqwest::Client,
    base: &str,
    runner_id: i64,
    runner_token: &str,
    job_id: i64,
    key: &str,
    body: &[u8],
) -> reqwest::StatusCode {
    client
        .put(format!(
            "{base}/api/v1/runners/{runner_id}/jobs/{job_id}/cache"
        ))
        .bearer_auth(runner_token)
        .header("x-cache-key", key)
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
        .status()
}

async fn download_cache(
    client: &reqwest::Client,
    base: &str,
    runner_id: i64,
    runner_token: &str,
    job_id: i64,
    key: &str,
) -> (reqwest::StatusCode, Vec<u8>) {
    let response = client
        .get(format!(
            "{base}/api/v1/runners/{runner_id}/jobs/{job_id}/cache"
        ))
        .bearer_auth(runner_token)
        .header("x-cache-key", key)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap().to_vec();
    (status, bytes)
}

#[tokio::test]
async fn cache_management_enforces_admin_repo_scope_and_reconciles_files() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner_token, _) = register_full(&base, "cache_owner", "cache@example.com").await;
    let (writer_token, _) = register_full(&base, "cache_writer", "cache2@example.com").await;
    let (other_token, _) = register_full(&base, "cache_other", "cache3@example.com").await;
    let repo_a = create_repo(&base, &owner_token, "cache-a", true).await;
    let repo_b = create_repo(&base, &owner_token, "cache-b", true).await;
    let repo_other = create_repo(&base, &other_token, "cache-other", true).await;
    add_writer(
        &base,
        &owner_token,
        "cache_owner",
        "cache-a",
        "cache_writer",
    )
    .await;

    let runner =
        rg_db::ops::runner_ops::register_runner(&db, "cache-runner", "[]", None, None, None)
            .await
            .unwrap();
    let (_pipeline_a, job_a) =
        assigned_job(&db, repo_a, runner.runner.id, Some("shared-key")).await;
    let (_pipeline_b, job_b) =
        assigned_job(&db, repo_b, runner.runner.id, Some("shared-key")).await;
    let (_pipeline_o, job_o) =
        assigned_job(&db, repo_other, runner.runner.id, Some("shared-key")).await;
    let client = reqwest::Client::new();

    // Same cache key in two repositories stays separate on disk and in metadata.
    assert_eq!(
        upload_cache(
            &client,
            &base,
            runner.runner.id,
            &runner.token,
            job_a,
            "shared-key",
            b"repo-a-cache"
        )
        .await,
        204
    );
    assert_eq!(
        upload_cache(
            &client,
            &base,
            runner.runner.id,
            &runner.token,
            job_b,
            "shared-key",
            b"repo-b-cache"
        )
        .await,
        204
    );
    assert_eq!(
        upload_cache(
            &client,
            &base,
            runner.runner.id,
            &runner.token,
            job_o,
            "shared-key",
            b"other-cache"
        )
        .await,
        204
    );
    let (status, bytes) = download_cache(
        &client,
        &base,
        runner.runner.id,
        &runner.token,
        job_b,
        "shared-key",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(bytes, b"repo-b-cache");

    let list_a_url = format!("{base}/api/v1/repos/cache_owner/cache-a/actions/caches");
    for token in [&writer_token, &other_token] {
        assert_eq!(
            client
                .get(&list_a_url)
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    // A runner token is not a user token and cannot manage caches.
    let runner_list = client
        .get(&list_a_url)
        .bearer_auth(&runner.token)
        .send()
        .await
        .unwrap();
    assert_eq!(runner_list.status(), 401);

    let listed: Vec<Value> = client
        .get(&list_a_url)
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let cache_id = listed[0]["id"].as_i64().unwrap();
    let inventory: Value = client
        .get(format!("{list_a_url}?inventory=true"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inventory["inventory_version"], 2);
    assert_eq!(inventory["repo_id"], repo_a);
    assert_eq!(inventory["entries"][0]["id"], cache_id);
    assert_eq!(inventory["entries"][0]["refs"], json!(["refs/heads/main"]));
    let unknown = rg_db::ops::ci_retention_ops::upsert_cache_entry(
        &db,
        repo_a,
        &cache_hash("legacy-unknown"),
        "/not-managed",
        1,
        7,
    )
    .await
    .unwrap();
    assert!(rg_db::ops::ci_retention_ops::cache_refs(&db, unknown.id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        client
            .delete(format!(
                "{list_a_url}/{}/ref-exclusive?ref=refs%2Fheads%2Fmain",
                unknown.id
            ))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        client
            .delete(format!(
                "{list_a_url}/{cache_id}/ref-exclusive?ref=refs%2Ftags%2Fmain"
            ))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    {
        let _guard =
            rg_db::ops::ci_retention_ops::lock_cache_key(repo_a, &cache_hash("shared-key")).await;
        rg_db::ops::ci_retention_ops::observe_cache_ref(&db, cache_id, "refs/heads/other", false)
            .await
            .unwrap();
    }
    assert_eq!(
        client
            .delete(format!(
                "{list_a_url}/{cache_id}/ref-exclusive?ref=refs%2Fheads%2Fmain"
            ))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        client
            .get(format!("{list_a_url}?inventory=true"))
            .bearer_auth(&writer_token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(listed[0]["key_hash"], cache_hash("shared-key"));
    assert_eq!(listed[0]["size"], 12);
    assert_eq!(
        listed[0]["key"],
        Value::Null,
        "the plaintext key is not stored or returned"
    );

    // Another repository owned by the same user cannot address cache_id.
    let cross_repo_delete = client
        .delete(format!(
            "{base}/api/v1/repos/cache_owner/cache-b/actions/caches/{cache_id}"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(cross_repo_delete.status(), 404);
    let cross_other_delete = client
        .delete(format!(
            "{base}/api/v1/repos/cache_owner/cache-a/actions/caches/{cache_id}"
        ))
        .bearer_auth(&other_token)
        .send()
        .await
        .unwrap();
    assert_eq!(cross_other_delete.status(), 403);
    let writer_delete = client
        .delete(format!(
            "{base}/api/v1/repos/cache_owner/cache-a/actions/caches/{cache_id}"
        ))
        .bearer_auth(&writer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(writer_delete.status(), 403);
    let runner_delete = client
        .delete(format!(
            "{base}/api/v1/repos/cache_owner/cache-a/actions/caches/{cache_id}"
        ))
        .bearer_auth(&runner.token)
        .send()
        .await
        .unwrap();
    assert_eq!(runner_delete.status(), 401);

    let entry =
        rg_db::ops::ci_retention_ops::find_cache_entry(&db, repo_a, &cache_hash("shared-key"))
            .await
            .unwrap()
            .unwrap();
    let entry_path = std::path::PathBuf::from(&entry.file_path);
    assert!(entry_path.exists());

    // Owner deletes only repo A's entry.
    let deleted = client
        .delete(format!(
            "{base}/api/v1/repos/cache_owner/cache-a/actions/caches/{cache_id}"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
    assert!(!entry_path.exists());
    assert!(
        rg_db::ops::ci_retention_ops::find_cache_entry(&db, repo_a, &cache_hash("shared-key"))
            .await
            .unwrap()
            .is_none()
    );
    let (status, _bytes) = download_cache(
        &client,
        &base,
        runner.runner.id,
        &runner.token,
        job_a,
        "shared-key",
    )
    .await;
    assert_eq!(status, 404);
    // Repo B's cache survived untouched.
    let (status, bytes) = download_cache(
        &client,
        &base,
        runner.runner.id,
        &runner.token,
        job_b,
        "shared-key",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(bytes, b"repo-b-cache");

    // Missing archive: list drops the stale row and reports nothing.
    let (status, _) = download_cache(
        &client,
        &base,
        runner.runner.id,
        &runner.token,
        job_b,
        "shared-key",
    )
    .await;
    assert_eq!(status, 200);
    let entry_b =
        rg_db::ops::ci_retention_ops::find_cache_entry(&db, repo_b, &cache_hash("shared-key"))
            .await
            .unwrap()
            .unwrap();
    std::fs::remove_file(&entry_b.file_path).unwrap();
    let listed_b: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/repos/cache_owner/cache-b/actions/caches"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed_b.is_empty());
    assert!(
        rg_db::ops::ci_retention_ops::find_cache_entry(&db, repo_b, &cache_hash("shared-key"))
            .await
            .unwrap()
            .is_none()
    );

    // Expired entries are cleaned with both archive and metadata.
    assert_eq!(
        upload_cache(
            &client,
            &base,
            runner.runner.id,
            &runner.token,
            job_b,
            "expiring",
            b"expire-me"
        )
        .await,
        204
    );
    let mut entry =
        rg_db::ops::ci_retention_ops::find_cache_entry(&db, repo_b, &cache_hash("expiring"))
            .await
            .unwrap()
            .unwrap();
    let expired_path = std::path::PathBuf::from(&entry.file_path);
    assert!(expired_path.exists());
    let mut active: rg_db::entities::ci_cache_entry::ActiveModel = entry.clone().into();
    active.expires_at = Set(chrono::Utc::now() - chrono::Duration::minutes(1));
    entry = active.update(&db).await.unwrap();
    let cleanup: Value = client
        .delete(format!(
            "{base}/api/v1/repos/cache_owner/cache-b/actions/retention/expired"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cleanup["caches_deleted"], 1);
    assert!(!expired_path.exists());
    assert!(
        rg_db::ops::ci_retention_ops::find_cache_entry_by_id(&db, entry.id)
            .await
            .unwrap()
            .is_none()
    );

    // Tampered metadata pointing outside managed storage is refused.
    assert_eq!(
        upload_cache(
            &client,
            &base,
            runner.runner.id,
            &runner.token,
            job_a,
            "tampered",
            b"tamper"
        )
        .await,
        204
    );
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), b"do-not-delete").unwrap();
    let tampered =
        rg_db::ops::ci_retention_ops::find_cache_entry(&db, repo_a, &cache_hash("tampered"))
            .await
            .unwrap()
            .unwrap();
    let mut active: rg_db::entities::ci_cache_entry::ActiveModel = tampered.into();
    active.file_path = Set(outside.path().to_string_lossy().to_string());
    let tampered = active.update(&db).await.unwrap();
    let refused = client
        .delete(format!(
            "{base}/api/v1/repos/cache_owner/cache-a/actions/caches/{}",
            tampered.id
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 500);
    assert_eq!(std::fs::read(outside.path()).unwrap(), b"do-not-delete");
}

#[tokio::test]
async fn concurrent_cache_upload_download_delete_stays_consistent() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner_token, _) = register_full(&base, "race_owner", "race@example.com").await;
    let repo_id = create_repo(&base, &owner_token, "race", true).await;
    let runner =
        rg_db::ops::runner_ops::register_runner(&db, "race-runner", "[]", None, None, None)
            .await
            .unwrap();
    let (_pipeline, job_id) = assigned_job(&db, repo_id, runner.runner.id, Some("race-key")).await;
    let client = reqwest::Client::new();
    // Seed one entry so delete has an id to race against.
    assert_eq!(
        upload_cache(
            &client,
            &base,
            runner.runner.id,
            &runner.token,
            job_id,
            "race-key",
            b"seed"
        )
        .await,
        204
    );

    let mut tasks = Vec::new();
    for worker in 0..4 {
        let base = base.clone();
        let token = runner.token.clone();
        let client = client.clone();
        let owner = owner_token.clone();
        tasks.push(tokio::spawn(async move {
            for round in 0..20 {
                match worker {
                    0 => {
                        let body = format!("payload-{round}").into_bytes();
                        let status = upload_cache(
                            &client,
                            &base,
                            runner.runner.id,
                            &token,
                            job_id,
                            "race-key",
                            &body,
                        )
                        .await;
                        assert_eq!(status, 204);
                    }
                    1 => {
                        let (status, bytes) = download_cache(
                            &client,
                            &base,
                            runner.runner.id,
                            &token,
                            job_id,
                            "race-key",
                        )
                        .await;
                        assert!(status == 200 || status == 404, "{status}");
                        if status == 200 {
                            assert!(!bytes.is_empty());
                        }
                    }
                    2 => {
                        let listed: Vec<Value> = client
                            .get(format!(
                                "{base}/api/v1/repos/race_owner/race/actions/caches"
                            ))
                            .bearer_auth(&owner)
                            .send()
                            .await
                            .unwrap()
                            .json()
                            .await
                            .unwrap();
                        if let Some(id) = listed.first().and_then(|entry| entry["id"].as_i64()) {
                            let status = client
                                .delete(format!(
                                    "{base}/api/v1/repos/race_owner/race/actions/caches/{id}"
                                ))
                                .bearer_auth(&owner)
                                .send()
                                .await
                                .unwrap()
                                .status();
                            assert!(status == 204 || status == 404, "{status}");
                        }
                    }
                    _ => {
                        let response = client
                            .get(format!(
                                "{base}/api/v1/repos/race_owner/race/actions/caches"
                            ))
                            .bearer_auth(&owner)
                            .send()
                            .await
                            .unwrap();
                        assert_eq!(response.status(), 200);
                        let listed: Vec<Value> = response.json().await.unwrap();
                        for entry in listed {
                            assert!(entry["key_hash"].as_str().is_some());
                            assert!(entry["size"].as_i64().unwrap() > 0);
                        }
                    }
                }
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }

    // Whatever the last operation was, file and metadata must agree.
    let entries = rg_db::ops::ci_retention_ops::list_by_repo(&db, repo_id)
        .await
        .unwrap();
    let listed: Vec<Value> = client
        .get(format!(
            "{base}/api/v1/repos/race_owner/race/actions/caches"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(entries.len(), listed.len());
    for entry in &entries {
        let path = std::path::Path::new(&entry.file_path);
        assert!(
            path.exists(),
            "metadata without archive: {}",
            entry.file_path
        );
        assert_eq!(std::fs::metadata(path).unwrap().len() as i64, entry.size);
    }
}
