pub mod m20260424_000001_create_users;

/// Apply only through the named migration in isolated rollback tests. Later
/// migrations may deliberately forbid rollback to protect persisted state.
#[cfg(test)]
async fn test_up_through(db: &sea_orm::DatabaseConnection, name: &str) {
    use sea_orm_migration::MigratorTrait;
    let migrations = Migrator::migrations();
    let target = migrations
        .iter()
        .position(|migration| migration.name() == name)
        .expect("the target migration must be registered")
        + 1;
    let applied = Migrator::get_applied_migrations(db).await.unwrap().len();
    assert!(applied <= target, "database is newer than the test target");
    if applied < target {
        Migrator::up(db, Some((target - applied) as u32))
            .await
            .unwrap();
    }
}
pub mod m20260424_000002_create_repositories;
pub mod m20260424_000003_create_keys_tokens;
pub mod m20260424_000004_create_issues;
pub mod m20260424_000005_create_pull_requests;
pub mod m20260424_000006_create_wiki_lfs_webhooks;
pub mod m20260424_000007_create_pipelines;
pub mod m20260424_000008_create_phase6;
pub mod m20260424_000009_create_phase8;
pub mod m20260427_000001_add_lfs_compression;
pub mod m20260508_000001_create_repo_stars_watches;
pub mod m20260508_000002_create_releases;
pub mod m20260508_000003_create_labels;
pub mod m20260508_000004_create_commit_statuses;
pub mod m20260508_000005_create_fts5_indexes;
pub mod m20260508_000006_add_repo_soft_delete;
pub mod m20260510_000001_create_runners;
pub mod m20260510_000002_alter_pipeline_jobs_add_runner_fields;
pub mod m20260510_000003_add_pipeline_jobs_updated_at;
pub mod m20260510_000004_create_artifacts;
pub mod m20260511_000001_add_pr_head_repo_id;
pub mod m20260511_000002_add_missing_indexes;
pub mod m20260511_000003_fix_fts5_triggers;
pub mod m20260512_000001_create_code_fts;
pub mod m20260607_000001_create_mirrors;
pub mod m20260607_000002_create_boards;
pub mod m20260607_000003_create_time_entries;
pub mod m20260607_000004_create_import_tasks;
pub mod m20260607_000005_create_package_registry;
pub mod m20260607_000006_alter_users_auth;
pub mod m20260607_000007_create_oauth_accounts;
pub mod m20260607_000008_create_mfa_backup_codes;
pub mod m20260607_000009_create_login_logs;
pub mod m20260607_000010_create_sso_providers;
pub mod m20260607_000011_create_audit_logs;
pub mod m20260608_000001_create_oci_tables;
pub mod m20260608_000002_oauth_accounts_unique;
pub mod m20260608_000003_add_job_tags;
pub mod m20260616_0000015_rename_org_team_plural;
pub mod m20260616_000001_create_password_reset_tokens;
pub mod m20260616_000002_add_soft_delete_columns;
pub mod m20260617_000001_create_wiki_revisions;
pub mod m20260617_000002_rename_board_time_tables_plural;
pub mod m20260621_000001_add_pr_labels_milestone;
pub mod m20260629_000001_rename_import_task_plural;
pub mod m20260705_000001_rename_package_tables_plural;
pub mod m20260711_000001_pr_review_workflow;
pub mod m20260711_000002_pr_auto_merge;
pub mod m20260711_000003_merge_queue;
pub mod m20260711_000004_review_suggestions;
pub mod m20260711_000005_review_comment_ranges;
pub mod m20260712_000001_create_pr_events;
pub mod m20260712_000002_create_deploy_keys;
pub mod m20260712_000003_add_pipeline_job_variables;
pub mod m20260712_000004_merge_queue_groups;
pub mod m20260712_000005_create_ci_secrets;
pub mod m20260712_000006_create_protected_tags;
pub mod m20260712_000007_require_signed_commits;
pub mod m20260712_000008_add_pipeline_job_cache;
pub mod m20260712_000009_add_pipeline_job_execution_policy;
pub mod m20260712_000010_add_pipeline_job_when;
pub mod m20260712_000011_create_ci_environments;
pub mod m20260712_000012_create_ci_retention;
pub mod m20260712_000013_add_pipeline_job_condition;
pub mod m20260712_000014_add_ldap_provider_identity;
pub mod m20260712_000015_fix_oauth_accounts_table_name;
pub mod m20260713_000001_fix_postgres_utc_timestamps;
pub mod m20260714_000001_create_attachments;
pub mod m20260714_000002_repair_mysql_fts_triggers;
pub mod m20260820_000001_create_reactions;
pub mod m20260821_000001_create_issue_assignees;
pub mod m20260822_000001_create_background_jobs;
pub mod m20260907_000001_add_users_token_version;
pub mod m20261015_000001_rename_mirror_plural;
pub mod m20261015_000002_repositories_partial_unique_index;
pub mod m20261015_000003_create_team_repositories;
pub mod m20261015_000004_hash_runner_tokens;
pub mod m20261022_000001_scope_repo_names_by_namespace;
pub mod m20261023_000001_add_release_asset_sha256;
pub mod m20261102_000001_mysql_live_repo_name_unique;
pub mod m20261104_000001_create_agent_collaboration;
pub mod m20261104_000002_create_collab_p0;
pub mod m20261104_000003_create_collab_dependencies;
pub mod m20261104_000004_create_collab_decisions;
pub mod m20261104_000005_create_collab_notices;
pub mod m20261104_000006_create_collab_groups;
pub mod m20261104_000007_create_collab_metrics;
pub mod m20261104_000008_create_collab_ops;
pub mod m20261104_000009_create_collab_escalation;
pub mod m20261105_000001_add_collab_task_paths_declared_at;
pub mod m20261105_000002_create_collab_inbox_reads;
pub mod m20261105_000003_create_collab_completion_conditions;
pub mod m20261105_000004_add_collab_snapshot_request_id;
pub mod m20261106_000001_add_access_token_repo_allowlist;
pub mod m20261106_000002_add_access_token_ref_allowlist;
pub mod m20261106_000003_create_idempotency_keys;
pub mod m20261106_000004_create_repo_events;
pub mod m20261109_000001_create_collab_health_baselines;
pub mod m20261110_000001_add_user_kind_and_owner;
pub mod m20261110_000002_add_audit_on_behalf_of;
pub mod m20261114_000001_create_usage_counters;
pub mod m20261114_000002_create_authorization_requests;
pub mod m20261115_000001_create_agent_draft_namespaces;
pub mod m20261115_000002_create_notification_preferences;
pub mod m20261117_000001_add_repo_events_dispatched_at;
pub mod m20261118_000001_create_symbol_graph;
pub mod m20261118_000002_symbol_commit_completeness;
pub mod m20261123_000001_create_remote_credentials;
pub mod m20261123_000002_create_push_mirrors;
pub mod m20261123_000003_add_ldap_group_sync;
pub mod m20261123_000004_add_repo_template_flag;
pub mod m20261124_000001_add_pipeline_job_steps;
pub mod m20261202_000001_create_scoped_webhooks;
pub mod m20261202_000002_create_webhook_delivery_payloads;
pub mod m20261216_000001_add_import_full_migration_fields;
pub mod m20261221_000001_add_issue_workflow_fields;
pub mod m20261221_000001_add_repo_archived;
pub mod m20261221_000001_create_ci_variables;
pub mod m20261221_000001_create_ci_workflow_states;
pub mod m20261222_000001_add_pipeline_workflow_id;
pub mod m20261222_000002_issue_relations;
pub mod m20261224_000001_release_asset_keys;
pub mod m20261224_000002_add_pipeline_attempt_history;
mod m20261224_000002_pr_workflow;
mod m20261224_120001_create_projects;
pub mod m20261224_140001_add_release_latest_marker;
pub mod m20261224_140002_create_release_attestations;
pub mod m20261225_000001_issue_transfer_identity;
pub mod m20261225_120001_issue_pr_actions;
pub mod m20261225_130000_project_item_archive;
pub mod m20261225_180001_create_ci_cache_refs;
pub mod m20261225_190001_repo_event_retention_generation;
pub mod m20261226_120001_organization_projects;
pub mod m20261226_120002_project_planning;
pub mod m20261226_120003_project_drafts;
pub mod m20261226_130001_create_ci_scopes;
pub mod m20261226_140001_create_organization_grants;
pub mod m20261226_150001_build_provenance;
pub mod m20261226_160001_issue_pr_recovery;
mod m20261226_170001_repository_git_size_observations;
mod m20261227_000001_widen_pipeline_job_script;
pub mod m20261227_110001_project_lifecycle;
mod m20261227_210001_repository_merge_policy;
pub mod m20261227_410001_issue_lifecycle;
pub mod m20261227_510001_project_presentation;
pub mod m20261227_520001_issue_artifacts;
pub mod m20261228_610001_issue_artifact_lifecycle;
pub mod m20261228_710001_pr_team_reviewers;
mod m20261228_730001_repository_governance;
mod m20261228_730002_fork_pr_edit_grants;

