#[path = "common/mod.rs"]
mod common;

#[path = "http_packages/artifact_file_tests.rs"]
mod artifact_file_tests;
#[path = "http_packages/oci_permission_tests.rs"]
mod oci_permission_tests;
#[path = "http_packages/package_format_e2e_tests.rs"]
mod package_format_e2e_tests;
#[path = "http_packages/package_permission_tests.rs"]
mod package_permission_tests;
#[path = "http_packages/package_yank_delete_tests.rs"]
mod package_yank_delete_tests;
#[path = "http_packages/release_access_tests.rs"]
mod release_access_tests;
#[path = "http_packages/release_tests.rs"]
mod release_tests;
#[path = "http_packages/release_trust_tests.rs"]
mod release_trust_tests;
#[path = "http_packages/release_workflow_tests.rs"]
mod release_workflow_tests;

#[path = "http_packages/release_assets_tests.rs"]
mod release_assets_tests;

#[path = "http_packages/release_ref_tests.rs"]
mod release_ref_tests;
