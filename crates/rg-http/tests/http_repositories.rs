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
#[path = "http_repositories/repository_ref_management_tests.rs"]
mod repository_ref_management_tests;
#[path = "http_repositories/repository_watchers_tests.rs"]
mod repository_watchers_tests;
#[path = "http_repositories/search_privacy_tests.rs"]
mod search_privacy_tests;
