#[path = "common/mod.rs"]
mod common;

#[path = "http_ci/ci_default_branch_tests.rs"]
mod ci_default_branch_tests;
#[path = "http_ci/ci_feedback_tests.rs"]
mod ci_feedback_tests;
#[path = "http_ci/ci_job_token_tests.rs"]
mod ci_job_token_tests;
#[path = "http_ci/ci_oidc_tests.rs"]
mod ci_oidc_tests;
#[path = "http_ci/ci_permission_tests.rs"]
mod ci_permission_tests;
#[path = "http_ci/ci_quota_push_tests.rs"]
mod ci_quota_push_tests;
#[path = "http_ci/ci_rerun_tests.rs"]
mod ci_rerun_tests;
#[path = "http_ci/ci_resources_tests.rs"]
mod ci_resources_tests;
#[path = "http_ci/ci_secrets_tag_protection_tests.rs"]
mod ci_secrets_tag_protection_tests;
#[path = "http_ci/runner_auth_tests.rs"]
mod runner_auth_tests;
#[path = "http_ci/runner_disconnect_tests.rs"]
mod runner_disconnect_tests;
#[path = "http_ci/runner_workspace_tests.rs"]
mod runner_workspace_tests;
