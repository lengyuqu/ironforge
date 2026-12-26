//! Repository policies through HTTP and the deferred merge workers.
//! Set IRONFORGE_TEST_DATABASE_URL to use an isolated PostgreSQL or MySQL DB.

mod common;

use common::{register_full, spawn_test_app_on_env_db_with_root};
use reqwest::{Client, Method, StatusCode};
use rg_core::pull_request::{self, merge_queue, MergeStrategy};
use serde_json::{json, Value};

struct Repo {
    base: String,
    owner: String,
    jwt: String,
    owner_id: i64,
    root: std::path::PathBuf,
    db: rg_db::DatabaseConnection,
    client: Client,
}

impl Repo {
    async fn new(owner: &str) -> Self {
        let (base, db, root) = spawn_test_app_on_env_db_with_root().await;
        let (jwt, owner_id) = register_full(&base, owner, &format!("{owner}@example.test")).await;
        let client = Client::new();
        let response = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&jwt)
            .json(&json!({"name": "work", "auto_init": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        Self {
            base,
            owner: owner.into(),
            jwt,
            owner_id,
            root,
            db,
            client,
        }
    }

    async fn request(
        &self,
        method: Method,
        suffix: &str,
        actor: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let url = format!("{}/api/v1/repos/{}/work{suffix}", self.base, self.owner);
        let mut req = self.client.request(method, url).bearer_auth(actor);
        if !body.is_null() {
            req = req.json(&body);
        }
        let response = req.send().await.unwrap();
        (
            response.status(),
            response.json().await.unwrap_or(Value::Null),
        )
    }

    async fn get(&self, suffix: &str) -> Value {
        let (status, value) = self
            .request(Method::GET, suffix, &self.jwt, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value
    }

    async fn patch(&self, state: &Value, patch: Value, actor: &str) -> (StatusCode, Value) {
        self.request(
            Method::PATCH,
            "",
            actor,
            json!({
                "expected_version": state["settings_version"],
                "expected_merge_policy_version": state["merge_policy"]["version"],
                "merge_policy": patch,
            }),
        )
        .await
    }

    async fn edit(&self, patch: Value) -> Value {
        let state = self.get("").await;
        let (status, body) = self.patch(&state, patch, &self.jwt).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn model(&self) -> rg_db::entities::repository::Model {
        rg_core::repo::service::find_repo_by_owner_name(&self.db, &self.owner, "work")
            .await
            .unwrap()
            .unwrap()
    }

    fn branch_sha(&self, branch: &str) -> Option<String> {
        rg_git::ops::try_rev_parse(
            &self.root.join(format!("{}/work.git", self.owner)),
            &format!("refs/heads/{branch}"),
        )
        .unwrap()
    }

    async fn add_branch(&self, branch: &str) -> String {
        let model = self.model().await;
        rg_core::repo::service::create_or_update_file_with(
            &self.db,
            model.id,
            &self.owner,
            "work",
            &format!("{branch}.txt"),
            "new content\n",
            "Add file",
            branch,
            None,
            &self.owner,
            "merge-policy@example.test",
            &self.root,
            Some(self.owner_id),
            Default::default(),
        )
        .await
        .unwrap();
        self.branch_sha(branch).unwrap()
    }

    async fn open(&self, head: &str, base: &str) -> i64 {
        let (status, body) = self
            .request(
                Method::POST,
                "/pulls",
                &self.jwt,
                json!({
                    "title": format!("Merge {head}"),
                    "head": head,
                    "base": base,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["number"].as_i64().unwrap()
    }

    async fn pr(&self, number: i64) -> rg_db::entities::pull_request::Model {
        pull_request::get_pr(&self.db, &self.owner, "work", number)
            .await
            .unwrap()
    }

    async fn writer(&self, username: &str) -> (String, i64) {
        let (jwt, user_id) =
            register_full(&self.base, username, &format!("{username}@example.test")).await;
        let (status, body) = self
            .request(
                Method::POST,
                "/collaborators",
                &self.jwt,
                json!({"user_id": user_id, "permission": "write"}),
            )
            .await;
        assert!(status.is_success(), "{status}: {body}");
        (jwt, user_id)
    }
}

#[tokio::test]
async fn policy_patch_is_versioned_validated_and_admin_only() {
    let repo = Repo::new("mergepolicysettings").await;
    let (writer, _) = repo.writer("mergepolicywriter").await;
    let base = repo.get("").await;
    assert_eq!(base["supports_repo_merge_policy"], true);
    assert_eq!(
        base["merge_policy"],
        json!({
            "version": 0, "default_merge_method": "merge", "allow_merge": true,
            "allow_squash": true, "allow_rebase": true, "delete_branch_on_merge": false
        })
    );
    let (status, _) = repo
        .patch(&base, json!({"allow_merge": false}), &repo.jwt)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = repo
        .patch(
            &base,
            json!({"allow_merge": false, "allow_squash": false, "allow_rebase": false}),
            &repo.jwt,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = repo
        .patch(&base, json!({"delete_branch_on_merge": true}), &writer)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let patch = json!({"default_merge_method": "squash", "allow_merge": false, "delete_branch_on_merge": true});
    let (first, second) = tokio::join!(
        repo.patch(&base, patch, &repo.jwt),
        repo.patch(&base, json!({"allow_rebase": false}), &repo.jwt),
    );
    let status = [first.0, second.0];
    assert!(status.contains(&StatusCode::OK), "{first:?} {second:?}");
    assert!(
        status.contains(&StatusCode::CONFLICT),
        "{first:?} {second:?}"
    );
    let updated = repo.get("").await;
    assert_eq!(updated["merge_policy"]["version"], 1);

    let disabled = repo.edit(json!({"delete_branch_on_merge": false})).await;
    assert_eq!(disabled["merge_policy"]["delete_branch_on_merge"], false);
    let repeated = repo.edit(json!({"delete_branch_on_merge": false})).await;
    assert_eq!(repeated["merge_policy"], disabled["merge_policy"]);
}

#[tokio::test]
async fn readiness_and_merge_share_the_default_and_preserve_commit_messages() {
    let repo = Repo::new("mergepolicyimmediate").await;
    repo.edit(json!({"default_merge_method": "squash", "allow_merge": false, "delete_branch_on_merge": true})).await;
    let head = repo.add_branch("change").await;
    let pr = repo.open("change", "main").await;
    let ready = repo.get(&format!("/pulls/{pr}/merge-readiness")).await;
    assert_eq!(ready["strategy"], "squash");
    let disabled = repo
        .get(&format!("/pulls/{pr}/merge-readiness?strategy=merge"))
        .await;
    assert_eq!(disabled["ready"], false);
    assert!(disabled["ready_reason"]
        .as_array()
        .unwrap()
        .contains(&json!("MERGE_STRATEGY_DISABLED")));
    let endpoint = format!("/pulls/{pr}/merge");
    let (status, body) = repo
        .request(
            Method::POST,
            &endpoint,
            &repo.jwt,
            json!({"strategy": "merge"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "MERGE_STRATEGY_DISABLED");
    let (status, body) = repo
        .request(
            Method::POST,
            &endpoint,
            &repo.jwt,
            json!({
                "strategy": "rebase", "subject": "Requires a merge commit"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = repo.request(Method::POST, &endpoint, &repo.jwt, json!({
        "strategy": "merge", "use_repository_default": true, "subject": "Policy selects squash",
        "expected_head_sha": head,
    })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["strategy"], "squash");
    assert_eq!(body["branch_cleanup"]["status"], "deleted");
    assert_eq!(repo.branch_sha("change"), None);
    let merged_repo = gix::open(repo.root.join(format!("{}/work.git", repo.owner))).unwrap();
    let commit = merged_repo
        .find_commit(merged_repo.rev_parse_single("refs/heads/main").unwrap())
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(commit.message_raw_sloppy().as_ref()).trim(),
        "Policy selects squash"
    );

    let (status, _) = repo
        .request(Method::POST, &endpoint, &repo.jwt, json!({}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(repo.branch_sha("change"), None);
}

#[tokio::test]
async fn cleanup_keeps_a_branch_used_by_another_open_pr() {
    let repo = Repo::new("mergepolicykeep").await;
    repo.edit(json!({"delete_branch_on_merge": true})).await;
    let head = repo.add_branch("change").await;
    repo.add_branch("release").await;
    let pr = repo.open("change", "main").await;
    let other = repo.open("change", "release").await;
    let (status, outcome) = repo
        .request(
            Method::POST,
            &format!("/pulls/{pr}/merge"),
            &repo.jwt,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["branch_cleanup"]["status"], "skipped");
    assert_eq!(
        outcome["branch_cleanup"]["reason"],
        "open pull requests still use this branch"
    );
    assert_eq!(repo.branch_sha("change").as_deref(), Some(head.as_str()));
    assert_eq!(repo.pr(other).await.state, "open");
}

#[tokio::test]
async fn cleanup_preserves_a_protected_head_and_a_default_head() {
    let repo = Repo::new("mergepolicyprotect").await;
    repo.edit(json!({"delete_branch_on_merge": true})).await;
    let head = repo.add_branch("protected").await;
    let number = repo.open("protected", "main").await;
    let (status, body) = repo
        .request(
            Method::POST,
            "/branches/protection",
            &repo.jwt,
            json!({
                "branch_name": "protect*", "require_pr": true
            }),
        )
        .await;
    assert!(status.is_success(), "{body}");
    let (status, merged) = repo
        .request(
            Method::POST,
            &format!("/pulls/{number}/merge"),
            &repo.jwt,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{merged}");
    assert_eq!(merged["branch_cleanup"]["status"], "skipped");
    assert_eq!(merged["branch_cleanup"]["merged_head_sha"], head);
    assert_eq!(repo.branch_sha("protected").as_deref(), Some(head.as_str()));

    repo.add_branch("release").await;
    repo.add_branch("source").await;
    let number = repo.open("source", "release").await;
    let metadata = repo.get("").await;
    let (status, body) = repo
        .request(
            Method::PATCH,
            "",
            &repo.jwt,
            json!({
                "expected_version": metadata["settings_version"], "default_branch": "source"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, merged) = repo
        .request(
            Method::POST,
            &format!("/pulls/{number}/merge"),
            &repo.jwt,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{merged}");
    assert_eq!(merged["branch_cleanup"]["status"], "skipped");
    assert_eq!(
        merged["branch_cleanup"]["reason"],
        "the default branch cannot be deleted"
    );
    assert!(repo.branch_sha("source").is_some());
}

#[tokio::test]
async fn deferred_merges_recheck_the_selected_method_and_permissions() {
    let repo = Repo::new("mergepolicydeferred").await;
    let (_, actor_id) = repo.writer("mergepolicydeparting").await;
    let model = repo.model().await;
    repo.add_branch("auto").await;
    repo.add_branch("queued").await;
    repo.add_branch("revoked").await;
    let auto = repo.open("auto", "main").await;
    let queued = repo.open("queued", "main").await;
    let revoked = repo.open("revoked", "main").await;
    pull_request::enable_auto_merge(
        &repo.db,
        &repo.owner,
        "work",
        auto,
        MergeStrategy::Merge,
        repo.owner_id,
    )
    .await
    .unwrap();
    let queued_pr = repo.pr(queued).await;
    merge_queue::enqueue(
        &repo.db,
        &model,
        &queued_pr,
        repo.owner_id,
        MergeStrategy::Merge,
    )
    .await
    .unwrap();

    merge_queue::enqueue(
        &repo.db,
        &model,
        &repo.pr(revoked).await,
        actor_id,
        MergeStrategy::Squash,
    )
    .await
    .unwrap();
    let (status, _) = repo
        .request(
            Method::DELETE,
            &format!("/collaborators/{actor_id}"),
            &repo.jwt,
            Value::Null,
        )
        .await;
    assert!(status.is_success());

    repo.edit(json!({"default_merge_method": "squash", "allow_merge": false, "delete_branch_on_merge": true})).await;
    let before = repo.branch_sha("main");
    let result = pull_request::try_auto_merge(&repo.db, &repo.root, &repo.owner, "work", auto)
        .await
        .unwrap();
    assert_eq!(result.status, "pending");
    assert!(result.reason.unwrap().contains("disables merge"));
    let result = merge_queue::process_repository(&repo.db, &repo.root, &model)
        .await
        .unwrap();
    assert_eq!(result.failed, [queued_pr.id, repo.pr(revoked).await.id]);
    assert!(result.merged.is_empty());
    assert_eq!(repo.branch_sha("main"), before);

    let (status, result) = repo
        .request(
            Method::PUT,
            &format!("/pulls/{auto}/auto-merge"),
            &repo.jwt,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["status"], "merged");
    assert_eq!(result["merge"]["strategy"], "squash");
    assert_eq!(result["merge"]["branch_cleanup"]["status"], "deleted");
    let (status, result) = repo
        .request(
            Method::PUT,
            &format!("/pulls/{queued}/merge-queue"),
            &repo.jwt,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["entry"]["strategy"], "squash");
    assert_eq!(
        result["process"]["branch_cleanup"][queued_pr.id.to_string()]["status"],
        "deleted"
    );
}
