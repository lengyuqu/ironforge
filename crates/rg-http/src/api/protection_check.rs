//! Read-only preflight for IronForge branch and tag protection rules.
//!
//! The protection definitions endpoints (`/branches/protection`,
//! `/tags/protection`) only return what is stored. This endpoint answers what
//! those rules mean for one concrete ref and one concrete credential, reusing
//! the decision functions the push and direct-commit paths use:
//!
//! * branch push rejections: [`protection::direct_push_rejections`] and
//!   [`protection::signed_commit_required_patterns`];
//! * direct server-side commits: [`protection::direct_commit_rejection`];
//! * tag push rejections: [`protection::tag_protection_rejected_refs`].
//!
//! Nothing here writes or changes enforcement. The merge section only reports
//! the branch rule's merge requirements; it deliberately does not pretend to be
//! `pr readiness` — PR state, approvals, status checks and conflicts depend on
//! a pull request and are evaluated by that endpoint.
//!
//! The response never treats an unknown condition as allowed: `decision` is
//! `denied` when any definite refusal applies, `unknown` when no refusal is
//! known but an unresolved condition remains (for example a required signed
//! commit whose signature is only checked during the push), and `allowed` only
//! when nothing blocks and nothing is unknown.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use rg_core::branch_protection::{organization, service as protection};
use rg_db::entities::protected_branch::Model as ProtectedBranch;
use rg_db::entities::protected_tag::Model as ProtectedTag;

use super::repo_access::require_read;
use crate::error::AppError;
use crate::AppState;

/// Query of the protection preflight.
///
/// `ref_name` is the branch or tag name without `refs/heads/` or `refs/tags/`.
/// It is called `ref_name` rather than `name` because `{name}` in the route is
/// the repository name.
#[derive(Debug, Deserialize)]
pub struct ProtectionCheckQuery {
    /// `branch` (default) or `tag`
    #[serde(default)]
    pub kind: Option<String>,
    /// Branch or tag name without the `refs/heads/` or `refs/tags/` prefix
    pub ref_name: String,
    /// `push` (default) or `direct_commit` (branches only)
    #[serde(default)]
    pub action: Option<String>,
}

/// `GET /api/v1/repos/:owner/:name/protection/check`
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/protection/check",
    tag = "Branch Protection",
    params(
        ("owner" = String, Path, description = "owner"),
        ("name" = String, Path, description = "repository name"),
        ("kind" = Option<String>, Query, description = "branch (default) or tag"),
        ("ref_name" = String, Query, description = "branch or tag name without refs/heads/ or refs/tags/"),
        ("action" = Option<String>, Query, description = "push (default) or direct_commit (branches only)"),
    ),
    responses(
        (status = 200, description = "Preflight verdict, matched rules, effective requirements, reasons and unknowns", body = serde_json::Value),
        (status = 400, description = "Invalid kind, ref_name or action", body = serde_json::Value),
        (status = 401, description = "Unauthorized", body = serde_json::Value),
        (status = 403, description = "Forbidden", body = serde_json::Value),
        (status = 404, description = "Repository not found", body = serde_json::Value),
    ),
)]
pub async fn check_protection(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<ProtectionCheckQuery>,
) -> impl IntoResponse {
    match evaluate(&state, &headers, &owner, &name, query).await {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(error) => error.into_response(),
    }
}

fn reason(
    code: &str,
    source: &str,
    message: impl Into<String>,
    rule_id: Option<i64>,
    rule_pattern: Option<&str>,
) -> Value {
    json!({
        "code": code,
        "source": source,
        "message": message.into(),
        "rule_id": rule_id,
        "rule_pattern": rule_pattern,
    })
}

#[allow(clippy::too_many_arguments)]
fn requirement(
    name: &str,
    value: Value,
    applies_to: &[&str],
    bypassable_by_allowlist: bool,
    actor_allowlisted: bool,
    effective: bool,
    rule_id: i64,
    rule_pattern: &str,
) -> Value {
    json!({
        "requirement": name,
        "value": value,
        "applies_to": applies_to,
        "bypassable_by_allowlist": bypassable_by_allowlist,
        "actor_allowlisted": actor_allowlisted,
        "effective": effective,
        "rule_id": rule_id,
        "rule_pattern": rule_pattern,
    })
}

