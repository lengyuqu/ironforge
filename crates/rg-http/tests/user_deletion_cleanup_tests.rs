//! Deleting an account must remove exactly the repositories the account owns,
//! and nothing else.
//!
//! The first version of this cleanup removed `{repo_root}/{username}` as a
//! whole. Nothing stops a user and an organization from sharing a name, and
//! both resolve to the same directory, so deleting the user destroyed the
//! organization's repositories: unrecoverable data loss. These tests pin the
//! scoped behaviour.

mod common;

use common::{register_bootstrap_admin, register_full, spawn_test_app_with_root};
use sea_orm::{ActiveModelTrait, Set};

/// Make an ordinary account a site administrator.
async fn promote(db: &rg_db::DatabaseConnection, user_id: i64) {
    let row = rg_db::ops::user_ops::find_by_id(db, user_id)
        .await
        .unwrap()
        .unwrap();
    let mut active: rg_db::entities::user::ActiveModel = row.into();
    active.is_admin = Set(true);
    active.update(db).await.unwrap();
}

async fn create_repo(base: &str, token: &str, name: &str, org: Option<&str>) -> i64 {
    let mut body = serde_json::json!({ "name": name, "auto_init": true });
    if let Some(org) = org {
        body["org"] = serde_json::json!(org);
    }
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create {name}: {body}");
    resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
}

async fn create_org(base: &str, token: &str, name: &str) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "name": name }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create org {name}");
}

async fn delete_user(base: &str, admin_token: &str, user_id: i64) -> u16 {
    reqwest::Client::new()
        .delete(format!("{base}/api/v1/admin/users/{user_id}"))
        .bearer_auth(admin_token)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// The reported data-loss path: a user and an organization share a name, so
/// they share a directory. Deleting the user must leave the organization's
/// repositories alone.
#[tokio::test]
async fn deleting_a_user_keeps_a_same_named_organization_repositories() {
    let (base, db, repo_root) = spawn_test_app_with_root().await;
    register_bootstrap_admin(&base).await;
    let (owner_token, owner_id) = register_full(&base, "nsloss", "nsloss@example.com").await;
    let (admin_token, admin_id) = register_full(&base, "nsadmin", "nsadmin@example.com").await;
    promote(&db, admin_id).await;

    create_repo(&base, &owner_token, "personal", None).await;
    create_org(&base, &owner_token, "nsloss").await;
    create_repo(&base, &owner_token, "orgrepo", Some("nsloss")).await;

    // The organization needs another owner before its creator can be deleted:
    // an organization whose only owner is gone cannot be administered by
    // anyone. Handing it over first is what the deletion path requires.
    let (successor_token, successor_id) =
        register_full(&base, "nsloss2", "nsloss2@example.com").await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/orgs/nsloss/members"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "user_id": successor_id, "role": "owner" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "add a second owner");
    let _ = successor_token;

    let personal = repo_root.join("nsloss/personal.git");
    let org_repo = repo_root.join("nsloss/orgrepo.git");
    assert!(personal.exists() && org_repo.exists());

    assert_eq!(delete_user(&base, &admin_token, owner_id).await, 200);

    assert!(
        !personal.exists(),
        "the deleted account's own repository must be removed"
    );
    assert!(
        org_repo.exists(),
        "the same-named organization's repository must survive"
    );
}

/// A soft-deleted repository leaves a tombstone behind; account deletion has to
/// take that too, or the name stays unusable and the data stays on disk.
#[tokio::test]
async fn deleting_a_user_removes_its_soft_deleted_repository_tombstone() {
    let (base, db, repo_root) = spawn_test_app_with_root().await;
    register_bootstrap_admin(&base).await;
    let (owner_token, owner_id) = register_full(&base, "tombuser", "tombuser@example.com").await;
    let (admin_token, admin_id) = register_full(&base, "tombadmin", "tombadmin@example.com").await;
    promote(&db, admin_id).await;

    let repo_id = create_repo(&base, &owner_token, "gone", None).await;
    rg_core::repo::service::delete_repo_with_retention(
        &db,
        &repo_root,
        repo_id,
        chrono::Duration::days(7),
    )
    .await
    .expect("soft delete");

    let tombstone = repo_root.join(format!("tombuser/gone.git.deleted-{repo_id}"));
    assert!(tombstone.exists(), "the tombstone is on disk");

    assert_eq!(delete_user(&base, &admin_token, owner_id).await, 200);
    assert!(
        !tombstone.exists(),
        "a deleted account's tombstone must go with it"
    );
}

/// Nothing outside the account's own repositories may be touched, even when it
/// sits in the same namespace directory.
#[tokio::test]
async fn deleting_a_user_leaves_unrelated_directories_alone() {
    let (base, db, repo_root) = spawn_test_app_with_root().await;
    register_bootstrap_admin(&base).await;
    let (owner_token, owner_id) = register_full(&base, "keeper", "keeper@example.com").await;
    let (admin_token, admin_id) = register_full(&base, "keeperadm", "keeperadm@example.com").await;
    promote(&db, admin_id).await;

    create_repo(&base, &owner_token, "mine", None).await;

    // A directory that belongs to no repository row of this account.
    let stray = repo_root.join("keeper/not-a-repo");
    std::fs::create_dir_all(stray.join("nested")).unwrap();
    std::fs::write(stray.join("nested/file.txt"), "keep me").unwrap();

    assert_eq!(delete_user(&base, &admin_token, owner_id).await, 200);

    assert!(
        stray.join("nested/file.txt").exists(),
        "a directory the database does not call a repository must not be removed"
    );
}
