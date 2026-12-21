#[path = "common/mod.rs"]
mod common;

#[path = "http_accounts/api_tests.rs"]
mod api_tests;
#[path = "http_accounts/device_tests.rs"]
mod device_tests;
#[path = "http_accounts/jwt_revocation_tests.rs"]
mod jwt_revocation_tests;
#[path = "http_accounts/oauth_pkce_tests.rs"]
mod oauth_pkce_tests;
#[path = "http_accounts/pat_api_tests.rs"]
mod pat_api_tests;
#[path = "http_accounts/pat_repo_allowlist_tests.rs"]
mod pat_repo_allowlist_tests;
#[path = "http_accounts/pat_scope_ladder_tests.rs"]
mod pat_scope_ladder_tests;
#[path = "http_accounts/session_bypass_tests.rs"]
mod session_bypass_tests;
#[path = "http_accounts/sso_account_tests.rs"]
mod sso_account_tests;