fn validate_ref_name(raw: &str) -> Result<(), AppError> {
    let bad = |why: &str| {
        Err(AppError::bad_request(format!(
            "ref_name '{raw}' is not a valid {} name: {why}",
            "branch or tag"
        )))
    };
    if raw.is_empty() || raw.len() > 255 {
        return bad("use 1-255 characters");
    }
    if raw.starts_with("refs/") {
        return bad("omit the refs/heads/ or refs/tags/ prefix");
    }
    if raw.starts_with('/') || raw.ends_with('/') || raw.ends_with('.') || raw.ends_with(".lock") {
        return bad("leading or trailing '/' or '.' and the .lock suffix are not allowed");
    }
    if raw.contains("..") || raw.contains("//") {
        return bad("'..' and empty path segments are not allowed");
    }
    if raw.chars().any(|ch| {
        ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '*' | '?' | '[' | '\\' | '~' | '^' | ':')
    }) {
        return bad(
            "wildcards, whitespace and Git-special characters are not allowed in a concrete name",
        );
    }
    Ok(())
}

fn tag_response(rule: &ProtectedTag) -> Value {
    let allowed_user_ids = rule
        .allowed_user_ids
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<i64>>(raw).ok())
        .unwrap_or_default();
    json!({
        "id": rule.id,
        "pattern": rule.pattern,
        "allowed_user_ids": allowed_user_ids,
        "created_at": rule.created_at,
        "updated_at": rule.updated_at,
    })
}

fn tag_allowed_ids(rule: &ProtectedTag) -> Vec<i64> {
    rule.allowed_user_ids
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<i64>>(raw).ok())
        .unwrap_or_default()
}

