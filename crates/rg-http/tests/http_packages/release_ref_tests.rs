//! Guarded release targets and tag cleanup using a disposable bare Git repository.

use crate::common::{register_full, spawn_test_app_with_root};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use rg_db::entities::{release, release_asset, release_asset_provenance, release_attestation};
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Command};

struct Fixture {
    api: String,
    token: String,
    user_id: i64,
    db: rg_db::DatabaseConnection,
    bare: PathBuf,
    git_dir: tempfile::TempDir,
    first: String,
    second: String,
}

impl Fixture {
    async fn new() -> Self {
        let (base, db, root) = spawn_test_app_with_root().await;
        let (token, user_id) = register_full(&base, "refs-owner", "refs@example.invalid").await;
        let res = Client::new()
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&token)
            .json(&json!({"name":"targets","is_private":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let bare = root.join("refs-owner/targets.git");
        let mut f = Self {
            api: format!("{base}/api/v1/repos/refs-owner/targets"),
            token,
            user_id,
            db,
            bare,
            git_dir: tempfile::tempdir().unwrap(),
            first: String::new(),
            second: String::new(),
        };
        f.git(&["init", "-b", "main"]);
        f.first = f.commit("first");
        f.second = f.commit("second");
        f.git(&["push", f.bare.to_str().unwrap(), "main"]);
        f
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(self.git_dir.path())
            .envs([
                ("GIT_AUTHOR_NAME", "Test"),
                ("GIT_COMMITTER_NAME", "Test"),
                ("GIT_AUTHOR_EMAIL", "test@example.invalid"),
                ("GIT_COMMITTER_EMAIL", "test@example.invalid"),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self, message: &str) -> String {
        self.git(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            message,
        ]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn put_ref(&self, name: &str, sha: &str) {
        self.git(&[
            "--git-dir",
            self.bare.to_str().unwrap(),
            "update-ref",
            name,
            sha,
        ]);
    }

    fn tag(&self, name: &str, annotated: bool) -> String {
        let mut args = vec!["-c", "tag.gpgsign=false", "tag"];
        if annotated {
            args.extend(["-a", "-m", "annotation"]);
        }
        args.extend([name, &self.first]);
        self.git(&args);
        self.git(&[
            "push",
            self.bare.to_str().unwrap(),
            &format!("refs/tags/{name}"),
        ]);
        self.read_tag(name)
    }

    fn read_tag(&self, name: &str) -> String {
        let output = self.git(&[
            "ls-remote",
            "--refs",
            self.bare.to_str().unwrap(),
            &format!("refs/tags/{name}"),
        ]);
        output.split_whitespace().next().unwrap_or("").to_owned()
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        Client::new()
            .request(method, format!("{}{path}", self.api))
            .bearer_auth(&self.token)
    }

    async fn release(&self, tag: &str, target: &str, draft: bool) -> i64 {
        let response = self.request(Method::POST, "/releases").json(&json!({
            "tag_name":tag,"target_commitish":target,"title":tag,"is_draft":draft,
        }));
        check(response, StatusCode::CREATED).await["id"]
            .as_i64()
            .unwrap()
    }

    async fn get_release(&self, id: i64, status: StatusCode) -> Value {
        check(
            self.request(Method::GET, &format!("/releases/{id}")),
            status,
        )
        .await
    }

    async fn target(&self, id: i64, target: &str, status: StatusCode) -> Value {
        check(
            self.request(Method::GET, &format!("/releases/{id}/target"))
                .query(&[("target", target)]),
            status,
        )
        .await
    }

    async fn apply_target(
        &self,
        id: i64,
        target: &str,
        preview: &Value,
        status: StatusCode,
    ) -> Value {
        check(self.request(Method::PATCH, &format!("/releases/{id}/target")).json(&json!({
            "target":target, "expected":preview["expected"], "expected_commit_sha":preview["commit_sha"],
            "title":"edited",
        })), status).await
    }

    async fn preview_cleanup(&self, id: i64, status: StatusCode) -> Value {
        check(
            self.request(Method::GET, &format!("/releases/{id}/cleanup-tag")),
            status,
        )
        .await
    }

    fn apply_cleanup(&self, id: i64, expected: &Value) -> RequestBuilder {
        self.request(Method::POST, &format!("/releases/{id}/cleanup-tag"))
            .json(expected)
    }
}

async fn check(request: RequestBuilder, wanted: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(actual, wanted, "{body}");
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&body).unwrap()
    }
}

#[tokio::test]
async fn target_pins_a_reachable_commit_and_rechecks_branch_release_and_tag_state() {
    let f = Fixture::new().await;
    f.put_ref("refs/heads/next", &f.first);
    let id = f.release("draft", &f.second, true).await;
    let preview = f.target(id, "next", StatusCode::OK).await;
    assert_eq!(preview["commit_sha"], f.first);
    f.put_ref("refs/heads/next", &f.second);
    let changed = f
        .apply_target(id, "next", &preview, StatusCode::CONFLICT)
        .await;
    assert_eq!(changed["error"]["reason"], "RELEASE_REF_CHANGED");
    assert_eq!(f.get_release(id, StatusCode::OK).await["title"], "draft");

    let preview = f.target(id, &f.first, StatusCode::OK).await;
    let updated = f.apply_target(id, &f.first, &preview, StatusCode::OK).await;
    assert_eq!(updated["target_commitish"], f.first);
    assert!(f.read_tag("draft").is_empty());
    f.apply_target(id, &f.first, &preview, StatusCode::CONFLICT)
        .await;

    f.commit("unreachable");
    let unreachable = f.git(&["rev-parse", "HEAD"]);
    // Receive the object through a temporary ref, then leave it dangling.
    f.git(&["push", f.bare.to_str().unwrap(), "HEAD:refs/heads/fixture"]);
    f.git(&[
        "--git-dir",
        f.bare.to_str().unwrap(),
        "update-ref",
        "-d",
        "refs/heads/fixture",
    ]);
    let failure = f.target(id, &unreachable, StatusCode::BAD_REQUEST).await;
    assert!(failure["error"]["message"]
        .as_str()
        .unwrap()
        .contains("unreachable"));
    f.target(id, "main~1", StatusCode::BAD_REQUEST).await;

    let preview = f.target(id, "main", StatusCode::OK).await;
    let tagged = f.tag("draft", true);
    f.apply_target(id, "main", &preview, StatusCode::CONFLICT)
        .await;
    f.target(id, "main", StatusCode::CONFLICT).await;
    assert_eq!(f.read_tag("draft"), tagged);

    check(
        f.request(Method::PATCH, &format!("/releases/{id}"))
            .json(&json!({"is_draft":false,"is_latest":true})),
        StatusCode::OK,
    )
    .await;
    let published = f.release("published", &f.second, false).await;
    f.target(published, &f.first, StatusCode::CONFLICT).await;
    let current = f.target(id, &f.first, StatusCode::OK).await;
    let updated = f.apply_target(id, &f.first, &current, StatusCode::OK).await;
    assert_eq!(updated["is_latest"], true);
}

#[tokio::test]
async fn cleanup_deletes_annotations_and_lightweight_refs_after_release_and_keeps_default() {
    let f = Fixture::new().await;
    for (tag, annotated) in [("annotated", true), ("light", false)] {
        let object = f.tag(tag, annotated);
        assert_eq!(object != f.first, annotated);
        let id = f.release(tag, &f.first, false).await;
        let preview = f.preview_cleanup(id, StatusCode::OK).await;
        assert_eq!(preview["tag"]["object_sha"], object);
        assert_eq!(preview["tag"]["commit_sha"], f.first);
        let a = f.apply_cleanup(id, &preview).send();
        let b = f.apply_cleanup(id, &preview).send();
        let (a, b) = tokio::join!(a, b);
        let mut responses = [a.unwrap(), b.unwrap()];
        responses.sort_by_key(reqwest::Response::status);
        let [winner, duplicate] = responses;
        assert_eq!(winner.status(), StatusCode::OK);
        let result = winner.json::<Value>().await.unwrap();
        assert_eq!(result["release_deleted"], true);
        assert_eq!(result["tag_status"], "deleted");
        assert_eq!(duplicate.status(), StatusCode::NOT_FOUND);
        assert!(f.read_tag(tag).is_empty());
        f.get_release(id, StatusCode::NOT_FOUND).await;
    }
    let id = f.release("absent", &f.first, true).await;
    let preview = f.preview_cleanup(id, StatusCode::OK).await;
    assert!(preview["tag"].is_null());
    let absent = check(f.apply_cleanup(id, &preview), StatusCode::OK).await;
    assert_eq!(absent["tag_status"], "absent");

    let kept = f.tag("kept", false);
    let id = f.release("kept", &f.first, false).await;
    check(
        f.request(Method::DELETE, &format!("/releases/{id}")),
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(f.read_tag("kept"), kept);
}

#[tokio::test]
async fn cleanup_refuses_moved_protected_shared_and_proven_tags() {
    let f = Fixture::new().await;
    let old = f.tag("shared", true);
    let id = f.release("shared", &f.first, true).await;
    f.put_ref("refs/tags/alias", &old);
    f.preview_cleanup(id, StatusCode::CONFLICT).await;
    assert_eq!(f.read_tag("shared"), old);

    let tag = f.tag("protected", true);
    let id = f.release("protected", &f.first, true).await;
    let preview = f.preview_cleanup(id, StatusCode::OK).await;
    check(
        f.request(Method::POST, "/tags/protection")
            .json(&json!({"pattern":"protected","allowed_user_ids":[]})),
        StatusCode::CREATED,
    )
    .await;
    check(f.apply_cleanup(id, &preview), StatusCode::FORBIDDEN).await;
    f.get_release(id, StatusCode::OK).await;
    assert_eq!(f.read_tag("protected"), tag);

    let id = f.release("replacement", &f.first, true).await;
    let preview = f.preview_cleanup(id, StatusCode::OK).await;
    let replacement = f.tag("replacement", true);
    check(f.apply_cleanup(id, &preview), StatusCode::CONFLICT).await;
    assert_eq!(f.read_tag("replacement"), replacement);
    f.get_release(id, StatusCode::OK).await;

    let original = f.tag("recreated", true);
    let id = f.release("recreated", &f.first, true).await;
    let preview = f.preview_cleanup(id, StatusCode::OK).await;
    assert_eq!(preview["tag"]["object_sha"], original);
    // Recreate the same fixture name with a new annotation of the same commit.
    f.git(&[
        "--git-dir",
        f.bare.to_str().unwrap(),
        "update-ref",
        "-d",
        "refs/tags/recreated",
        &original,
    ]);
    f.git(&[
        "tag",
        "-a",
        "-m",
        "replacement annotation",
        "alternate",
        &f.first,
    ]);
    f.git(&[
        "push",
        f.bare.to_str().unwrap(),
        "refs/tags/alternate:refs/tags/recreated",
    ]);
    let current = f.read_tag("recreated");
    assert_ne!(current, original);
    let error = check(f.apply_cleanup(id, &preview), StatusCode::CONFLICT).await;
    assert_eq!(error["error"]["reason"], "RELEASE_REF_CHANGED");
    assert_eq!(f.read_tag("recreated"), current);
    f.get_release(id, StatusCode::OK).await;

    let dependency = f.tag("dependency", true);
    let dependency_release = f.release("dependency", &f.first, true).await;
    let id = f.release("old-target", &f.second, true).await;
    // Simulate an old import which stored a tag reference instead of a SHA.
    let old_release = release::Entity::find_by_id(id)
        .one(&f.db)
        .await
        .unwrap()
        .unwrap();
    let mut imported: release::ActiveModel = old_release.into();
    imported.target_commitish = Set("refs/tags/dependency".into());
    imported.update(&f.db).await.unwrap();
    let error = f
        .preview_cleanup(dependency_release, StatusCode::CONFLICT)
        .await;
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("another release"));
    assert_eq!(f.read_tag("dependency"), dependency);

    let publisher = f.release("publisher", &f.first, true).await;
    let preview = f.target(publisher, "main", StatusCode::OK).await;
    release_attestation::ActiveModel {
        repo_id: Set(f.get_release(publisher, StatusCode::OK).await["repo_id"]
            .as_i64()
            .unwrap()),
        release_id: Set(publisher),
        manifest_sha256: Set("0".repeat(64)),
        manifest_json: Set("{}".into()),
        algorithm: Set("ed25519".into()),
        public_key: Set("fixture".into()),
        signature: Set("fixture".into()),
        submitted_by: Set(f.user_id),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    }
    .insert(&f.db)
    .await
    .unwrap();
    f.apply_target(publisher, "main", &preview, StatusCode::CONFLICT)
        .await;
    f.preview_cleanup(publisher, StatusCode::CONFLICT).await;

    let tag = f.tag("proven", true);
    let proven = f.release("proven", &f.first, true).await;
    let cleanup = f.preview_cleanup(proven, StatusCode::OK).await;
    let asset = release_asset::ActiveModel {
        release_id: Set(proven),
        filename: Set("fixture".into()),
        size: Set(0),
        content_type: Set("application/octet-stream".into()),
        download_count: Set(0),
        uploader_id: Set(f.user_id),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    }
    .insert(&f.db)
    .await
    .unwrap();
    release_asset_provenance::ActiveModel {
        asset_id: Set(asset.id),
        proof_json: Set("{}".into()),
    }
    .insert(&f.db)
    .await
    .unwrap();
    check(f.apply_cleanup(proven, &cleanup), StatusCode::CONFLICT).await;
    f.target(proven, &f.second, StatusCode::CONFLICT).await;
    f.get_release(proven, StatusCode::OK).await;
    assert_eq!(f.read_tag("proven"), tag);
}

#[tokio::test]
async fn cleanup_reports_git_failure_and_revocation_after_release_commit_without_replay() {
    let f = Fixture::new().await;
    let object = f.tag("locked", false);
    let id = f.release("locked", &f.first, false).await;
    let preview = f.preview_cleanup(id, StatusCode::OK).await;
    std::fs::write(f.bare.join("refs/tags/locked.lock"), b"fixture").unwrap();
    let partial = check(f.apply_cleanup(id, &preview), StatusCode::OK).await;
    assert_eq!(partial["release_deleted"], true);
    assert_eq!(partial["tag_status"], "retained");
    assert_eq!(partial["tag_http_status"], 500);
    assert_eq!(partial["expected_tag_object_sha"], object);
    assert_eq!(f.read_tag("locked"), object);
    check(f.apply_cleanup(id, &preview), StatusCode::NOT_FOUND).await;

    let object = f.tag("revoked", true);
    let id = f.release("revoked", &f.first, false).await;
    let preview = f.preview_cleanup(id, StatusCode::OK).await;
    // A deterministic stand-in for revocation at the transition between the
    // SQL commit and the ref deletion. This trigger is private to this fixture.
    f.db.execute_unprepared(&format!(
        "CREATE TRIGGER fixture_revoke_after_delete AFTER DELETE ON releases
         WHEN OLD.id = {id} BEGIN
         UPDATE users SET token_version = token_version + 1 WHERE id = {};
         END",
        f.user_id
    ))
    .await
    .unwrap();
    let partial = check(f.apply_cleanup(id, &preview), StatusCode::OK).await;
    assert_eq!(partial["release_deleted"], true);
    assert_eq!(partial["tag_status"], "forbidden");
    assert_eq!(partial["tag_http_status"], 403);
    assert_eq!(f.read_tag("revoked"), object);
    assert!(release::Entity::find_by_id(id)
        .one(&f.db)
        .await
        .unwrap()
        .is_none());
}
