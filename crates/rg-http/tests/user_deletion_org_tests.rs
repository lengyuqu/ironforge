//! Deleting an account must not leave the organization graph inconsistent.
//!
//! `organization_members` and `team_members` hold plain user ids with no
//! foreign key to `users`, and `organizations.owner_id` is a plain column too.
//! A hard delete therefore left rows pointing at a user that no longer exists,
//! and an organization whose owner was gone could not be administered by
//! anyone (`can_own_org` compares against that column).

mod common;

use common::{register_bootstrap_admin, register_full, spawn_test_app_with_db};

async fn promote(db: &rg_db::DatabaseConnection, user_id: i64) {
    rg_db::ops::user_ops::update_by_id(db, user_id, None, None, Some(true), None)
        .await
        .unwrap();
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

async fn add_member(base: &str, token: &str, org: &str, user_id: i64, role: &str) -> u16 {
    reqwest::Client::new()
        .post(format!("{base}/api/v1/orgs/{org}/members"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "user_id": user_id, "role": role }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// An organization whose only owner is deleted cannot be administered by
/// anyone, so the deletion is refused and names the organization.
#[tokio::test]
async fn an_organization_without_another_owner_blocks_the_deletion() {
    let (base, db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (owner_token, owner_id) = register_full(&base, "orgonly", "orgonly@example.com").await;
    let (admin_token, admin_id) =
        register_full(&base, "orgonlyadm", "orgonlyadm@example.com").await;
    promote(&db, admin_id).await;

    reqwest::Client::new()
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "onlyownerorg" }))
        .send()
        .await
        .unwrap();

    assert_eq!(
        delete_user(&base, &admin_token, owner_id).await,
        409,
        "the delete must be refused while the organization has no other owner"
    );

    // Nothing was changed: the account and the organization are still there.
    assert!(rg_db::ops::user_ops::find_by_id(&db, owner_id)
        .await
        .unwrap()
        .is_some());
    assert!(rg_db::ops::org_ops::get_org_by_name(&db, "onlyownerorg")
        .await
        .unwrap()
        .is_some());
}

/// With another owner present the organization is handed over and the account
/// can be deleted.
#[tokio::test]
async fn ownership_is_transferred_to_the_remaining_owner() {
    let (base, db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (owner_token, owner_id) = register_full(&base, "orgmove", "orgmove@example.com").await;
    let (_heir_token, heir_id) =
        register_full(&base, "orgmoveheir", "orgmoveheir@example.com").await;
    let (admin_token, admin_id) =
        register_full(&base, "orgmoveadm", "orgmoveadm@example.com").await;
    promote(&db, admin_id).await;

    reqwest::Client::new()
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "handoverorg" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        add_member(&base, &owner_token, "handoverorg", heir_id, "owner").await,
        201
    );

    assert_eq!(delete_user(&base, &admin_token, owner_id).await, 200);

    let org = rg_db::ops::org_ops::get_org_by_name(&db, "handoverorg")
        .await
        .unwrap()
        .expect("the organization survives its creator");
    assert_eq!(org.owner_id, heir_id, "ownership moved to the other owner");
}

/// Memberships are removed with the account: they hold a plain user id and
/// would otherwise point at a user that no longer exists.
#[tokio::test]
async fn memberships_are_removed_with_the_account() {
    let (base, db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (owner_token, _owner_id) = register_full(&base, "memorg", "memorg@example.com").await;
    let (member_token, member_id) = register_full(&base, "memuser", "memuser@example.com").await;
    let (admin_token, admin_id) = register_full(&base, "memadm", "memadm@example.com").await;
    promote(&db, admin_id).await;

    reqwest::Client::new()
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "memorgname" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        add_member(&base, &owner_token, "memorgname", member_id, "member").await,
        201
    );
    let _ = member_token;

    assert_eq!(delete_user(&base, &admin_token, member_id).await, 200);

    let org = rg_db::ops::org_ops::get_org_by_name(&db, "memorgname")
        .await
        .unwrap()
        .unwrap();
    let members = rg_db::ops::org_ops::list_org_members(&db, org.id)
        .await
        .unwrap();
    assert!(
        members.iter().all(|member| member.user_id != member_id),
        "the deleted account must not remain a member: {members:?}"
    );
}
