# Repository governance


> 状态（0.12.0）.

Organization branch rules apply to matching branches in every repository owned by the organization. A repository reader can inspect inherited rules and the effective policy for a branch. Organization administrators manage organization rules.

Git receive-pack, reference management, and direct commits consider every matching rule. A push bypass requires inclusion in every applicable rule that would otherwise deny the push. Server-side direct commits also reject branches requiring signed commits. Merge readiness, merge requests, auto-merge, and the merge queue combine the first matching repository rule with all matching organization rules. They use the largest required approval count and the union of required checks. A rule that requires signed commits also blocks server-side PR merges.

Repository Issue and Wiki features are enabled by default. Administrators may update either feature with the current repository settings and feature versions. Disabling preserves all records and hides their content from feature routes and search. Re-enabling restores access.

Fork maintainer editing starts disabled for each pull request. An administrator of the source fork can explicitly allow or revoke it. An upstream writer may rebase the PR's non-default source branch only while the grant still resolves to the same repositories and branches, the granting actor remains a source administrator, and the pull request is open. The operation validates the acting credential and repository access before writing. It checks source branch protection and pins both tips by SHA. Grant changes and delegated rebases are recorded in the audit log. The grant does not affect Git push authorization.

Back up the database and repository storage together before upgrading. The additive governance migrations retain configuration and do not support a schema downgrade. Older binaries do not enforce the new rules or feature settings, so use a maintenance window and restore the paired pre-upgrade database and storage backup before starting an older binary.

The [branch protection service](../../crates/rg-core/src/branch_protection/organization.rs) resolves effective rules. The [repository feature service](../../crates/rg-core/src/repo/features.rs) manages feature settings, and the [fork grant handler](../../crates/rg-http/src/api/fork_pr_edit.rs) validates maintainer permissions.
