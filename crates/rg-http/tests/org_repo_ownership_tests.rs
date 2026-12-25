//! An organization's repositories must survive a change of the organization's
//! owner.
//!
//! A repository an organization owns records the organization's *owner user* in
//! `repositories.owner_id`, and that column cascades on delete. Transferring
//! `organizations.owner_id` without moving the repositories left them pointing
//! at the previous owner: deleting that account deleted the repository rows,
//! every view answered 404, and the bare directories stayed on disk as orphans.

mod common;

use common::{
    register_bootstrap_admin, register_full, spawn_test_app_with_db, spawn_test_app_with_root,
};

async fn promote(db: &rg_db::DatabaseConnection, user_id: i64) {
    rg_db::ops::user_ops::update_by_id(db, user_id, None, None, Some(true), None)
        .await
        .unwrap();
}

/// The reported data loss: transfer the organization to a second owner, delete
/// the first, and the organization's repository must still be there — row, disk
/// and HTTP view.
#[tokio::test]
async fn an_organization_repository_survives_its_owner_being_deleted() {
    let (base, db, repo_root) = spawn_test_app_with_root().await;
    register_bootstrap_admin(&base).await;
    let (owner_token, owner_id) = register_full(&base, "nsown", "nsown@example.com").await;
    let (heir_token, heir_id) = register_full(&base, "nsheir", "nsheir@example.com").await;
    let (admin_token, admin_id) = register_full(&base, "nsadm", "nsadm@example.com").await;
    promote(&db, admin_id).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "keeperorg" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let org_id = resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    let resp = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "keeprepo", "auto_init": true, "org": "keeperorg" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create the organization repository");

    let disk = repo_root.join("keeperorg/keeprepo.git");
    assert!(disk.exists(), "the repository is on disk");

    // Hand the organization to a second owner: the repositories move with it.
    let resp = client
        .post(format!("{base}/api/v1/orgs/keeperorg/members"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "user_id": heir_id, "role": "owner" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "add a second owner");

    // The old owner is deleted; ownership transfer happens on the way.
    let resp = client
        .delete(format!("{base}/api/v1/admin/users/{owner_id}"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the account is deleted");

    // The row is still there and now belongs to the new owner.
    let row = rg_db::ops::repo_ops::find_by_org_and_name(&db, org_id, "keeprepo")
        .await
        .unwrap()
        .expect("the organization's repository row must survive");
    assert_eq!(row.owner_id, heir_id, "it now belongs to the new owner");

    // The directory is still there.
    assert!(disk.exists(), "the bare repository must not be removed");

    // The new owner can still read it over HTTP.
    let resp = client
        .get(format!("{base}/api/v1/repos/keeperorg/keeprepo"))
        .bearer_auth(&heir_token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "the organization repository must stay reachable"
    );
}

/// Transferring ownership on its own (no deletion) must move the repositories,
/// otherwise the next deletion would take them.
#[tokio::test]
async fn transferring_ownership_moves_the_repositories_with_it() {
    let (base, db) = spawn_test_app_with_db().await;
    let (owner_token, _owner_id) = register_full(&base, "mvown", "mvown@example.com").await;
    let (_heir_token, heir_id) = register_full(&base, "mvheir", "mvheir@example.com").await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "moveorg" }))
        .send()
        .await
        .unwrap();
    let org_id = resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "moverepo", "auto_init": true, "org": "moveorg" }))
        .send()
        .await
        .unwrap();

    // Transfer through the same path account deletion uses.
    rg_core::org::release_account_org_obligations(&db, 1)
        .await
        .unwrap_or_default();

    let before = rg_db::ops::repo_ops::find_by_org_and_name(&db, org_id, "moverepo")
        .await
        .unwrap()
        .expect("the repository exists");

    // Now hand the organization over explicitly and check the column moved.
    rg_db::ops::org_ops::set_owner(&db, org_id, heir_id)
        .await
        .unwrap();
    let after = rg_db::ops::repo_ops::find_by_org_and_name(&db, org_id, "moverepo")
        .await
        .unwrap()
        .expect("the repository still exists");
    assert_eq!(after.owner_id, heir_id, "repositories follow the owner");
    assert_eq!(after.id, before.id, "the same repository row");
}
