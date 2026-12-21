//! Repository lifecycle: rename, archive, templates and server-side fork sync.

use crate::common;
use common::{create_repo, register_full, spawn_test_app_with_root};
use serde_json::{json, Value};

async fn create_with(base: &str, token: &str, body: Value) -> (i64, Value) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create repo failed: {:?}", body);
    let value: Value = resp.json().await.unwrap();
    (value["id"].as_i64().unwrap(), value)
}

async fn initialised_repo(base: &str, token: &str, name: &str) -> (i64, Value) {
    create_with(base, token, json!({"name": name, "auto_init": true})).await
}

async fn add_writer(base: &str, owner_token: &str, owner: &str, repo: &str, username: &str) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos/{owner}/{repo}/collaborators"))
        .bearer_auth(owner_token)
        .json(&json!({"username": username, "permission": "write"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "add collaborator failed");
}

fn tree_files(root: &std::path::Path, owner: &str, repo: &str) -> Vec<String> {
    let git = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    let path = root.join(format!("{owner}/{repo}.git"));
    let out = git
        .run(
            &[
                "--git-dir",
                path.to_str().unwrap(),
                "ls-tree",
                "-r",
                "--name-only",
                "HEAD",
            ],
            None,
        )
        .unwrap();
    out.ensure_success().unwrap();
    out.stdout_str()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn git_show(root: &std::path::Path, owner: &str, repo: &str, spec: &str) -> String {
    let git = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    let path = root.join(format!("{owner}/{repo}.git"));
    let out = git
        .run(&["--git-dir", path.to_str().unwrap(), "show", spec], None)
        .unwrap();
    out.ensure_success().unwrap();
    out.stdout_str()
}

#[tokio::test]
async fn rename_requires_admin_version_and_keeps_disk_and_db_in_step() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "rn_owner", "rn_owner@example.com").await;
    let (writer, _) = register_full(&base, "rn_writer", "rn_writer@example.com").await;
    let (repo_id, original) = initialised_repo(&base, &owner, "old-name").await;
    add_writer(&base, &owner, "rn_owner", "old-name", "rn_writer").await;
    create_repo(&base, &owner, "taken").await;
    let client = reqwest::Client::new();
    let url = format!("{base}/api/v1/repos/rn_owner/old-name");
    let version = original["settings_version"].as_str().unwrap().to_string();

    // Non-admin writer cannot rename.
    let forbidden = client
        .post(format!("{url}/rename"))
        .bearer_auth(&writer)
        .json(&json!({"new_name": "renamed", "expected_version": version}))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);

    // Invalid names are rejected before any move.
    for bad in ["../escape", "a/b", "", ".", "bad name"] {
        let resp = client
            .post(format!("{url}/rename"))
            .bearer_auth(&owner)
            .json(&json!({"new_name": bad, "expected_version": version}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "invalid name {bad:?}");
    }

    // Existing sibling name conflicts and changes nothing.
    let taken = client
        .post(format!("{url}/rename"))
        .bearer_auth(&owner)
        .json(&json!({"new_name": "taken", "expected_version": version}))
        .send()
        .await
        .unwrap();
    assert_eq!(taken.status(), 409);
    assert!(root.join("rn_owner/old-name.git").exists());

    // Stale settings version conflicts.
    let stale = client
        .post(format!("{url}/rename"))
        .bearer_auth(&owner)
        .json(&json!({"new_name": "renamed", "expected_version": "stale"}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 409);

    // A directory sitting at the destination without a live DB row blocks.
    std::fs::create_dir_all(root.join("rn_owner/occupied.git")).unwrap();
    let occupied = client
        .post(format!("{url}/rename"))
        .bearer_auth(&owner)
        .json(&json!({"new_name": "occupied", "expected_version": version}))
        .send()
        .await
        .unwrap();
    assert_eq!(occupied.status(), 409);
    assert!(root.join("rn_owner/old-name.git").exists());
    std::fs::remove_dir_all(root.join("rn_owner/occupied.git")).unwrap();

    // Successful rename moves the directory, updates the row and version.
    let renamed = client
        .post(format!("{url}/rename"))
        .bearer_auth(&owner)
        .json(&json!({"new_name": "new-name", "expected_version": version}))
        .send()
        .await
        .unwrap();
    assert_eq!(renamed.status(), 200);
    let body: Value = renamed.json().await.unwrap();
    assert_eq!(body["name"], "new-name");
    assert_eq!(body["id"], repo_id);
    assert_ne!(body["settings_version"], version);

    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        404,
        "old route must no longer resolve"
    );
    assert!(!root.join("rn_owner/old-name.git").exists());
    assert!(root.join("rn_owner/new-name.git").exists());
    let fetched: Value = client
        .get(format!("{base}/api/v1/repos/rn_owner/new-name"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched["name"], "new-name");
    assert_eq!(fetched["settings_version"], body["settings_version"]);

    // Renaming to the current name is an error, not a silent no-op.
    let same = client
        .post(format!("{base}/api/v1/repos/rn_owner/new-name/rename"))
        .bearer_auth(&owner)
        .json(&json!({
            "new_name": "new-name",
            "expected_version": body["settings_version"],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(same.status(), 400);
}

#[tokio::test]
async fn concurrent_renames_have_one_winner() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "rn_race", "rn_race@example.com").await;
    let (_id, original) = initialised_repo(&base, &owner, "race-old").await;
    let version = original["settings_version"].as_str().unwrap().to_string();
    let url = format!("{base}/api/v1/repos/rn_race/race-old/rename");
    let client = reqwest::Client::new();
    let first = client
        .post(&url)
        .bearer_auth(&owner)
        .json(&json!({"new_name": "race-a", "expected_version": version}))
        .send();
    let second = client
        .post(&url)
        .bearer_auth(&owner)
        .json(&json!({"new_name": "race-b", "expected_version": version}))
        .send();
    let (a, b) = tokio::join!(first, second);
    let statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    assert_eq!(
        statuses.iter().filter(|s| **s == 200).count(),
        1,
        "{statuses:?}"
    );
    assert_eq!(
        statuses.iter().filter(|s| **s == 409).count(),
        1,
        "{statuses:?}"
    );
    let winner = if statuses[0] == 200 {
        "race-a"
    } else {
        "race-b"
    };
    let loser = if winner == "race-a" {
        "race-b"
    } else {
        "race-a"
    };
    assert!(root.join(format!("rn_race/{winner}.git")).exists());
    assert!(!root.join(format!("rn_race/{loser}.git")).exists());
    assert!(!root.join("rn_race/race-old.git").exists());
    assert_eq!(
        client
            .get(format!("{base}/api/v1/repos/rn_race/{winner}"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn archive_is_read_only_for_everyone_until_admin_unarchives() {
    let (base, _db, _root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "arc_owner", "arc_owner@example.com").await;
    let (writer, _) = register_full(&base, "arc_writer", "arc_writer@example.com").await;
    let (stranger, _) = register_full(&base, "arc_other", "arc_other@example.com").await;
    let (repo_id, created) = initialised_repo(&base, &owner, "archive-me").await;
    add_writer(&base, &owner, "arc_owner", "archive-me", "arc_writer").await;
    let client = reqwest::Client::new();
    let base_url = format!("{base}/api/v1/repos/arc_owner/archive-me");

    // Writes work before archiving.
    let issue_url = format!("{base_url}/issues");
    assert_eq!(
        client
            .post(&issue_url)
            .bearer_auth(&writer)
            .json(&json!({"title": "before archive"}))
            .send()
            .await
            .unwrap()
            .status(),
        201
    );

    // Non-admin cannot archive.
    assert_eq!(
        client
            .post(format!("{base_url}/archive"))
            .bearer_auth(&writer)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    let archived = client
        .post(format!("{base_url}/archive"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(archived.status(), 200);
    let archived_body: Value = archived.json().await.unwrap();
    assert_eq!(archived_body["archived"], true);
    assert_eq!(archived_body["id"], repo_id);
    assert_eq!(created["archived"], false);

    // Reads still work, including anonymous archive download.
    let fetched: Value = client
        .get(&base_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched["archived"], true);
    let download = client
        .get(format!("{base_url}/archive/main.tar.gz"))
        .send()
        .await
        .unwrap();
    assert_eq!(download.status(), 200, "archive download is a read");

    // Every representative write is refused with a clear archived message.
    let issue = client
        .post(&issue_url)
        .bearer_auth(&owner)
        .json(&json!({"title": "blocked"}))
        .send()
        .await
        .unwrap();
    assert_eq!(issue.status(), 403);
    let issue_body: Value = issue.json().await.unwrap();
    assert!(
        issue_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("archived"),
        "{issue_body}"
    );
    for (method, path, body) in [
        ("POST", "/labels", Some(json!({"name": "blocked"}))),
        (
            "POST",
            "/contents/blocked.txt",
            Some(json!({"content": "blocked", "message": "blocked"})),
        ),
        (
            "POST",
            "/releases",
            Some(json!({"tag_name": "v1", "name": "v1"})),
        ),
        (
            "POST",
            "/wiki",
            Some(json!({"title": "Home", "content": "blocked"})),
        ),
        ("POST", "/milestones", Some(json!({"title": "blocked"}))),
    ] {
        let request = match method {
            "POST" => client.post(format!("{base_url}{path}")).bearer_auth(&owner),
            _ => unreachable!(),
        };
        let resp = request.json(&body.unwrap()).send().await.unwrap();
        assert_eq!(resp.status(), 403, "{method} {path}");
    }
    // Settings updates are also refused while archived.
    let version = fetched["settings_version"].as_str().unwrap();
    assert_eq!(
        client
            .patch(&base_url)
            .bearer_auth(&owner)
            .json(&json!({"expected_version": version, "description": "blocked"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    // A stranger learns nothing about the archive state through write denial.
    assert_eq!(
        client
            .post(&issue_url)
            .bearer_auth(&stranger)
            .json(&json!({"title": "blocked"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // Only an admin may unarchive.
    assert_eq!(
        client
            .post(format!("{base_url}/unarchive"))
            .bearer_auth(&writer)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let unarchived = client
        .post(format!("{base_url}/unarchive"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(unarchived.status(), 200);
    let unarchived_body: Value = unarchived.json().await.unwrap();
    assert_eq!(unarchived_body["archived"], false);

    // Writes work again after unarchive.
    assert_eq!(
        client
            .post(&issue_url)
            .bearer_auth(&writer)
            .json(&json!({"title": "after unarchive"}))
            .send()
            .await
            .unwrap()
            .status(),
        201
    );
}

#[tokio::test]
async fn templates_respect_visibility_and_keep_the_template_branch() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "tpl_owner", "tpl_owner@example.com").await;
    let (other, _) = register_full(&base, "tpl_other", "tpl_other@example.com").await;
    let client = reqwest::Client::new();

    // A public template on a non-default branch with a README.
    let (_tpl_id, template) = create_with(
        &base,
        &owner,
        json!({
            "name": "tpl",
            "auto_init": true,
            "default_branch": "develop",
            "readme": "default",
            "description": "starter"
        }),
    )
    .await;
    let tpl_id = template["id"].as_i64().unwrap();
    // Not a template until explicitly marked.
    let not_marked = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&other)
        .json(&json!({"name": "copy-unmarked", "template_repo_id": tpl_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(not_marked.status(), 400);

    assert_eq!(
        client
            .put(format!("{base}/api/v1/repos/tpl_owner/tpl/template"))
            .bearer_auth(&other)
            .json(&json!({"is_template": true}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let marked = client
        .put(format!("{base}/api/v1/repos/tpl_owner/tpl/template"))
        .bearer_auth(&owner)
        .json(&json!({"is_template": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(marked.status(), 200);
    assert_eq!(marked.json::<Value>().await.unwrap()["is_template"], true);

    // Available templates list includes the public template for another user.
    let available: Value = client
        .get(format!("{base}/api/v1/repos/templates/available"))
        .bearer_auth(&other)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(available["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == tpl_id));

    // Copy from template: files and the template's default branch carry over.
    let (copy_id, copy) = create_with(
        &base,
        &other,
        json!({"name": "copy", "template_repo_id": tpl_id}),
    )
    .await;
    assert_eq!(copy["default_branch"], "develop", "template branch kept");
    let copy_files = tree_files(&root, "tpl_other", "copy");
    assert!(
        copy_files.contains(&"README.md".to_string()),
        "{copy_files:?}"
    );
    assert_eq!(copy_id, copy["id"].as_i64().unwrap());

    // A private template is invisible in the list and cannot be copied by id.
    let (private_id, _) = create_with(
        &base,
        &owner,
        json!({"name": "private-tpl", "is_private": true, "auto_init": true}),
    )
    .await;
    assert_eq!(
        client
            .put(format!(
                "{base}/api/v1/repos/tpl_owner/private-tpl/template"
            ))
            .bearer_auth(&owner)
            .json(&json!({"is_template": true}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let available: Value = client
        .get(format!("{base}/api/v1/repos/templates/available"))
        .bearer_auth(&other)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!available["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == private_id));
    let denied = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&other)
        .json(&json!({"name": "stolen", "template_repo_id": private_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    assert!(!root.join("tpl_other/stolen.git").exists());
    // The owner can still copy their own private template.
    create_with(
        &base,
        &owner,
        json!({"name": "own-copy", "template_repo_id": private_id}),
    )
    .await;

    // Unknown template id is 404.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name": "missing", "template_repo_id": 999_999}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // A template has no branch with the requested default name: refused and
    // no storage is left behind.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&other)
            .json(&json!({
                "name": "bad-branch",
                "template_repo_id": tpl_id,
                "default_branch": "nope"
            }))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert!(!root.join("tpl_other/bad-branch.git").exists());

    // Unknown README/license/gitignore keys are rejected before storage.
    for (field, value) in [
        ("readme", "does-not-exist"),
        ("license", "does-not-exist"),
        ("gitignores", "rust,does-not-exist"),
    ] {
        let mut body = json!({"name": "bad-key", "auto_init": true});
        body[field] = json!(value);
        assert_eq!(
            client
                .post(format!("{base}/api/v1/repos"))
                .bearer_auth(&owner)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            400,
            "{field}={value}"
        );
        assert!(!root.join("tpl_owner/bad-key.git").exists());
    }
}

#[tokio::test]
async fn auto_init_options_render_readme_license_and_gitignore() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "init_owner", "init_owner@example.com").await;
    let (id, repo) = create_with(
        &base,
        &owner,
        json!({
            "name": "seeded",
            "auto_init": true,
            "readme": "default",
            "license": "mit",
            "gitignores": "rust, python, rust"
        }),
    )
    .await;
    assert_eq!(repo["id"], id);
    let files = tree_files(&root, "init_owner", "seeded");
    for expected in ["README.md", "LICENSE", ".gitignore"] {
        assert!(
            files.contains(&expected.to_string()),
            "missing {expected}: {files:?}"
        );
    }
    let ignored = git_show(&root, "init_owner", "seeded", "HEAD:.gitignore");
    assert!(
        ignored.contains("target") || ignored.contains("Cargo"),
        "{ignored}"
    );
    let license = git_show(&root, "init_owner", "seeded", "HEAD:LICENSE");
    assert!(license.contains("MIT License"), "{license}");

    // Template option catalogs expose the keys the create command accepts.
    for (path, key) in [
        ("gitignores", "rust"),
        ("licenses", "mit"),
        ("readmes", "default"),
        ("labels", "default"),
    ] {
        let catalog: Value = reqwest::Client::new()
            .get(format!("{base}/api/v1/repos/templates/{path}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            catalog["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["key"] == key),
            "{path} missing {key}"
        );
    }
}

#[tokio::test]
async fn fork_sync_fast_forwards_and_refuses_divergence_and_protection() {
    let (base, _db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "fs_owner", "fs_owner@example.com").await;
    let (forker, forker_id) = register_full(&base, "fs_forker", "fs_forker@example.com").await;
    let (stranger, _) = register_full(&base, "fs_other", "fs_other@example.com").await;
    let client = reqwest::Client::new();
    let (upstream_id, _) = initialised_repo(&base, &owner, "upstream").await;

    let fork_resp = client
        .post(format!("{base}/api/v1/repos/fs_owner/upstream/fork"))
        .bearer_auth(&forker)
        .send()
        .await
        .unwrap();
    assert_eq!(fork_resp.status(), 202);
    let fork_body: Value = fork_resp.json().await.unwrap();
    assert_eq!(fork_body["origin_repo_id"], upstream_id);
    assert_eq!(fork_body["owner_id"], forker_id);
    let fork_id = fork_body["id"].as_i64().unwrap();
    let sync_url = format!("{base}/api/v1/repos/fs_forker/upstream/fork/sync");

    // Initial state: fork already contains the upstream tip.
    let up_to_date: Value = client
        .post(&sync_url)
        .bearer_auth(&forker)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(up_to_date["status"], "up_to_date");
    assert_eq!(up_to_date["source_repository"], "fs_owner/upstream");
    assert_eq!(up_to_date["target_repository"], "fs_forker/upstream");
    assert_eq!(up_to_date["source_repo_id"], upstream_id);
    assert_eq!(up_to_date["target_repo_id"], fork_id);
    assert_eq!(up_to_date["updated"], false);

    // Advance upstream with a new commit.
    let advance = client
        .post(format!("{base}/api/v1/repos/fs_owner/upstream/contents/up.txt"))
        .bearer_auth(&owner)
        .json(&json!({"content": "upstream change\n", "message": "advance upstream", "branch": "main"}))
        .send()
        .await
        .unwrap();
    assert!(advance.status().is_success(), "{}", advance.status());
    let upstream_tip: Value = client
        .get(format!("{base}/api/v1/repos/fs_owner/upstream/branches"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let _ = upstream_tip;
    let git = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    let upstream_sha = {
        let out = git
            .run(
                &[
                    "--git-dir",
                    root.join("fs_owner/upstream.git").to_str().unwrap(),
                    "rev-parse",
                    "refs/heads/main",
                ],
                None,
            )
            .unwrap();
        out.ensure_success().unwrap();
        out.stdout_str().trim().to_string()
    };

    // Stranger cannot sync someone else's fork.
    assert_eq!(
        client
            .post(&sync_url)
            .bearer_auth(&stranger)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    let synced: Value = client
        .post(&sync_url)
        .bearer_auth(&forker)
        .json(&json!({"branch": "main"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(synced["status"], "synced");
    assert_eq!(synced["updated"], true);
    assert_eq!(synced["source_sha"], upstream_sha);
    assert_ne!(synced["previous_sha"], synced["source_sha"]);
    let fork_sha = {
        let out = git
            .run(
                &[
                    "--git-dir",
                    root.join("fs_forker/upstream.git").to_str().unwrap(),
                    "rev-parse",
                    "refs/heads/main",
                ],
                None,
            )
            .unwrap();
        out.ensure_success().unwrap();
        out.stdout_str().trim().to_string()
    };
    assert_eq!(fork_sha, upstream_sha);

    // Missing upstream branch is 404.
    assert_eq!(
        client
            .post(&sync_url)
            .bearer_auth(&forker)
            .json(&json!({"branch": "does-not-exist"}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Diverge the fork: commit locally on the fork.
    let diverge = client
        .post(format!(
            "{base}/api/v1/repos/fs_forker/upstream/contents/fork.txt"
        ))
        .bearer_auth(&forker)
        .json(&json!({"content": "fork only\n", "message": "fork commit", "branch": "main"}))
        .send()
        .await
        .unwrap();
    assert!(diverge.status().is_success(), "{}", diverge.status());
    let fork_only_sha = {
        let out = git
            .run(
                &[
                    "--git-dir",
                    root.join("fs_forker/upstream.git").to_str().unwrap(),
                    "rev-parse",
                    "refs/heads/main",
                ],
                None,
            )
            .unwrap();
        out.ensure_success().unwrap();
        out.stdout_str().trim().to_string()
    };

    // Fork ahead of upstream (not diverged yet): report ahead and change nothing.
    let ahead: Value = client
        .post(&sync_url)
        .bearer_auth(&forker)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ahead["status"], "ahead");

    // Advance upstream again -> histories diverged -> 409, fork ref unchanged.
    let advance2 = client
        .post(format!(
            "{base}/api/v1/repos/fs_owner/upstream/contents/up2.txt"
        ))
        .bearer_auth(&owner)
        .json(&json!({"content": "upstream more\n", "message": "advance again", "branch": "main"}))
        .send()
        .await
        .unwrap();
    assert!(advance2.status().is_success(), "{}", advance2.status());
    let diverged = client
        .post(&sync_url)
        .bearer_auth(&forker)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(diverged.status(), 409);
    let diverged_body: Value = diverged.json().await.unwrap();
    assert!(
        diverged_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("diverged"),
        "{diverged_body}"
    );
    let fork_after = {
        let out = git
            .run(
                &[
                    "--git-dir",
                    root.join("fs_forker/upstream.git").to_str().unwrap(),
                    "rev-parse",
                    "refs/heads/main",
                ],
                None,
            )
            .unwrap();
        out.ensure_success().unwrap();
        out.stdout_str().trim().to_string()
    };
    assert_eq!(fork_after, fork_only_sha, "refused sync must not overwrite");

    // Branch protection on the fork refuses sync even when fast-forwardable.
    let (forker2, _) = register_full(&base, "fs_forker2", "fs_forker2@example.com").await;
    let fork2 = client
        .post(format!("{base}/api/v1/repos/fs_owner/upstream/fork"))
        .bearer_auth(&forker2)
        .send()
        .await
        .unwrap();
    assert_eq!(fork2.status(), 202);
    let sync_url2 = format!("{base}/api/v1/repos/fs_forker2/upstream/fork/sync");
    assert!(client
        .post(format!(
            "{base}/api/v1/repos/fs_forker2/upstream/branches/protection"
        ))
        .bearer_auth(&forker2)
        .json(&json!({"branch_name": "main", "require_pr": true}))
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    let protected = client
        .post(&sync_url2)
        .bearer_auth(&forker2)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(protected.status(), 409);
    let protected_body: Value = protected.json().await.unwrap();
    assert!(
        protected_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("branch protection"),
        "{protected_body}"
    );

    // Non-fork repo is refused with a clear message (mirror refresh is not sync).
    let plain = client
        .post(format!("{base}/api/v1/repos/fs_owner/upstream/fork/sync"))
        .bearer_auth(&owner)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 400);
    let plain_body: Value = plain.json().await.unwrap();
    assert!(
        plain_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not a fork"),
        "{plain_body}"
    );

    // Archived fork is read-only and cannot be synced.
    let archive = client
        .post(format!("{base}/api/v1/repos/fs_forker2/upstream/archive"))
        .bearer_auth(&forker2)
        .send()
        .await
        .unwrap();
    assert_eq!(archive.status(), 200);
    let archived_sync = client
        .post(&sync_url2)
        .bearer_auth(&forker2)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(archived_sync.status(), 403);
    let archived_body: Value = archived_sync.json().await.unwrap();
    assert!(
        archived_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("archived"),
        "{archived_body}"
    );
}

const PW: &str = "Qz7$wRtm";

fn git_ok(args: &[&str], cwd: Option<&std::path::Path>) -> String {
    let gateway = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    let out = gateway.run(args, cwd).unwrap();
    if !out.success() {
        panic!("git {:?} failed: {}", args, out.stderr_str());
    }
    out.stdout_str().trim().to_string()
}

fn git_fails(args: &[&str], cwd: Option<&std::path::Path>) -> String {
    let gateway = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    match gateway.run(args, cwd) {
        Ok(out) if out.success() => panic!("git {:?} unexpectedly succeeded", args),
        Ok(out) => out.stderr_str(),
        Err(error) => error.to_string(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_http_respects_archive_and_follows_rename() {
    let base = common::spawn_test_app().await;
    let token = common::register_user(&base, "gitlife", "gitlife@example.com", PW).await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&token)
        .json(&json!({"name": "live", "auto_init": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let created: Value = created.json().await.unwrap();
    let version = created["settings_version"].as_str().unwrap().to_string();

    let url = base.replacen("http://", &format!("http://gitlife:{}@", token), 1);
    let old_remote = format!("{url}/gitlife/live.git");
    let work = tempfile::tempdir().unwrap();
    git_ok(
        &["clone", &old_remote, &work.path().to_string_lossy()],
        None,
    );
    let path = work.path();
    git_ok(&["config", "user.name", "Git Life"], Some(path));
    git_ok(&["config", "user.email", "gitlife@example.com"], Some(path));
    std::fs::write(path.join("one.txt"), "one\n").unwrap();
    git_ok(&["add", "one.txt"], Some(path));
    git_ok(&["commit", "-m", "one"], Some(path));
    git_ok(&["push", "origin", "HEAD:main"], Some(path));
    let first_sha = git_ok(&["rev-parse", "HEAD"], Some(path));

    // Archive: pushes are refused while clone/fetch still work.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/repos/gitlife/live/archive"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    std::fs::write(path.join("blocked.txt"), "blocked\n").unwrap();
    git_ok(&["add", "blocked.txt"], Some(path));
    git_ok(&["commit", "-m", "blocked"], Some(path));
    let blocked_err = git_fails(&["push", "origin", "HEAD:main"], Some(path));
    let read_dir = tempfile::tempdir().unwrap();
    git_ok(
        &["clone", &old_remote, &read_dir.path().to_string_lossy()],
        None,
    );
    assert_eq!(
        git_ok(&["rev-parse", "HEAD"], Some(read_dir.path())),
        first_sha,
        "archived clone must read the old tip; push error: {blocked_err}"
    );

    // Unarchive and push again.
    assert_eq!(
        client
            .post(format!("{base}/api/v1/repos/gitlife/live/unarchive"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    git_ok(&["push", "origin", "HEAD:main"], Some(path));
    let second_sha = git_ok(&["rev-parse", "HEAD"], Some(path));

    // Rename: old URL stops resolving, new URL clones the pushed commit.
    let renamed = client
        .post(format!("{base}/api/v1/repos/gitlife/live/rename"))
        .bearer_auth(&token)
        .json(&json!({"new_name": "moved", "expected_version": version}))
        .send()
        .await
        .unwrap();
    assert_eq!(renamed.status(), 200, "{:?}", renamed.text().await);
    let new_remote = format!("{url}/gitlife/moved.git");
    let clone_after = tempfile::tempdir().unwrap();
    git_ok(
        &["clone", &new_remote, &clone_after.path().to_string_lossy()],
        None,
    );
    assert_eq!(
        git_ok(&["rev-parse", "HEAD"], Some(clone_after.path())),
        second_sha
    );
    let old_clone = tempfile::tempdir().unwrap();
    git_fails(
        &["clone", &old_remote, &old_clone.path().to_string_lossy()],
        None,
    );
    // Push still works on the new URL.
    std::fs::write(path.join("two.txt"), "two\n").unwrap();
    git_ok(&["add", "two.txt"], Some(path));
    git_ok(&["commit", "-m", "two"], Some(path));
    git_ok(&["push", &new_remote, "HEAD:main"], Some(path));
}

/// Archive protection must also cover changes initiated at a different
/// repository's URL, which cannot be rejected by the destination's middleware.
#[tokio::test]
async fn archive_blocks_incoming_issue_transfers_and_ci_configuration() {
    let (base, _, _) = spawn_test_app_with_root().await;
    let user = "archive_integration";
    let (owner, _) = register_full(&base, user, "archive_integration@example.test").await;
    create_repo(&base, &owner, "source").await;
    let destination = create_repo(&base, &owner, "destination").await;
    let (issue_id, number) = common::create_issue(&base, &owner, user, "source", "Move me").await;
    let client = reqwest::Client::new();
    let repos = format!("{base}/api/v1/repos/{user}");
    let change_state = |action: &str| {
        client
            .post(format!("{repos}/destination/{action}"))
            .bearer_auth(&owner)
    };
    let transfer = || {
        client
            .post(format!("{repos}/source/issues/{number}/transfer"))
            .bearer_auth(&owner)
            .json(&json!({"new_owner": user, "repo_name": "destination"}))
    };
    let configure = || {
        client
            .put(format!("{repos}/destination/actions/variables/MODE"))
            .bearer_auth(&owner)
            .json(&json!({"value":"ci"}))
    };

    assert_eq!(change_state("archive").send().await.unwrap().status(), 200);
    assert_eq!(transfer().send().await.unwrap().status(), 403);
    assert_eq!(configure().send().await.unwrap().status(), 403);
    assert_eq!(
        change_state("unarchive").send().await.unwrap().status(),
        200
    );
    let moved = transfer()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(moved["repo_id"], destination);
    assert_eq!(moved["id"], issue_id);
    assert!(configure().send().await.unwrap().status().is_success());
}
