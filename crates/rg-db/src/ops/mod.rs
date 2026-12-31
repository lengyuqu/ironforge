pub mod agent_draft_ops;
pub mod agent_session_ops;
pub mod artifact_ops;
pub mod attachment_ops;
pub mod audit_log_ops;
pub mod authorization_ops;
pub mod background_job_ops;
pub mod board_ops;
pub mod ci_environment_ops;
pub mod ci_retention_ops;
pub mod ci_scope_ops;
pub mod ci_secret_ops;
pub mod ci_variable_ops;
pub mod ci_workflow_state_ops;
pub mod collab_budget_ops;
pub mod collab_completion_ops;
pub mod collab_decision_ops;
pub mod collab_declaration_ops;
pub mod collab_dependency_ops;
pub mod collab_escalation_ops;
pub mod collab_group_ops;
pub mod collab_handoff_ops;
pub mod collab_inbox_read_ops;
pub mod collab_message_ops;
pub mod collab_metric_ops;
pub mod collab_notice_ops;
pub mod collab_question_ops;
pub mod collab_read_ops;
pub mod collab_takeover_ops;
pub mod collab_task_ops;
pub mod collab_template_ops;
pub mod collab_work_package_ops;
pub mod commit_status_ops;
pub mod deploy_key_ops;
pub mod idempotency_ops;
pub mod identity_ops;
pub mod import_task_ops;
pub mod issue_artifact_ops;
pub mod issue_assignee_ops;
pub mod issue_comment_ops;
pub mod issue_label_ops;
pub mod issue_ops;
pub mod label_ops;
pub mod lfs_object_ops;
pub mod login_log_ops;
pub mod merge_queue_ops;
pub mod mfa_backup_code_ops;
pub mod milestone_ops;
pub mod mirror_ops;
pub mod notification_ops;
pub mod notification_preference_ops;
pub mod oauth_account_ops;
pub mod oci_ops;
pub mod org_ops;
pub mod package_file_ops;
pub mod package_inventory_ops;
pub mod package_ops;
pub mod package_registry_ops;
pub mod package_version_ops;
pub mod password_reset_token_ops;
pub mod pipeline_ops;
pub mod pr_event_ops;
pub mod pr_review_ops;
pub mod pr_reviewer_request_ops;
pub mod project_ops;
pub mod protected_branch_ops;
pub mod protected_tag_ops;
pub mod pull_request_assignee_ops;
pub mod pull_request_ops;
pub mod push_mirror_ops;
pub mod reaction_ops;
pub mod registry_discovery_ops;
pub mod release_attestation_ops;
pub mod release_ops;
pub mod remote_credential_ops;
pub mod repo_collaborator_ops;
pub mod repo_event_ops;
pub mod repo_ops;
pub mod repo_star_ops;
pub mod repo_watch_ops;
pub mod review_comment_ops;
pub mod runner_ops;
pub mod scoped_webhook_ops;
pub mod ssh_key_ops;
pub mod sso_provider_ops;
pub mod time_entry_ops;
pub mod token_ops;
pub mod user_ops;
pub mod webhook_ops;
pub mod wiki_page_ops;
pub mod wiki_revision_ops;

/// Does this `state` query value mean "no filter"?
///
/// The Gitea/GitHub API this project mirrors uses `state=all` for that, and
/// every client built against it sends it — including this project's own `ifg`.
/// Passing it through to `State.eq("all")` matched no row, so a correctly
/// imported repository listed nothing. Found by reading a migration's result
/// back through the API rather than trusting its own stats.
pub(crate) fn state_means_every_state(state: &str) -> bool {
    state.eq_ignore_ascii_case("all")
}

/// Match a literal, case-folded substring with `LIKE ... ESCAPE '!'`.
fn like_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('%');
    for c in text.to_lowercase().chars() {
        if matches!(c, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(c);
    }
    out.push('%');
    out
}

#[cfg(test)]
mod state_filter_tests {
    use super::state_means_every_state;

    /// `all` is the documented way to ask for every state; anything else is a
    /// real filter. A false negative here makes a repository look empty.
    #[test]
    fn all_means_no_state_filter() {
        assert!(state_means_every_state("all"));
        assert!(state_means_every_state("ALL"));
        assert!(!state_means_every_state("open"));
        assert!(!state_means_every_state("closed"));
        assert!(!state_means_every_state(""));
        assert!(!state_means_every_state("allx"));
    }
}
