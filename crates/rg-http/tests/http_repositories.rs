#[path = "common/mod.rs"]
mod common;

#[path = "http_repositories/attachment_tests.rs"]
mod attachment_tests;
#[path = "http_repositories/batch_commit_tests.rs"]
mod batch_commit_tests;
#[path = "http_repositories/blame_tests.rs"]
mod blame_tests;
#[path = "http_repositories/branch_protection_contents_tests.rs"]
mod branch_protection_contents_tests;
#[path = "http_repositories/collaborator_tests.rs"]
mod collaborator_tests;
#[path = "http_repositories/error_path_leak_tests.rs"]
mod error_path_leak_tests;
#[path = "http_repositories/import_access_tests.rs"]
mod import_access_tests;
#[path = "http_repositories/import_full_migration_tests.rs"]
mod import_full_migration_tests;
#[path = "http_repositories/lfs_signed_url_tests.rs"]
mod lfs_signed_url_tests;
#[path = "http_repositories/log_path_tests.rs"]
mod log_path_tests;
#[path = "http_repositories/p2_repo_files_tests.rs"]
mod p2_repo_files_tests;
#[path = "http_repositories/repo_access_matrix_tests.rs"]
mod repo_access_matrix_tests;
#[path = "http_repositories/repo_audit_tests.rs"]
mod repo_audit_tests;
#[path = "http_repositories/repo_content_error_semantics_tests.rs"]
mod repo_content_error_semantics_tests;
#[path = "http_repositories/repo_delete_cleanup_tests.rs"]
mod repo_delete_cleanup_tests;
#[path = "http_repositories/repo_events_tests.rs"]
mod repo_events_tests;
#[path = "http_repositories/repo_lifecycle_tests.rs"]
mod repo_lifecycle_tests;
#[path = "http_repositories/repository_ref_management_tests.rs"]
mod repository_ref_management_tests;
#[path = "http_repositories/repository_watchers_tests.rs"]
mod repository_watchers_tests;
#[path = "http_repositories/search_commit_tests.rs"]
mod search_commit_tests;
#[path = "http_repositories/search_filters_tests.rs"]
mod search_filters_tests;
#[path = "http_repositories/search_paging_tests.rs"]
mod search_paging_tests;
#[path = "http_repositories/search_pat_tests.rs"]
mod search_pat_tests;
#[path = "http_repositories/search_privacy_tests.rs"]
mod search_privacy_tests;

#[tokio::test]
async fn combined_checks_opt_in_to_latest_pipeline_for_the_exact_commit() {
    let (base, db) = common::spawn_test_app_with_db().await;
    let (jwt, uid) = common::register_full(&base, "checksuser", "checks@example.test").await;
    let repo = common::create_repo(&base, &jwt, "demo").await;
    let sha = "a".repeat(40);
    let url = format!("{base}/api/v1/repos/checksuser/demo/commits/{sha}/status");
    let client = reqwest::Client::new();
    let read = |suffix: &str| client.get(format!("{url}{suffix}")).bearer_auth(&jwt);
    for (commit, status) in [
        (&sha, "failed"),
        (&sha, "success"),
        (&"b".repeat(40), "failed"),
    ] {
        let run = rg_db::ops::pipeline_ops::create_pipeline(
            &db,
            repo,
            commit,
            "refs/heads/main",
            "push",
            Some(uid),
        )
        .await
        .unwrap();
        rg_db::ops::pipeline_ops::update_pipeline_status(&db, run.id, status, None, None)
            .await
            .unwrap();
    }
    let old = read("")
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(old["total_count"], 0);
    let new = read("?include_ci=true")
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(new["state"], "success");
    assert_eq!(new["total_count"], 1);
    assert_eq!(new["statuses"][0]["sha"], sha);
    let id = new["statuses"][0]["pipeline_id"].as_i64().unwrap();
    for (status, expected) in [
        ("manual", "pending"),
        ("waiting_approval", "pending"),
        ("failed", "failure"),
    ] {
        rg_db::ops::pipeline_ops::update_pipeline_status(&db, id, status, None, None)
            .await
            .unwrap();
        let response = read("?include_ci=true")
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(response["state"], expected, "pipeline status {status}");
        assert_eq!(response["statuses"][0]["state"], expected);
    }
}