use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260424_000001_create_users::Migration),
            Box::new(m20260424_000002_create_repositories::Migration),
            Box::new(m20260424_000003_create_keys_tokens::Migration),
            Box::new(m20260424_000004_create_issues::Migration),
            Box::new(m20260424_000005_create_pull_requests::Migration),
            Box::new(m20260424_000006_create_wiki_lfs_webhooks::Migration),
            Box::new(m20260424_000007_create_pipelines::Migration),
            Box::new(m20260424_000008_create_phase6::Migration),
            Box::new(m20260424_000009_create_phase8::Migration),
            Box::new(m20260427_000001_add_lfs_compression::Migration),
            Box::new(m20260508_000001_create_repo_stars_watches::Migration),
            Box::new(m20260508_000006_add_repo_soft_delete::Migration),
            Box::new(m20260508_000002_create_releases::Migration),
            Box::new(m20260508_000003_create_labels::Migration),
            Box::new(m20260508_000004_create_commit_statuses::Migration),
            Box::new(m20260508_000005_create_fts5_indexes::Migration),
            Box::new(m20260510_000001_create_runners::Migration),
            Box::new(m20260510_000002_alter_pipeline_jobs_add_runner_fields::Migration),
            Box::new(m20260510_000003_add_pipeline_jobs_updated_at::Migration),
            Box::new(m20260510_000004_create_artifacts::Migration),
            Box::new(m20260511_000001_add_pr_head_repo_id::Migration),
            Box::new(m20260511_000002_add_missing_indexes::Migration),
            Box::new(m20260511_000003_fix_fts5_triggers::Migration),
            Box::new(m20260512_000001_create_code_fts::Migration),
            // Must precede migrations that reference plural org/team tables.
            // It is a no-op on fresh schemas created with the corrected names.
            Box::new(m20260616_0000015_rename_org_team_plural::Migration),
            Box::new(m20260607_000001_create_mirrors::Migration),
            Box::new(m20260607_000002_create_boards::Migration),
            Box::new(m20260607_000003_create_time_entries::Migration),
            Box::new(m20260607_000004_create_import_tasks::Migration),
            Box::new(m20260607_000005_create_package_registry::Migration),
            Box::new(m20260607_000006_alter_users_auth::Migration),
            Box::new(m20260607_000007_create_oauth_accounts::Migration),
            Box::new(m20260607_000008_create_mfa_backup_codes::Migration),
            Box::new(m20260607_000009_create_login_logs::Migration),
            Box::new(m20260607_000010_create_sso_providers::Migration),
            Box::new(m20260607_000011_create_audit_logs::Migration),
            Box::new(m20260608_000001_create_oci_tables::Migration),
            Box::new(m20260608_000002_oauth_accounts_unique::Migration),
            Box::new(m20260608_000003_add_job_tags::Migration),
            Box::new(m20260616_000001_create_password_reset_tokens::Migration),
            Box::new(m20260616_000002_add_soft_delete_columns::Migration),
            Box::new(m20260617_000001_create_wiki_revisions::Migration),
            Box::new(m20260617_000002_rename_board_time_tables_plural::Migration),
            Box::new(m20260621_000001_add_pr_labels_milestone::Migration),
            Box::new(m20260629_000001_rename_import_task_plural::Migration),
            Box::new(m20260705_000001_rename_package_tables_plural::Migration),
            Box::new(m20260711_000001_pr_review_workflow::Migration),
            Box::new(m20260711_000002_pr_auto_merge::Migration),
            Box::new(m20260711_000003_merge_queue::Migration),
            Box::new(m20260711_000004_review_suggestions::Migration),
            Box::new(m20260711_000005_review_comment_ranges::Migration),
            Box::new(m20260712_000001_create_pr_events::Migration),
            Box::new(m20260712_000002_create_deploy_keys::Migration),
            Box::new(m20260712_000003_add_pipeline_job_variables::Migration),
            Box::new(m20260712_000004_merge_queue_groups::Migration),
            Box::new(m20260712_000005_create_ci_secrets::Migration),
            Box::new(m20260712_000006_create_protected_tags::Migration),
            Box::new(m20260712_000007_require_signed_commits::Migration),
            Box::new(m20260712_000008_add_pipeline_job_cache::Migration),
            Box::new(m20260712_000009_add_pipeline_job_execution_policy::Migration),
            Box::new(m20260712_000010_add_pipeline_job_when::Migration),
            Box::new(m20260712_000011_create_ci_environments::Migration),
            Box::new(m20260712_000012_create_ci_retention::Migration),
            Box::new(m20260712_000013_add_pipeline_job_condition::Migration),
            Box::new(m20260712_000014_add_ldap_provider_identity::Migration),
            Box::new(m20260712_000015_fix_oauth_accounts_table_name::Migration),
            Box::new(m20260713_000001_fix_postgres_utc_timestamps::Migration),
            Box::new(m20260714_000001_create_attachments::Migration),
            Box::new(m20260714_000002_repair_mysql_fts_triggers::Migration),
            Box::new(m20260820_000001_create_reactions::Migration),
            Box::new(m20260821_000001_create_issue_assignees::Migration),
            Box::new(m20260822_000001_create_background_jobs::Migration),
            Box::new(m20260907_000001_add_users_token_version::Migration),
            Box::new(m20261015_000001_rename_mirror_plural::Migration),
            Box::new(m20261015_000002_repositories_partial_unique_index::Migration),
            Box::new(m20261015_000003_create_team_repositories::Migration),
            Box::new(m20261015_000004_hash_runner_tokens::Migration),
            Box::new(m20261022_000001_scope_repo_names_by_namespace::Migration),
            Box::new(m20261023_000001_add_release_asset_sha256::Migration),
            Box::new(m20261102_000001_mysql_live_repo_name_unique::Migration),
            Box::new(m20261104_000001_create_agent_collaboration::Migration),
            Box::new(m20261104_000002_create_collab_p0::Migration),
            Box::new(m20261104_000003_create_collab_dependencies::Migration),
            Box::new(m20261104_000004_create_collab_decisions::Migration),
            Box::new(m20261104_000005_create_collab_notices::Migration),
            Box::new(m20261104_000006_create_collab_groups::Migration),
            Box::new(m20261104_000007_create_collab_metrics::Migration),
            Box::new(m20261104_000008_create_collab_ops::Migration),
            Box::new(m20261104_000009_create_collab_escalation::Migration),
            Box::new(m20261105_000001_add_collab_task_paths_declared_at::Migration),
            Box::new(m20261105_000002_create_collab_inbox_reads::Migration),
            Box::new(m20261105_000003_create_collab_completion_conditions::Migration),
            Box::new(m20261105_000004_add_collab_snapshot_request_id::Migration),
            Box::new(m20261106_000001_add_access_token_repo_allowlist::Migration),
            Box::new(m20261106_000002_add_access_token_ref_allowlist::Migration),
            Box::new(m20261106_000003_create_idempotency_keys::Migration),
            Box::new(m20261106_000004_create_repo_events::Migration),
            Box::new(m20261109_000001_create_collab_health_baselines::Migration),
            Box::new(m20261110_000001_add_user_kind_and_owner::Migration),
            Box::new(m20261110_000002_add_audit_on_behalf_of::Migration),
            Box::new(m20261114_000001_create_usage_counters::Migration),
            Box::new(m20261114_000002_create_authorization_requests::Migration),
            Box::new(m20261115_000001_create_agent_draft_namespaces::Migration),
            Box::new(m20261115_000002_create_notification_preferences::Migration),
            Box::new(m20261117_000001_add_repo_events_dispatched_at::Migration),
            Box::new(m20261118_000001_create_symbol_graph::Migration),
            Box::new(m20261118_000002_symbol_commit_completeness::Migration),
            Box::new(m20261123_000001_create_remote_credentials::Migration),
            Box::new(m20261123_000002_create_push_mirrors::Migration),
            Box::new(m20261123_000003_add_ldap_group_sync::Migration),
            Box::new(m20261123_000004_add_repo_template_flag::Migration),
            Box::new(m20261124_000001_add_pipeline_job_steps::Migration),
            Box::new(m20261202_000001_create_scoped_webhooks::Migration),
            Box::new(m20261202_000002_create_webhook_delivery_payloads::Migration),
            Box::new(m20261216_000001_add_import_full_migration_fields::Migration),
            Box::new(m20261221_000001_add_issue_workflow_fields::Migration),
            Box::new(m20261221_000001_add_repo_archived::Migration),
            Box::new(m20261221_000001_create_ci_variables::Migration),
            Box::new(m20261221_000001_create_ci_workflow_states::Migration),
            Box::new(m20261222_000001_add_pipeline_workflow_id::Migration),
            Box::new(m20261222_000002_issue_relations::Migration),
            Box::new(m20261224_000001_release_asset_keys::Migration),
            Box::new(m20261224_000002_add_pipeline_attempt_history::Migration),
            Box::new(m20261224_000002_pr_workflow::Migration),
            Box::new(m20261224_120001_create_projects::Migration),
            Box::new(m20261224_140001_add_release_latest_marker::Migration),
            Box::new(m20261224_140002_create_release_attestations::Migration),
            Box::new(m20261225_000001_issue_transfer_identity::Migration),
            Box::new(m20261225_120001_issue_pr_actions::Migration),
            Box::new(m20261225_130000_project_item_archive::Migration),
            Box::new(m20261225_180001_create_ci_cache_refs::Migration),
            Box::new(m20261225_190001_repo_event_retention_generation::Migration),
            Box::new(m20261226_120001_organization_projects::Migration),
            Box::new(m20261226_120002_project_planning::Migration),
            Box::new(m20261226_120003_project_drafts::Migration),
            Box::new(m20261226_130001_create_ci_scopes::Migration),
            Box::new(m20261226_140001_create_organization_grants::Migration),
            Box::new(m20261226_150001_build_provenance::Migration),
            Box::new(m20261226_160001_issue_pr_recovery::Migration),
            Box::new(m20261226_170001_repository_git_size_observations::Migration),
            Box::new(m20261227_000001_widen_pipeline_job_script::Migration),
            Box::new(m20261227_110001_project_lifecycle::Migration),
            Box::new(m20261227_210001_repository_merge_policy::Migration),
            Box::new(m20261227_410001_issue_lifecycle::Migration),
            Box::new(m20261227_510001_project_presentation::Migration),
            Box::new(m20261227_520001_issue_artifacts::Migration),
            Box::new(m20261228_610001_issue_artifact_lifecycle::Migration),
            Box::new(m20261228_710001_pr_team_reviewers::Migration),
            Box::new(m20261228_730001_repository_governance::Migration),
            Box::new(m20261228_730002_fork_pr_edit_grants::Migration),
        ]
    }
}
