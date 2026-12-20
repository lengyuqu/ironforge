//! Regression tests for the organization privilege-escalation holes of
//! issue #78: an `admin` could promote itself to `owner`, and an `owner` could
//! be removed (leaving the organization ownerless).

use crate::common::{register_full, spawn_test_app};

const PW: &str = "Qz7$wRtm";

async fn create_org(base: &str, token: &str, name: &str) -> i64 {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "name": name }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create_org should succeed");
    resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap()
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

/// An organization admin must not be able to grant the owner role — to anyone,
/// itself included.
#[tokio::test]
async fn an_org_admin_cannot_mint_an_owner() {
    let base = spawn_test_app().await;
    let (owner_token, _owner_id) = register_full(&base, "escowner", "escowner@example.com").await;
    let (admin_token, admin_id) = register_full(&base, "escadmin", "escadmin@example.com").await;
    let (_other_token, other_id) = register_full(&base, "esctarget", "esctarget@example.com").await;
    create_org(&base, &owner_token, "escalate").await;

    assert_eq!(
        add_member(&base, &owner_token, "escalate", admin_id, "admin").await,
        201
    );

    // Self-promotion is refused.
    assert_eq!(
        add_member(&base, &admin_token, "escalate", admin_id, "owner").await,
        403,
        "an admin must not promote itself to owner"
    );
    // Promoting someone else is the same hole.
    assert_eq!(
        add_member(&base, &admin_token, "escalate", other_id, "owner").await,
        403,
        "an admin must not mint another owner"
    );
    // The real owner still can.
    assert_eq!(
        add_member(&base, &owner_token, "escalate", other_id, "owner").await,
        201
    );

    let _ = PW;
}

/// The last owner cannot be removed: an ownerless organization can no longer be
/// administered by anyone.
#[tokio::test]
async fn the_last_owner_cannot_be_removed() {
    let base = spawn_test_app().await;
    let (owner_token, owner_id) = register_full(&base, "lastowner", "lastowner@example.com").await;
    let (admin_token, admin_id) = register_full(&base, "lastadmin", "lastadmin@example.com").await;
    create_org(&base, &owner_token, "lastownerorg").await;
    assert_eq!(
        add_member(&base, &owner_token, "lastownerorg", admin_id, "admin").await,
        201
    );

    let client = reqwest::Client::new();

    // An admin removing the owner is a takeover, not administration.
    let resp = client
        .delete(format!(
            "{base}/api/v1/orgs/lastownerorg/members/{owner_id}"
        ))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "an admin must not remove an owner");

    // The owner removing itself would leave the organization ownerless.
    let resp = client
        .delete(format!(
            "{base}/api/v1/orgs/lastownerorg/members/{owner_id}"
        ))
        .bearer_auth(&owner_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 409, "the last owner must not be removable");
}
