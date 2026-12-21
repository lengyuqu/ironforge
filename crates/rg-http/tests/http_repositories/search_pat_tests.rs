//! Search and a repository-restricted personal access token.
//!
//! A token limited to some repositories is fail-closed on routes that cannot be
//! tied to one repository from the path alone. Global search is exactly such a
//! route: it spans every repository the caller can read, so the token's limit
//! cannot be enforced inside the handler. The repository-scoped commit search
//! *can* be tied to a repository, so it must work — and must only ever cover
//! the repository on the token's list.

use crate::common;

use common::{register_bootstrap_admin, register_full, spawn_test_app_with_db};
use std::path::Path;

fn git(args: &[&str], dir: Option<&Path>) {
    let gateway = rg_git::cli_gateway::global_gateway()
        .as_ref()
        .expect("global git gateway");
    gateway
        .run(args, dir)
        .expect("run git")
        .ensure_success()
        .expect("git command failed");
}

async fn create_repo(base: &str, token: &str, name: &str, private: bool) -> i64 {
    let created = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "name": name, "is_private": private }))
        .send()
        .await
        .expect("create repo");
    assert_eq!(created.status(), 201, "create {name}");
    created.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

/// Push one commit into the repository's bare directory.
fn seed(bare: &Path, marker: &str) {
    let worktree = tempfile::tempdir().expect("worktree");
    let path = worktree.path();
    git(
        &["init", "--initial-branch=main", &path.to_string_lossy()],
        None,
    );
    git(&["config", "user.email", "test@example.com"], Some(path));
    git(&["config", "user.name", "Test"], Some(path));
    std::fs::write(path.join("a.txt"), format!("{marker}\n")).unwrap();
    git(&["add", "."], Some(path));
    git(&["commit", "-m", marker], Some(path));
    git(
        &["remote", "add", "origin", &bare.to_string_lossy()],
        Some(path),
    );
    git(&["push", "origin", "main"], Some(path));
}

/// Mint a PAT limited to `repos` and return its plaintext.
async fn restricted_token(base: &str, owner_token: &str, repos: &[&str]) -> String {
    let created = reqwest::Client::new()
        .post(format!("{base}/api/v1/users/tokens"))
        .bearer_auth(owner_token)
        .json(&serde_json::json!({
            "name": "search-limited",
            "scopes": "repo:read",
            "repos": repos,
        }))
        .send()
        .await
        .expect("create token");
    assert_eq!(created.status(), 201, "create restricted token");
    let body: serde_json::Value = created.json().await.unwrap();
    body["token"]
        .as_str()
        .expect("token in response")
        .to_string()
}

#[tokio::test]
async fn a_repository_limited_token_is_refused_by_the_global_search() {
    let (base, _db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (owner, _) = register_full(&base, "patowner", "patowner@example.com").await;
    create_repo(&base, &owner, "allowed", false).await;
    create_repo(&base, &owner, "other", false).await;
    let limited = restricted_token(&base, &owner, &["patowner/allowed"]).await;

    let response = reqwest::Client::new()
        .get(format!("{base}/api/v1/search?q=needle"))
        .bearer_auth(&limited)
        .send()
        .await
        .expect("search request");
    assert!(
        !response.status().is_success(),
        "a repository-limited token must not reach the global search: {}",
        response.status()
    );
}

#[tokio::test]
async fn a_repository_limited_token_can_search_the_commits_of_its_repository() {
    let (base, _db, repo_root) = common::spawn_test_app_with_root().await;
    register_bootstrap_admin(&base).await;
    let (owner, _) = register_full(&base, "patowner", "patowner@example.com").await;
    create_repo(&base, &owner, "allowed", false).await;
    create_repo(&base, &owner, "other", false).await;

    seed(&repo_root.join("patowner/allowed.git"), "needle in allowed");
    seed(&repo_root.join("patowner/other.git"), "needle in other");

    let limited = restricted_token(&base, &owner, &["patowner/allowed"]).await;
    let client = reqwest::Client::new();

    let allowed = client
        .get(format!(
            "{base}/api/v1/repos/patowner/allowed/search/commits?q=needle"
        ))
        .bearer_auth(&limited)
        .send()
        .await
        .expect("commit search");
    assert_eq!(allowed.status(), 200, "the allowed repository is reachable");
    let body: serde_json::Value = allowed.json().await.unwrap();
    assert_eq!(body["total"], 1, "{body}");

    let refused = client
        .get(format!(
            "{base}/api/v1/repos/patowner/other/search/commits?q=needle"
        ))
        .bearer_auth(&limited)
        .send()
        .await
        .expect("commit search");
    assert!(
        !refused.status().is_success(),
        "a repository off the token's list must be refused: {}",
        refused.status()
    );
}

#[tokio::test]
async fn an_archived_repository_stays_searchable_but_is_flagged() {
    let (base, _db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (owner, _) = register_full(&base, "archowner", "archowner@example.com").await;
    create_repo(&base, &owner, "archivedrepo", false).await;

    // Archiving hides nothing: it only stops writes. Search must still find it,
    // and `archived:` must be able to select or exclude it.
    let archived = reqwest::Client::new()
        .post(format!(
            "{base}/api/v1/repos/archowner/archivedrepo/archive"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .expect("archive repo");
    assert!(
        archived.status().is_success(),
        "archive: {}",
        archived.status()
    );

    let client = reqwest::Client::new();
    let found = client
        .get(format!("{base}/api/v1/search?q=archivedrepo&type=repos"))
        .bearer_auth(&owner)
        .send()
        .await
        .expect("search");
    assert_eq!(found.status(), 200);
    let body: serde_json::Value = found.json().await.unwrap();
    assert_eq!(
        body["total"], 1,
        "an archived repository is still visible: {body}"
    );

    let only_archived = client
        .get(format!(
            "{base}/api/v1/search?q=archivedrepo&type=repos&archived=true"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .expect("search");
    let body: serde_json::Value = only_archived.json().await.unwrap();
    assert_eq!(body["total"], 1, "{body}");

    let only_live = client
        .get(format!(
            "{base}/api/v1/search?q=archivedrepo&type=repos&archived=false"
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .expect("search");
    let body: serde_json::Value = only_live.json().await.unwrap();
    assert_eq!(body["total"], 0, "{body}");
}
