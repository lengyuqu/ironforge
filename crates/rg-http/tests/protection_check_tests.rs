//! Read-only protection preflight (`GET /repos/{owner}/{name}/protection/check`).
//!
//! Covers the decision paths the endpoint reuses: exact and wildcard rules,
//! multi-rule stacking (push/tag use every matching rule; merge reports the
//! first matching rule), same-name branch/tag separation, permissions and rule
//! visibility, restricted PAT scopes and branch limits, archived repositories,
//! malformed rules and repositories without rules.

mod common;

use common::{register_full, spawn_test_app_with_db};
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};

struct Fixture {
    base: String,
    db: common::rg_db::DatabaseConnection,
    client: Client,
    owner_token: String,
    owner_id: i64,
    repo_id: i64,
}

impl Fixture {
    async fn new(private: bool) -> Fixture {
        let (base, db) = spawn_test_app_with_db().await;
        let (owner_token, owner_id) =
            register_full(&base, "policy-owner", "policy-owner@example.com").await;
        let client = Client::new();
        let created = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner_token)
            .json(&json!({
                "name": "work",
                "auto_init": true,
                "is_private": private,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let repo_id = created.json::<Value>().await.unwrap()["id"]
            .as_i64()
            .unwrap();
        Fixture {
            base,
            db,
            client,
            owner_token,
            owner_id,
            repo_id,
        }
    }

    fn api(&self, suffix: &str) -> String {
        format!("{}/api/v1/repos/policy-owner/work{}", self.base, suffix)
    }

    async fn call(
        &self,
        method: Method,
        suffix: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = self.client.request(method, self.api(suffix));
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let value = response.json().await.unwrap_or(Value::Null);
        (status, value)
    }

    async fn check(&self, token: Option<&str>, query: &str) -> (StatusCode, Value) {
        self.call(
            Method::GET,
            &format!("/protection/check?{query}"),
            token,
            None,
        )
        .await
    }

    async fn add_collaborator(&self, username: &str, permission: &str) {
        let (status, _) = self
            .call(
                Method::POST,
                "/collaborators",
                Some(&self.owner_token),
                Some(json!({"username": username, "permission": permission})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    async fn protect_branch(&self, body: Value) -> Value {
        let (status, created) = self
            .call(
                Method::POST,
                "/branches/protection",
                Some(&self.owner_token),
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created
    }

    async fn protect_tag(&self, body: Value) -> Value {
        let (status, created) = self
            .call(
                Method::POST,
                "/tags/protection",
                Some(&self.owner_token),
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created
    }

    async fn create_token(&self, token: &str, body: Value) -> String {
        let response = self
            .client
            .post(format!("{}/api/v1/users/tokens", self.base))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let created = response.json::<Value>().await.unwrap_or(Value::Null);
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created["token"].as_str().unwrap().to_string()
    }
}

fn reason_codes(body: &Value) -> Vec<&str> {
    body["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason["code"].as_str())
        .collect()
}

fn unknown_codes(body: &Value) -> Vec<&str> {
    body["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|unknown| unknown["code"].as_str())
        .collect()
}

#[tokio::test]
async fn stacking_wildcards_kinds_and_no_rule_cases_follow_real_decisions() {
    let f = Fixture::new(true).await;
    let (writer_token, writer_id) =
        register_full(&f.base, "policy-writer", "policy-writer@example.com").await;
    let (reader_token, _) =
        register_full(&f.base, "policy-reader", "policy-reader@example.com").await;
    let (stranger_token, _) =
        register_full(&f.base, "policy-stranger", "policy-stranger@example.com").await;
    f.add_collaborator("policy-writer", "write").await;
    f.add_collaborator("policy-reader", "read").await;

    // No rules: a writer is allowed to push an ordinary branch, and merge is
    // still not evaluated (never reported as allowed).
    let (status, body) = f
        .check(
            Some(&writer_token),
            "kind=branch&ref_name=feature%2Fx&action=push",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["decision"], "allowed", "{body}");
    assert_eq!(body["matched_rules"], json!([]));
    assert_eq!(body["merge"]["decision"], "unknown");
    assert_eq!(
        body["merge"]["unknowns"][0]["code"],
        "pr_readiness_not_evaluated"
    );
    assert_eq!(body["viewer"]["can_write"], true);
    assert_eq!(body["viewer"]["can_admin"], false);

    // Exact and wildcard rules: release/* (require_pr) and release/1.0
    // (require_pr=false, allow_force_push=true). Push evaluates every matching
    // rule, so the wildcard still denies the branch the narrower rule allows.
    f.protect_branch(json!({"branch_name": "release/*", "require_pr": true}))
        .await;
    f.protect_branch(json!({
        "branch_name": "release/1.0",
        "require_pr": false,
        "allow_force_push": true,
    }))
    .await;
    let (status, body) = f
        .check(
            Some(&f.owner_token),
            "kind=branch&ref_name=release%2F1.0&action=push",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["decision"], "denied", "{body}");
    assert_eq!(reason_codes(&body), vec!["branch_protection"], "{body}");
    assert_eq!(
        body["reasons"][0]["message"],
        "push to protected branch 'release/*' is not allowed; open a pull request instead"
    );
    assert_eq!(body["matched_rules"].as_array().unwrap().len(), 2);
    assert_eq!(body["matched_rules"][0]["kind"], "branch");
    assert_eq!(
        body["matched_rules"][0]["model"],
        "ironforge_branch_protection"
    );
    assert_eq!(body["matched_rules"][0]["github_ruleset_equivalent"], false);
    assert!(body["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["requirement"] == "require_pr" && item["effective"] == true));

    // Exact rule not matched by wildcard, and direct commit only consults
    // require_pr / require_signed_commits (not allow_force_push).
    let (_, body) = f
        .check(
            Some(&writer_token),
            "kind=branch&ref_name=release%2F2.0&action=push",
        )
        .await;
    assert_eq!(body["decision"], "denied", "{body}");
    assert_eq!(body["matched_rules"].as_array().unwrap().len(), 1);

    // Same name as a branch and as a tag are independent rules.
    f.protect_branch(json!({"branch_name": "shared", "require_pr": true}))
        .await;
    f.protect_tag(json!({"pattern": "shared", "allowed_user_ids": [writer_id]}))
        .await;
    let (_, branch) = f
        .check(Some(&writer_token), "kind=branch&ref_name=shared")
        .await;
    assert_eq!(branch["decision"], "denied", "{branch}");
    assert_eq!(reason_codes(&branch), vec!["branch_protection"]);
    let (_, tag) = f
        .check(Some(&writer_token), "kind=tag&ref_name=shared")
        .await;
    assert_eq!(tag["decision"], "allowed", "{tag}");
    assert_eq!(tag["ref"], "refs/tags/shared");
    assert_eq!(tag["matched_rules"][0]["kind"], "tag");
    assert_eq!(tag["matched_rules"][0]["model"], "ironforge_tag_protection");
    assert_eq!(tag["matched_rules"][0]["allowlisted"], true);
    let (_, owner_tag) = f
        .check(Some(&f.owner_token), "kind=tag&ref_name=shared")
        .await;
    assert_eq!(owner_tag["decision"], "denied", "{owner_tag}");
    assert_eq!(reason_codes(&owner_tag), vec!["tag_protection"]);

    // Tag multi-rule stacking: v* denies everyone, v1.0 allowlists the writer;
    // the v* rule still denies the writer (every matching rule is evaluated).
    f.protect_tag(json!({"pattern": "v*", "allowed_user_ids": []}))
        .await;
    f.protect_tag(json!({"pattern": "v1.0", "allowed_user_ids": [writer_id]}))
        .await;
    let (_, stacked_tag) = f.check(Some(&writer_token), "kind=tag&ref_name=v1.0").await;
    assert_eq!(stacked_tag["decision"], "denied", "{stacked_tag}");
    assert_eq!(stacked_tag["matched_rules"].as_array().unwrap().len(), 2);
    assert_eq!(reason_codes(&stacked_tag), vec!["tag_protection"]);

    // Signed commits: allowlist bypasses require_pr but not signed commits;
    // push is unknown (signature is only verified on the push), direct commit
    // is definitely denied.
    f.protect_branch(json!({
        "branch_name": "signed",
        "require_pr": true,
        "allow_force_push": true,
        "require_signed_commits": true,
        "allowed_push_user_ids": [writer_id],
    }))
    .await;
    let (_, signed_push) = f
        .check(
            Some(&writer_token),
            "kind=branch&ref_name=signed&action=push",
        )
        .await;
    assert_eq!(signed_push["decision"], "unknown", "{signed_push}");
    assert_eq!(
        unknown_codes(&signed_push),
        vec!["signed_commit_verification"]
    );
    assert_eq!(signed_push["matched_rules"][0]["allowlisted"], true);
    assert!(signed_push["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| {
            item["requirement"] == "require_signed_commits" && item["effective"] == true
        }));
    let (_, signed_commit) = f
        .check(
            Some(&writer_token),
            "kind=branch&ref_name=signed&action=direct_commit",
        )
        .await;
    assert_eq!(signed_commit["decision"], "denied", "{signed_commit}");
    assert_eq!(reason_codes(&signed_commit), vec!["branch_protection"]);

    // Permissions and rule visibility: read-only members can read rules and
    // check, but cannot push; strangers cannot see rules on a private repo.
    let (status, reader) = f
        .check(
            Some(&reader_token),
            "kind=branch&ref_name=shared&action=push",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reader["decision"], "denied", "{reader}");
    assert_eq!(reason_codes(&reader), vec!["access_denied"]);
    assert_eq!(reader["viewer"]["can_write"], false);
    assert_eq!(reader["viewer"]["can_admin"], false);
    let (status, _) = f
        .check(Some(&stranger_token), "kind=branch&ref_name=shared")
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = f.check(None, "kind=branch&ref_name=shared").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Invalid queries are rejected before any decision.
    for query in [
        "kind=other&ref_name=main",
        "kind=branch&ref_name=main&action=other",
        "kind=tag&ref_name=v1&action=direct_commit",
        "kind=branch&ref_name=refs%2Fheads%2Fmain",
        "kind=branch&ref_name=release%2F*",
    ] {
        let (status, _) = f.check(Some(&f.owner_token), query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let _ = (f.owner_id, f.repo_id);
}

#[tokio::test]
async fn public_repo_anonymous_stranger_and_archived_cases() {
    let f = Fixture::new(false).await;
    let (writer_token, _) = register_full(&f.base, "pub-writer", "pub-writer@example.com").await;
    let (stranger_token, _) =
        register_full(&f.base, "pub-stranger", "pub-stranger@example.com").await;
    f.add_collaborator("pub-writer", "write").await;
    f.protect_branch(json!({"branch_name": "main", "require_pr": true}))
        .await;

    // Public repo: anonymous and stranger can see rules, both are denied push.
    let (status, anonymous) = f.check(None, "kind=branch&ref_name=main").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(anonymous["decision"], "denied", "{anonymous}");
    assert_eq!(reason_codes(&anonymous), vec!["authentication_required"]);
    assert_eq!(anonymous["viewer"]["token"]["type"], "anonymous");

    let (status, stranger) = f
        .check(Some(&stranger_token), "kind=branch&ref_name=main")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stranger["decision"], "denied", "{stranger}");
    assert!(reason_codes(&stranger).contains(&"access_denied"));
    assert_eq!(stranger["viewer"]["can_read"], true);
    assert_eq!(stranger["viewer"]["can_write"], false);

    let (_, allowed) = f
        .check(Some(&writer_token), "kind=branch&ref_name=feature")
        .await;
    assert_eq!(allowed["decision"], "allowed", "{allowed}");

    // Archive: the writer is told the repository is archived; a user without
    // write permission still gets the ordinary access denial.
    let (status, _) = f
        .call(Method::POST, "/archive", Some(&f.owner_token), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, archived) = f
        .check(Some(&writer_token), "kind=branch&ref_name=feature")
        .await;
    assert_eq!(archived["decision"], "denied", "{archived}");
    assert_eq!(reason_codes(&archived), vec!["repository_archived"]);
    assert_eq!(archived["viewer"]["repository_archived"], true);
    let (_, archived_commit) = f
        .check(
            Some(&writer_token),
            "kind=branch&ref_name=feature&action=direct_commit",
        )
        .await;
    assert_eq!(archived_commit["decision"], "denied", "{archived_commit}");
    assert_eq!(reason_codes(&archived_commit), vec!["repository_archived"]);
    let (_, read_only_archived) = f
        .check(Some(&stranger_token), "kind=branch&ref_name=feature")
        .await;
    assert_eq!(read_only_archived["decision"], "denied");
    assert!(reason_codes(&read_only_archived).contains(&"access_denied"));
}

#[tokio::test]
async fn restricted_pat_scope_and_branch_limit_are_evaluated() {
    let f = Fixture::new(true).await;
    let (writer_token, _) = register_full(&f.base, "pat-writer", "pat-writer@example.com").await;
    f.add_collaborator("pat-writer", "write").await;

    let branch_limited = f
        .create_token(
            &writer_token,
            json!({
                "name": "limited",
                "scopes": "repo:write",
                "repos": ["policy-owner/work"],
                "refs": ["feature/*"],
            }),
        )
        .await;
    let read_only = f
        .create_token(
            &writer_token,
            json!({
                "name": "read-only",
                "scopes": "repo:read",
                "repos": ["policy-owner/work"],
            }),
        )
        .await;

    // Branch inside the limit: allowed. Outside: the token's own refusal.
    let (status, inside) = f
        .check(
            Some(&branch_limited),
            "kind=branch&ref_name=feature%2Fok&action=push",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inside["decision"], "allowed", "{inside}");
    assert_eq!(inside["viewer"]["token"]["type"], "pat");
    assert_eq!(inside["viewer"]["token"]["branch_limited"], true);
    assert_eq!(
        inside["viewer"]["token"]["ref_allowlist"],
        json!(["feature/*"])
    );

    let (_, outside) = f
        .check(
            Some(&branch_limited),
            "kind=branch&ref_name=main&action=push",
        )
        .await;
    assert_eq!(outside["decision"], "denied", "{outside}");
    assert_eq!(reason_codes(&outside), vec!["token_ref_limited"]);
    assert_eq!(
        outside["reasons"][0]["message"],
        "this access token may not write to this ref"
    );

    // A branch-limited token can never write tags.
    let (_, tag) = f.check(Some(&branch_limited), "kind=tag&ref_name=v1").await;
    assert_eq!(tag["decision"], "denied", "{tag}");
    assert_eq!(reason_codes(&tag), vec!["token_ref_limited"]);

    // Direct commit uses the same branch limit but its own wording.
    let (_, commit_inside) = f
        .check(
            Some(&branch_limited),
            "kind=branch&ref_name=feature%2Fok&action=direct_commit",
        )
        .await;
    assert_eq!(commit_inside["decision"], "allowed", "{commit_inside}");
    let (_, commit_outside) = f
        .check(
            Some(&branch_limited),
            "kind=branch&ref_name=main&action=direct_commit",
        )
        .await;
    assert_eq!(commit_outside["decision"], "denied", "{commit_outside}");
    assert_eq!(reason_codes(&commit_outside), vec!["token_ref_limited"]);
    assert_eq!(
        commit_outside["reasons"][0]["message"],
        "this access token may not write to this branch"
    );

    // repo:read can read rules and run the check, but cannot push or commit.
    let (status, read_push) = f
        .check(Some(&read_only), "kind=branch&ref_name=feature%2Fok")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read_push["decision"], "denied", "{read_push}");
    assert_eq!(reason_codes(&read_push), vec!["token_scope_denied"]);
    assert_eq!(read_push["viewer"]["token"]["scopes"], "repo:read");
    let (_, read_commit) = f
        .check(
            Some(&read_only),
            "kind=branch&ref_name=feature%2Fok&action=direct_commit",
        )
        .await;
    assert_eq!(read_commit["decision"], "denied", "{read_commit}");
    assert_eq!(reason_codes(&read_commit), vec!["token_scope_denied"]);
}

#[tokio::test]
async fn malformed_rule_is_unknown_for_merge_and_never_allowed() {
    let f = Fixture::new(true).await;
    use common::rg_db::entities::protected_branch;
    use common::rg_db::sea_orm::{ActiveModelTrait, Set};

    let now = chrono::Utc::now();
    let model = protected_branch::ActiveModel {
        id: common::rg_db::sea_orm::NotSet,
        repo_id: Set(f.repo_id),
        branch_name: Set("broken".to_string()),
        require_pr: Set(false),
        require_status_check: Set(true),
        required_status_checks: Set(Some("not-a-json-list".to_string())),
        require_approval: Set(false),
        required_approvals: Set(None),
        allow_force_push: Set(true),
        require_signed_commits: Set(false),
        allowed_push_user_ids: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    };
    let inserted = model.insert(&f.db).await.unwrap();
    assert!(inserted.id > 0);

    let (status, body) = f
        .check(Some(&f.owner_token), "kind=branch&ref_name=broken")
        .await;
    assert_eq!(status, StatusCode::OK);
    // The rule's malformed status-check list does not block a push (the push
    // decision functions ignore it), but it must not make merge look healthy.
    assert_eq!(body["decision"], "allowed", "{body}");
    let merge = &body["merge"];
    assert_eq!(merge["evaluated"], false);
    assert_eq!(merge["decision"], "unknown");
    assert_eq!(merge["rule"]["pattern"], "broken");
    assert!(merge["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["code"] == "PROTECTION_RULE_MALFORMED"));
    assert!(merge["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["requirement"] == "required_status_checks" && item["effective"] == false));

    // The OpenAPI document describes the preflight route and its query names.
    let spec = rg_http::openapi::openapi_spec();
    assert!(spec.contains("/repos/{owner}/{name}/protection/check"));
    assert!(spec.contains("ref_name"));
}

#[tokio::test]
async fn branch_and_tag_protection_patch_persist_and_preserve_unspecified_fields() {
    let f = Fixture::new(true).await;
    let created = f
        .protect_branch(json!({
            "branch_name": "main",
            "require_pr": true,
            "require_status_check": true,
            "required_status_checks": ["ci"],
            "require_approval": true,
            "required_approvals": 3,
            "allowed_push_user_ids": [f.owner_id],
        }))
        .await;
    let id = created["id"].as_i64().unwrap();

    // Explicit false must persist, and fields not in the body stay untouched.
    let (status, updated) = f
        .call(
            Method::PATCH,
            &format!("/branches/protection/{id}"),
            Some(&f.owner_token),
            Some(json!({"require_pr": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["require_pr"], false, "{updated}");
    assert_eq!(updated["require_status_check"], true);
    assert_eq!(updated["required_status_checks"], "[\"ci\"]");
    assert_eq!(updated["require_approval"], true);
    assert_eq!(updated["required_approvals"], 3);
    assert_eq!(
        updated["allowed_push_user_ids"],
        format!("[{}]", f.owner_id)
    );
    let (_, fetched) = f
        .call(
            Method::GET,
            &format!("/branches/protection/{id}"),
            Some(&f.owner_token),
            None,
        )
        .await;
    assert_eq!(fetched["require_pr"], false, "{fetched}");

    // Clearing list fields with an explicit empty list works too.
    let (status, cleared) = f
        .call(
            Method::PATCH,
            &format!("/branches/protection/{id}"),
            Some(&f.owner_token),
            Some(json!({
                "required_status_checks": [],
                "allowed_push_user_ids": [],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["required_status_checks"], "[]");
    assert_eq!(cleared["allowed_push_user_ids"], "[]");
    assert_eq!(cleared["require_approval"], true);
    assert_eq!(cleared["required_approvals"], 3);

    // Tag PATCH replaces allowed_user_ids and leaves the pattern intact.
    let tag = f
        .protect_tag(json!({"pattern": "v*", "allowed_user_ids": [f.owner_id]}))
        .await;
    let tag_id = tag["id"].as_i64().unwrap();
    let (status, tag_cleared) = f
        .call(
            Method::PATCH,
            &format!("/tags/protection/{tag_id}"),
            Some(&f.owner_token),
            Some(json!({"allowed_user_ids": []})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tag_cleared}");
    assert_eq!(tag_cleared["pattern"], "v*");
    assert_eq!(tag_cleared["allowed_user_ids"], json!([]));
    let (_, tag_fetched) = f
        .call(Method::GET, "/tags/protection", Some(&f.owner_token), None)
        .await;
    assert_eq!(tag_fetched[0]["pattern"], "v*");
    assert_eq!(tag_fetched[0]["allowed_user_ids"], json!([]));
}
