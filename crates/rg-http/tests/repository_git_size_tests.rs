//! Default-branch size observations on SQLite, PostgreSQL and MySQL.

mod common;

use std::path::Path;

use rg_core::search::{
    filters::{Kind, SearchFilters},
    git_sizes,
    service::search,
};
use rg_db::entities::repository_git_size_observation as observation;
use sea_orm::{EntityTrait, Set};
use serde_json::{json, Value};

fn git(path: &Path, args: &[&str]) -> String {
    let output = rg_git::cli_gateway::global_gateway()
        .as_ref()
        .expect("Git command gateway")
        .run_with_env(
            args,
            Some(path),
            &[
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_AUTHOR_NAME", "Size Fixture"),
                ("GIT_AUTHOR_EMAIL", "fixture@example.invalid"),
                ("GIT_COMMITTER_NAME", "Size Fixture"),
                ("GIT_COMMITTER_EMAIL", "fixture@example.invalid"),
            ],
        )
        .expect("run fixture Git command");
    output
        .ensure_success()
        .expect("fixture Git command succeeded");
    output.stdout_str().trim().to_string()
}

async fn count(
    db: &sea_orm::DatabaseConnection,
    actor: Option<i64>,
    owner: &str,
    size: i64,
) -> i64 {
    let filter = SearchFilters::parse(&format!("owner:{owner} size:{size}"), Kind::Repos).unwrap();
    search(db, &filter, &[Kind::Repos], actor, 1, 100)
        .await
        .unwrap()
        .1
}

#[tokio::test]
async fn size_remains_unknown_until_observed_and_refreshes_after_invalidation() {
    let (base, db, root) = common::spawn_test_app_on_env_db_with_root().await;
    let name = format!("size{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    let (token, actor) =
        common::register_full(&base, &name, &format!("{name}@example.invalid")).await;
    let client = reqwest::Client::new();
    let mut repos = Vec::new();
    for repo in ["measured", "empty"] {
        let response = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&token)
            .json(
                &json!({"name":repo, "is_private":true, "auto_init":false,"default_branch":"main"}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::CREATED);
        repos.push(
            response.json::<Value>().await.unwrap()["id"]
                .as_i64()
                .unwrap(),
        );
    }

    let local = tempfile::tempdir().unwrap();
    let checkout = local.path();
    git(checkout, &["init", "-qb", "main"]);
    std::fs::write(checkout.join("history"), vec![b'x'; 1000]).unwrap();
    git(checkout, &["add", "history"]);
    git(checkout, &["commit", "-qm", "history"]);
    let parent = git(checkout, &["rev-parse", "HEAD"]);
    git(checkout, &["rm", "history"]);
    for file in ["a.txt", "b.txt"] {
        std::fs::write(checkout.join(file), b"bytes").unwrap();
    }
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 9000\n",
        "a".repeat(64)
    );
    std::fs::write(checkout.join("lfs-pointer"), &pointer).unwrap();
    git(checkout, &["add", "a.txt", "b.txt", "lfs-pointer"]);
    let blob = git(checkout, &["hash-object", "a.txt"]);
    git(
        checkout,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},shortcut"),
        ],
    );
    git(
        checkout,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{parent},submodule"),
        ],
    );
    git(checkout, &["commit", "-qm", "current"]);
    let bare = root.join(&name).join("measured.git");
    let bare = bare.to_str().unwrap();
    git(checkout, &["push", "-q", bare, "main"]);

    assert_eq!(count(&db, Some(actor), &name, 0).await, 0);
    let expected = 10 + pointer.len() as i64;
    git_sizes::refresh_due(&db, &root).await.unwrap();
    let observed = observation::Entity::find_by_id(repos[0])
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(observed.bytes, Some(expected));
    assert_eq!(count(&db, Some(actor), &name, expected).await, 1);
    assert_eq!(count(&db, None, &name, expected).await, 0);
    assert_eq!(count(&db, Some(actor), &name, 0).await, 0);

    std::fs::write(checkout.join("c.txt"), b"increment").unwrap();
    git(checkout, &["add", "c.txt"]);
    git(checkout, &["commit", "-qm", "new bytes"]);
    git(checkout, &["push", "-q", bare, "main"]);
    let new_oid = git(checkout, &["rev-parse", "HEAD"]);
    git_sizes::invalidate_default_ref(&db, repos[0], "main", &new_oid)
        .await
        .unwrap();
    assert_eq!(count(&db, Some(actor), &name, expected).await, 0);
    assert_eq!(count(&db, Some(actor), &name, 0).await, 0);
    git_sizes::refresh_due(&db, &root).await.unwrap();
    assert_eq!(count(&db, Some(actor), &name, expected + 9).await, 1);
    let current = observation::Entity::find_by_id(repos[0])
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.default_ref_oid.as_deref(), Some(new_oid.as_str()));
    git_sizes::invalidate_default_ref(&db, repos[0], "main", &new_oid)
        .await
        .unwrap();
    assert_eq!(count(&db, Some(actor), &name, expected + 9).await, 1);

    use sea_orm::ActiveModelTrait;
    let mut stale: observation::ActiveModel = current.into();
    stale.observed_at = Set(chrono::Utc::now() - chrono::TimeDelta::minutes(16));
    stale.update(&db).await.unwrap();
    assert_eq!(count(&db, Some(actor), &name, expected + 9).await, 0);
    assert_eq!(count(&db, Some(actor), &name, 0).await, 0);
    rg_db::run_migrations(&db).await.unwrap();
    let (first, second) = tokio::join!(
        git_sizes::refresh_due(&db, &root),
        git_sizes::refresh_due(&db, &root),
    );
    first.unwrap();
    second.unwrap();

    assert_eq!(count(&db, Some(actor), &name, expected + 9).await, 1);
}