async fn evaluate(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    repo_name: &str,
    query: ProtectionCheckQuery,
) -> Result<Value, AppError> {
    // Rule visibility: listing/viewing protection rules needs repository read
    // access (public repositories allow anonymous reads). Admin is only needed
    // to change them, which `viewer.can_admin` reports without requiring it.
    let repo = require_read(state, headers, owner, repo_name).await?;

    let kind = match query.kind.as_deref().unwrap_or("branch") {
        "branch" => "branch",
        "tag" => "tag",
        other => {
            return Err(AppError::bad_request(format!(
                "kind must be 'branch' or 'tag', got '{other}'"
            )))
        }
    };
    let action = match query.action.as_deref().unwrap_or("push") {
        "push" => "push",
        "direct_commit" => "direct_commit",
        other => {
            return Err(AppError::bad_request(format!(
                "action must be 'push' or 'direct_commit', got '{other}'"
            )))
        }
    };
    if kind == "tag" && action == "direct_commit" {
        return Err(AppError::bad_request(
            "action 'direct_commit' applies to branches only; tags have no direct-commit path",
        ));
    }
    validate_ref_name(&query.ref_name)?;

    let ref_name = query.ref_name.as_str();
    let full_ref = if kind == "branch" {
        format!("refs/heads/{ref_name}")
    } else {
        format!("refs/tags/{ref_name}")
    };

    let actor_id = super::auth::extract_user_id(headers, &state.jwt_secret);
    let token = super::auth::session_token_policy(&state.db, headers, &state.jwt_secret).await?;
    let write_grant =
        rg_core::repo::service::write_permission_repo(&state.db, &repo, actor_id).await?;
    let can_admin = rg_core::repo::service::can_admin_repo(&state.db, &repo, actor_id).await?;

    let scoped_rules = if kind == "branch" {
        Some(organization::Rules::load(&state.db, repo.id).await?)
    } else {
        None
    };
    let branch_rules = scoped_rules
        .as_ref()
        .map(|rules| rules.all(repo.id))
        .unwrap_or_default();
    let repository_rules = scoped_rules
        .as_ref()
        .map_or(0, |rules| rules.repository.len());
    let tag_rules: Vec<ProtectedTag> = if kind == "tag" {
        rg_db::ops::protected_tag_ops::list_by_repo(&state.db, repo.id).await?
    } else {
        Vec::new()
    };

    // The token a PAT session was minted from, reduced to its scope and branch
    // limit. `None` is a plain login session (unrestricted) or anonymous.
    let token_write_scope = match &token {
        Some(policy) => rg_core::auth::pat_scope::has_scope(&policy.scopes, "repo:write"),
        None => true,
    };

    let mut reasons: Vec<Value> = Vec::new();
    let mut unknowns: Vec<Value> = Vec::new();
    let mut matched_rules: Vec<Value> = Vec::new();
    let mut requirements: Vec<Value> = Vec::new();
    let mut any_allowlisted = false;

    if kind == "branch" {
        for (index, rule) in branch_rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| protection::rule_matches_ref(rule, &full_ref))
        {
            let allowlisted = protection::is_push_allowlisted(rule, actor_id);
            any_allowlisted |= allowlisted;
            let mut raw = serde_json::to_value(rule)
                .map_err(|error| AppError::internal(error.to_string()))?;
            if let Some(object) = raw.as_object_mut() {
                object.insert("kind".into(), json!("branch"));
                object.insert("model".into(), json!("ironforge_branch_protection"));
                object.insert("github_ruleset_equivalent".into(), json!(false));
                object.insert("allowlisted".into(), json!(allowlisted));
                if index >= repository_rules {
                    object.insert("source".into(), json!("organization"));
                    object.insert("org_id".into(), json!(repo.org_id));
                }
            }
            matched_rules.push(raw);

            match action {
                "push" => {
                    if rule.require_pr {
                        requirements.push(requirement(
                            "require_pr",
                            json!(true),
                            &["push", "direct_commit"],
                            true,
                            allowlisted,
                            !allowlisted,
                            rule.id,
                            &rule.branch_name,
                        ));
                    }
                    if !rule.allow_force_push {
                        requirements.push(requirement(
                            "allow_force_push",
                            json!(false),
                            &["push"],
                            true,
                            allowlisted,
                            !allowlisted,
                            rule.id,
                            &rule.branch_name,
                        ));
                    }
                    if rule.require_signed_commits {
                        requirements.push(requirement(
                            "require_signed_commits",
                            json!(true),
                            &["push", "direct_commit", "merge"],
                            false,
                            allowlisted,
                            true,
                            rule.id,
                            &rule.branch_name,
                        ));
                    }
                }
                "direct_commit" => {
                    if rule.require_pr {
                        requirements.push(requirement(
                            "require_pr",
                            json!(true),
                            &["push", "direct_commit"],
                            true,
                            allowlisted,
                            !allowlisted,
                            rule.id,
                            &rule.branch_name,
                        ));
                    }
                    if rule.require_signed_commits {
                        requirements.push(requirement(
                            "require_signed_commits",
                            json!(true),
                            &["push", "direct_commit", "merge"],
                            false,
                            allowlisted,
                            true,
                            rule.id,
                            &rule.branch_name,
                        ));
                    }
                }
                _ => {}
            }
        }
    } else {
        for rule in &tag_rules {
            let pattern_ref = format!("refs/tags/{}", rule.pattern);
            if !protection::ref_matches_pattern(&full_ref, &pattern_ref) {
                continue;
            }
            let allowlisted = protection::is_tag_push_allowlisted(rule, actor_id);
            any_allowlisted |= allowlisted;
            let mut raw = tag_response(rule);
            if let Some(object) = raw.as_object_mut() {
                object.insert("kind".into(), json!("tag"));
                object.insert("model".into(), json!("ironforge_tag_protection"));
                object.insert("github_ruleset_equivalent".into(), json!(false));
                object.insert("allowlisted".into(), json!(allowlisted));
            }
            matched_rules.push(raw);
            requirements.push(requirement(
                "tag_protection_allowlist",
                json!(tag_allowed_ids(rule)),
                &["push"],
                false,
                allowlisted,
                !allowlisted,
                rule.id,
                &rule.pattern,
            ));
        }
    }

    // ── Access, credential limits and rule refusals ────────────────────
    // Protection rules are only evaluated once the access stage that precedes
    // them in the real path has passed; this keeps the first refusal honest
    // (an anonymous caller is refused for authentication, not for a rule).
    if action == "push" {
        // Git receive-pack authenticates the credential with scope repo:write
        // before it checks repository permission or protection rules.
        if actor_id.is_none() {
            reasons.push(reason(
                "authentication_required",
                "access",
                "authentication required",
                None,
                None,
            ));
        } else if !token_write_scope {
            reasons.push(reason(
                "token_scope_denied",
                "token",
                "this access token lacks the repo:write scope required for a Git push",
                None,
                None,
            ));
        } else if !write_grant {
            reasons.push(reason(
                "access_denied",
                "access",
                "access denied",
                None,
                None,
            ));
        } else if repo.archived {
            reasons.push(reason(
                "repository_archived",
                "access",
                "repository is archived",
                None,
                None,
            ));
        }

        let access_ok = actor_id.is_some() && token_write_scope && write_grant && !repo.archived;
        if access_ok {
            // The receive-pack hook applies every matching rule; allowlisted
            // rules are skipped by direct_push_rejections and
            // tag_protection_rejected_refs.
            if kind == "branch" {
                for (index, rule) in branch_rules
                    .iter()
                    .enumerate()
                    .filter(|(_, rule)| protection::rule_matches_ref(rule, &full_ref))
                {
                    for (_, message) in
                        protection::direct_push_rejections(std::slice::from_ref(rule), actor_id)
                    {
                        let mut rejection = reason(
                            "branch_protection",
                            "branch_protection",
                            message,
                            Some(rule.id),
                            Some(&rule.branch_name),
                        );
                        if index >= repository_rules {
                            rejection["rule_source"] = json!("organization");
                        }
                        reasons.push(rejection);
                    }
                }
                // Draft namespaces are part of the same receive-pack rejection list.
                let namespaces =
                    rg_db::ops::agent_draft_ops::list_by_repo(&state.db, repo.id).await?;
                for (pattern, message) in
                    rg_core::repo::draft::push_rejections(&namespaces, chrono::Utc::now())
                {
                    if protection::ref_matches_pattern(&full_ref, &pattern) {
                        reasons.push(reason(
                            "draft_namespace",
                            "draft_namespace",
                            message,
                            None,
                            Some(pattern.as_str()),
                        ));
                    }
                }
                // Signed commits are verified against the pushed objects only;
                // the preflight cannot tell whether they are signed, so it
                // reports an unknown instead of allowing the push. The allowlist
                // never waives this requirement.
                if let Some(rule) = matching_signed_rule(&branch_rules, &full_ref) {
                    unknowns.push(reason(
                        "signed_commit_verification",
                        "branch_protection",
                        format!(
                            "rule '{}' requires cryptographically signed commits; whether the pushed commits carry valid signatures is only verified when the push is received",
                            rule.branch_name
                        ),
                        Some(rule.id),
                        Some(rule.branch_name.as_str()),
                    ));
                }
            } else {
                for (pattern, message) in
                    protection::tag_protection_rejected_refs(&tag_rules, actor_id)
                {
                    if !protection::ref_matches_pattern(&full_ref, &pattern) {
                        continue;
                    }
                    let rule = tag_rules
                        .iter()
                        .find(|rule| format!("refs/tags/{}", rule.pattern) == pattern);
                    reasons.push(reason(
                        "tag_protection",
                        "tag_protection",
                        message,
                        rule.map(|rule| rule.id),
                        rule.map(|rule| rule.pattern.as_str()),
                    ));
                }
            }

            if let Some(policy) = &token {
                if let Some(allow) = &policy.ref_allowlist {
                    let full_patterns =
                        rg_core::auth::pat_scope::ref_allowlist_full_patterns(allow);
                    if !full_patterns
                        .iter()
                        .any(|pattern| protection::ref_matches_pattern(&full_ref, pattern))
                    {
                        reasons.push(reason(
                            "token_ref_limited",
                            "token",
                            "this access token may not write to this ref",
                            None,
                            None,
                        ));
                    }
                }
            }
        }
    } else {
        // action == direct_commit (branches only)
        if actor_id.is_none() {
            reasons.push(reason(
                "authentication_required",
                "access",
                "authentication required",
                None,
                None,
            ));
        } else if !token_write_scope {
            reasons.push(reason(
                "token_scope_denied",
                "token",
                "this access token lacks the repo:write scope required to write",
                None,
                None,
            ));
        } else {
            // The REST contents/commits routes check can_write_repo, which is
            // false for an archived repository as well.
            if !write_grant {
                reasons.push(reason(
                    "access_denied",
                    "access",
                    "write access denied",
                    None,
                    None,
                ));
            } else if repo.archived {
                reasons.push(reason(
                    "repository_archived",
                    "access",
                    "repository is archived",
                    None,
                    None,
                ));
            }
            let access_ok = write_grant && !repo.archived;
            let mut token_ref_ok = true;
            if access_ok {
                if let Some(policy) = &token {
                    if let Some(allow) = &policy.ref_allowlist {
                        if !rg_core::auth::pat_scope::ref_in_allowlist(&full_ref, allow) {
                            token_ref_ok = false;
                            reasons.push(reason(
                                "token_ref_limited",
                                "token",
                                "this access token may not write to this branch",
                                None,
                                None,
                            ));
                        }
                    }
                }
            }
            if access_ok && token_ref_ok {
                if let Some(message) =
                    protection::direct_commit_rejection(&branch_rules, ref_name, actor_id)
                {
                    let signed = branch_rules.iter().find(|rule| {
                        rule.require_signed_commits && protection::rule_matches_ref(rule, &full_ref)
                    });
                    let pr = branch_rules.iter().find(|rule| {
                        rule.require_pr
                            && !protection::is_push_allowlisted(rule, actor_id)
                            && protection::rule_matches_ref(rule, &full_ref)
                    });
                    let rule = if message.contains("signed commits") {
                        signed.or(pr)
                    } else {
                        pr.or(signed)
                    };
                    reasons.push(reason(
                        "branch_protection",
                        "branch_protection",
                        message,
                        rule.map(|rule| rule.id),
                        rule.map(|rule| rule.branch_name.as_str()),
                    ));
                }
            }
        }
    }

    let decision = if !reasons.is_empty() {
        "denied"
    } else if !unknowns.is_empty() {
        "unknown"
    } else {
        "allowed"
    };

    let token_json = match (&token, actor_id) {
        (Some(policy), _) => json!({
            "type": "pat",
            "scopes": policy.scopes,
            "branch_limited": policy.ref_allowlist.is_some(),
            "ref_allowlist": policy.ref_allowlist,
        }),
        (None, Some(_)) => json!({
            "type": "session",
            "scopes": null,
            "branch_limited": false,
            "ref_allowlist": null,
        }),
        (None, None) => json!({
            "type": "anonymous",
            "scopes": null,
            "branch_limited": false,
            "ref_allowlist": null,
        }),
    };

    let mut body = json!({
        "model": "ironforge_protection",
        "github_ruleset_equivalent": false,
        "kind": kind,
        "name": ref_name,
        "ref": full_ref,
        "action": action,
        "decision": decision,
        "reasons": reasons,
        "unknowns": unknowns,
        "matched_rules": matched_rules,
        "requirements": requirements,
        "viewer": {
            "authenticated": actor_id.is_some(),
            "user_id": actor_id,
            "can_read": true,
            "can_write": write_grant,
            "can_admin": can_admin,
            "allowlisted": any_allowlisted,
            "repository_archived": repo.archived,
            "token": token_json,
        },
        "semantics": {
            "push": "all matching branch rules are evaluated; any rejecting rule denies (receive-pack uses direct_push_rejections); allowlisted users bypass require_pr and force-push restrictions but not signed commits",
            "direct_commit": "all matching branch rules are evaluated; require_pr (unless allowlisted) or require_signed_commits denies",
            "merge": "only the first matching branch rule is evaluated by merge gates; PR-specific gates are evaluated by pr readiness",
            "tag_push": "all matching tag rules are evaluated; any rule that does not allowlist the actor denies",
        },
    });

    if let Some(rules) = scoped_rules {
        let first_match = rules.merge(repo.id, ref_name);
        let inherited = rules.inherited.iter().any(|rule| {
            protection::rule_matches_ref(&organization::for_repo(rule, repo.id), &full_ref)
        });
        let mut merge_requirements: Vec<Value> = Vec::new();
        let mut merge_unknowns: Vec<Value> = vec![reason(
            "pr_readiness_not_evaluated",
            "merge",
            "PR merge gates depend on the pull request (state, head commit, approvals, status checks and conflicts); run `ifg pr readiness <number>` for a PR. This check does not evaluate PR readiness or replace it.",
            None,
            None,
        )];
        if let Some(rule) = &first_match {
            if rule.require_signed_commits {
                merge_requirements.push(json!({
                    "requirement": "require_signed_commits",
                    "value": true,
                    "applies_to": ["merge"],
                    "bypassable_by_allowlist": false,
                    "actor_allowlisted": protection::is_push_allowlisted(rule, actor_id),
                    "effective": true,
                    "effect": "merge is refused because server-side PR merge commits are not signed",
                    "rule_id": rule.id,
                    "rule_pattern": rule.branch_name,
                }));
            }
            if rule.require_approval {
                merge_requirements.push(json!({
                    "requirement": "required_approvals",
                    "value": rule.required_approvals.unwrap_or(1),
                    "applies_to": ["merge"],
                    "bypassable_by_allowlist": false,
                    "actor_allowlisted": false,
                    "effective": true,
                    "rule_id": rule.id,
                    "rule_pattern": rule.branch_name,
                }));
            }
            if rule.require_status_check {
                match rule
                    .required_status_checks
                    .as_deref()
                    .map(serde_json::from_str::<Vec<String>>)
                {
                    Some(Ok(checks)) => merge_requirements.push(json!({
                        "requirement": "required_status_checks",
                        "value": checks,
                        "applies_to": ["merge"],
                        "bypassable_by_allowlist": false,
                        "actor_allowlisted": false,
                        "effective": !checks.is_empty(),
                        "rule_id": rule.id,
                        "rule_pattern": rule.branch_name,
                    })),
                    Some(Err(_)) => {
                        merge_requirements.push(json!({
                            "requirement": "required_status_checks",
                            "value": rule.required_status_checks,
                            "applies_to": ["merge"],
                            "bypassable_by_allowlist": false,
                            "actor_allowlisted": false,
                            "effective": false,
                            "note": "the rule's required_status_checks is not a JSON list of check names; the merge treats it as no requirement",
                            "rule_id": rule.id,
                            "rule_pattern": rule.branch_name,
                        }));
                        merge_unknowns.push(reason(
                            "PROTECTION_RULE_MALFORMED",
                            "branch_protection",
                            "the rule's required_status_checks is not a JSON list of check names; the merge treats it as no requirement",
                            Some(rule.id),
                            Some(rule.branch_name.as_str()),
                        ));
                    }
                    None => merge_requirements.push(json!({
                        "requirement": "required_status_checks",
                        "value": [],
                        "applies_to": ["merge"],
                        "bypassable_by_allowlist": false,
                        "actor_allowlisted": false,
                        "effective": false,
                        "note": "require_status_check is on but the rule lists no checks, so no check is required",
                        "rule_id": rule.id,
                        "rule_pattern": rule.branch_name,
                    })),
                }
            }
        }
        body["merge"] = json!({
            "evaluated": false,
            "decision": "unknown",
            "rule_matching": if inherited { "first_repository_rule_and_all_organization_rules" } else { "first_matching_rule" },
            "rule": first_match.map(|rule| json!({
                "id": rule.id,
                "pattern": rule.branch_name,
            })),
            "requirements": merge_requirements,
            "unknowns": merge_unknowns,
            "reason": "PR merge gates depend on the pull request; run `ifg pr readiness <number>` for a PR. This check does not evaluate PR readiness or replace it.",
        });
        if inherited {
            let effective = rules.effective(&state.db, repo.id, ref_name).await?;
            body["semantics"]["merge"] = json!("the first repository rule and all matching organization rules contribute to merge gates");
            body["merge"]["rules"] = effective["rules"].clone();
            body["merge"]["effective"] = effective["effective"].clone();
        }
    }

    Ok(body)
}

fn matching_signed_rule<'a>(
    rules: &'a [ProtectedBranch],
    full_ref: &str,
) -> Option<&'a ProtectedBranch> {
    rules
        .iter()
        .find(|rule| rule.require_signed_commits && protection::rule_matches_ref(rule, full_ref))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_names_before_any_lookup() {
        for bad in [
            "",
            "refs/heads/main",
            "/main",
            "main/",
            "main.",
            "main.lock",
            "a..b",
            "a//b",
            "bad name",
            "release/*",
        ] {
            assert!(validate_ref_name(bad).is_err(), "{bad:?}");
        }
        for good in ["main", "release/1.0", "v1.0.0", "feature/x-y_z"] {
            assert!(validate_ref_name(good).is_ok(), "{good:?}");
        }
    }
}
