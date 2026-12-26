//! Commit search: real git history, ref handling, path and author filters,
//! paging, and the bound that keeps a deep walk honest.

use crate::common;

use common::{create_repo, register_bootstrap_admin, register_full, spawn_test_app_with_db};
use std::path::Path;

/// Run a git command through the sanctioned gateway (`rg-git` forbids
/// spawning `git` directly outside `cli_gateway.rs`).
fn git(args: &[&str], dir: Option<&Path>) {
    let gateway = rg_git::cli_gateway::global_gateway()
        .as_ref()
        .expect("global git gateway");
    let output = gateway.run(args, dir).expect("run git");
    output.ensure_success().expect("git command failed");
}

struct Env {
    base: String,
    token: String,
    bare: std::path::PathBuf,
    _root: tempfile::TempDir,
}

async fn env(repo: &str) -> Env {
    let (db, dir) = common::setup_test_db().await;
    let repo_root = dir.path().join("repos");
    std::fs::create_dir_all(&repo_root).unwrap();
    let app = rg_http::create_router_for_test(common::build_test_app_state(
        db.clone(),
        repo_root.clone(),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _db = db;
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    register_bootstrap_admin(&base).await;
    let (token, _) = register_full(&base, "commit_owner", "commit_owner@example.com").await;
    create_repo(&base, &token, repo).await;
    let bare = repo_root.join(format!("commit_owner/{repo}.git"));
    Env {
        base,
        token,
        bare,
        _root: dir,
    }
}

/// Seed `count` commits, each touching `src/mN.txt`, with distinct messages
/// and distinct author dates so ordering is unambiguous.
fn seed_commits(bare: &Path, count: usize, prefix: &str) {
    let worktree = tempfile::tempdir().expect("worktree");
    let path = worktree.path();
    git(
        &["init", "--initial-branch=main", &path.to_string_lossy()],
        None,
    );
    git(&["config", "user.email", "test@example.com"], Some(path));
    git(&["config", "user.name", "Test Author"], Some(path));
    let mut clock = 1_700_000_000i64;
    for n in 0..count {
        let file = path.join(format!("src/m{n}.txt"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("line {n}\n")).unwrap();
        git(&["add", "."], Some(path));
        clock += 60;
        let date = format!("{clock} +0000");
        let env = [
            ("GIT_AUTHOR_DATE", date.as_str()),
            ("GIT_COMMITTER_DATE", date.as_str()),
        ];
        let gateway = rg_git::cli_gateway::global_gateway()
            .as_ref()
            .expect("global git gateway");
        gateway
            .run_with_env(
                &["commit", "-m", &format!("{prefix} {n}"), "--allow-empty"],
                Some(path),
                &env,
            )
            .expect("run git commit")
            .ensure_success()
            .expect("git commit failed");
    }
    git(
        &["remote", "add", "origin", &bare.to_string_lossy()],
        Some(path),
    );
    git(&["push", "origin", "main"], Some(path));
}

async fn get(env: &Env, url: &str) -> (u16, serde_json::Value) {
    let resp = reqwest::Client::new()
        .get(format!("{}{url}", env.base))
        .bearer_auth(&env.token)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(serde_json::Value::Null))
}

fn messages(body: &serde_json::Value) -> Vec<String> {
    body["commits"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row["message"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn commit_search_matches_the_subject_and_reports_the_ref() {
    let env = env("commit-basic").await;
    seed_commits(&env.bare, 4, "needle");

    let (status, body) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-basic/search/commits?q=needle",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["total"], 4);
    assert_eq!(body["ref"], "refs/heads/main");
    assert_eq!(body["commit_sha"].as_str().unwrap().len(), 40);
    assert!(
        body.get("scan_bounded").is_none(),
        "legacy envelope stays unchanged"
    );
    assert!(body.get("repository_id").is_none());
    assert!(body.get("scope_guarded").is_none());
    // Newest first by default.
    assert_eq!(
        messages(&body),
        vec!["needle 3", "needle 2", "needle 1", "needle 0"]
    );
    let (status, bounded) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-basic/search/commits?q=needle&bounded=true",
    )
    .await;
    assert_eq!(status, 200, "{bounded}");
    assert_eq!(bounded["scan_bounded"], true);
    assert_eq!(bounded["scope_guarded"], true);
    assert!(bounded["repository_id"].as_i64().is_some());
}

#[tokio::test]
async fn bounded_commit_pages_sort_by_author_date_before_cutting_the_page() {
    let env = env("commit-order").await;
    let worktree = tempfile::tempdir().unwrap();
    let dir = worktree.path();
    git(&["init", "--initial-branch=main"], Some(dir));
    git(&["config", "user.email", "test@example.com"], Some(dir));
    git(&["config", "user.name", "Test"], Some(dir));
    for (subject, date) in [
        ("first", "2026-02-01T00:00:00Z"),
        ("second", "2026-02-01T00:00:00Z"),
        ("last", "2026-01-01T00:00:00Z"),
    ] {
        git(
            &["commit", "--allow-empty", "-m", subject, "--date", date],
            Some(dir),
        );
    }
    git(&["push", env.bare.to_str().unwrap(), "main"], Some(dir));
    let endpoint = "/api/v1/repos/commit_owner/commit-order/search/commits";
    let mut hashes = Vec::new();
    for offset in 0..3 {
        let (status, page) = get(
            &env,
            &format!("{endpoint}?bounded=true&limit=1&offset={offset}"),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(page["total"], 3);
        hashes.push(page["commits"][0]["sha"].as_str().unwrap().to_string());
        if offset == 2 {
            assert_eq!(messages(&page), ["last"]);
        }
    }
    assert!(hashes[0] < hashes[1]);
    assert_ne!(hashes[1], hashes[2]);
    for qualifier in ["repo:elsewhere/other", "owner:elsewhere"] {
        assert_eq!(
            get(&env, &format!("{endpoint}?bounded=true&q={qualifier}"))
                .await
                .0,
            400
        );
    }
}

#[tokio::test]
async fn commit_search_pages_without_skipping_or_repeating() {
    let env = env("commit-page").await;
    seed_commits(&env.bare, 7, "needle");

    let mut collected: Vec<String> = Vec::new();
    for offset in [0, 3, 6] {
        let (status, body) = get(
            &env,
            &format!(
                "/api/v1/repos/commit_owner/commit-page/search/commits?q=needle&limit=3&offset={offset}"
            ),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["total"], 7, "total is the whole walk, not the page");
        collected.extend(messages(&body));
    }
    assert_eq!(
        collected,
        vec!["needle 6", "needle 5", "needle 4", "needle 3", "needle 2", "needle 1", "needle 0"]
    );
}

#[tokio::test]
async fn commit_search_filters_by_path_and_by_author() {
    let env = env("commit-filters").await;
    seed_commits(&env.bare, 3, "needle");

    for query in [
        "q=needle%20sort%3Acreated&sort=updated",
        "q=needle%20order%3Aasc&order=desc",
        "q=needle&author=",
        "q=needle&path=",
        "q=needle&sort=",
        "q=needle&order=",
    ] {
        let (status, body) = get(
            &env,
            &format!("/api/v1/repos/commit_owner/commit-filters/search/commits?{query}"),
        )
        .await;
        assert_eq!(status, 400, "{body}");
    }

    let (status, body) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-filters/search/commits?q=needle&path=src/m1.txt",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        messages(&body),
        vec!["needle 1"],
        "only m1.txt changed there"
    );

    let (status, body) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-filters/search/commits?q=needle&author=Test%20Author",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["total"], 3);

    let (status, body) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-filters/search/commits?q=needle&author=nobody",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["total"], 0);
}

#[tokio::test]
async fn commit_search_walks_an_explicit_ref() {
    let env = env("commit-ref").await;
    seed_commits(&env.bare, 3, "needle");

    let (_, default_page) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-ref/search/commits?q=needle",
    )
    .await;
    git(
        &[
            "--git-dir",
            &env.bare.to_string_lossy(),
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "tag",
            "-a",
            "search-tag",
            "-m",
            "tag",
            "refs/heads/main",
        ],
        None,
    );
    let (status, tagged) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-ref/search/commits?q=needle&ref=search-tag&bounded=true",
    )
    .await;
    assert_eq!(status, 200, "{tagged}");
    assert_eq!(tagged["commit_sha"], default_page["commit_sha"]);
    assert_eq!(tagged["total"], 3);

    // The first commit is reachable from its own SHA and from no later one.
    let (_, log) = get(&env, "/api/v1/repos/commit_owner/commit-ref/log?limit=100").await;
    let oldest = log["commits"].as_array().unwrap().last().unwrap()["sha"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = get(
        &env,
        &format!("/api/v1/repos/commit_owner/commit-ref/search/commits?q=needle&ref={oldest}"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["total"], 1,
        "walking from the first commit sees only it"
    );
    assert_eq!(messages(&body), vec!["needle 0"]);
    let (status, path_page) = get(&env, &format!("/api/v1/repos/commit_owner/commit-ref/search/commits?q=needle&ref={oldest}&path=src/m0.txt&bounded=true")).await;
    assert_eq!(status, 200, "{path_page}");
    assert_eq!(path_page["commit_sha"], oldest);
    assert_eq!(messages(&path_page), vec!["needle 0"]);

    let (status, _) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-ref/search/commits?q=needle&ref=no-such-ref",
    )
    .await;
    assert_eq!(
        status, 404,
        "an unknown ref is a not-found, not an empty page"
    );
}

#[tokio::test]
async fn commit_search_rejects_a_path_that_escapes_the_repository() {
    let env = env("commit-path").await;
    seed_commits(&env.bare, 2, "needle");
    let (status, body) = get(
        &env,
        "/api/v1/repos/commit_owner/commit-path/search/commits?q=needle&path=../etc/passwd",
    )
    .await;
    assert_eq!(status, 400, "{body}");
}

#[tokio::test]
async fn commit_search_requires_read_access_to_a_private_repository() {
    let (base, _db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (owner, _) = register_full(&base, "cowner", "cowner@example.com").await;
    let (other, _) = register_full(&base, "cother", "cother@example.com").await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner)
        .json(&serde_json::json!({ "name": "cprivate", "is_private": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);

    let url = format!("{base}/api/v1/repos/cowner/cprivate/search/commits?q=x");
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(&other)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
}
