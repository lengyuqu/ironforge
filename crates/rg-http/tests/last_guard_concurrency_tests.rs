//! The last-administrator and last-owner guards must hold under concurrency.
//!
//! Reading a count and then writing is a race: two administrators demoting each
//! other both read "one other remains" and the instance ends up with none.
//! The guards now travel with the write, in one statement, so the database
//! decides. These tests run the two requests at the same time and check the
//! final state, not the responses.

mod common;

use common::{register_bootstrap_admin, register_full, spawn_test_app_with_db};

async fn promote(db: &rg_db::DatabaseConnection, user_id: i64) {
    rg_db::ops::user_ops::update_by_id(db, user_id, None, None, Some(true), None)
        .await
        .unwrap();
}

async fn active_admins(db: &rg_db::DatabaseConnection) -> i64 {
    rg_db::ops::user_ops::count_active_admins(db, None)
        .await
        .unwrap() as i64
}

/// Two administrators deactivate each other at the same time: at least one
/// must survive.
#[tokio::test]
async fn two_administrators_deactivating_each_other_leave_one_standing() {
    let (base, db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (first_token, first_id) = register_full(&base, "raceadm1", "raceadm1@example.com").await;
    let (second_token, second_id) = register_full(&base, "raceadm2", "raceadm2@example.com").await;
    promote(&db, first_id).await;
    promote(&db, second_id).await;

    let client = reqwest::Client::new();
    let deactivate = |token: String, target: i64| {
        let client = client.clone();
        let url = format!("{base}/api/v1/admin/users/{target}");
        async move {
            client
                .patch(url)
                .bearer_auth(token)
                .json(&serde_json::json!({ "is_active": false }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };

    let (a, b) = tokio::join!(
        deactivate(first_token.clone(), second_id),
        deactivate(second_token.clone(), first_id),
    );

    // The instance still has an administrator, whoever lost.
    assert!(
        active_admins(&db).await >= 1,
        "at least one administrator must remain (responses {a}, {b})"
    );
}

/// Two administrators deleting each other at the same time: the last one
/// cannot be removed.
#[tokio::test]
async fn two_administrators_deleting_each_other_leave_one_standing() {
    let (base, db) = spawn_test_app_with_db().await;
    register_bootstrap_admin(&base).await;
    let (first_token, first_id) = register_full(&base, "racedel1", "racedel1@example.com").await;
    let (second_token, second_id) = register_full(&base, "racedel2", "racedel2@example.com").await;
    promote(&db, first_id).await;
    promote(&db, second_id).await;

    let client = reqwest::Client::new();
    let delete = |token: String, target: i64| {
        let client = client.clone();
        let url = format!("{base}/api/v1/admin/users/{target}");
        async move {
            client
                .delete(url)
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };

    let (a, b) = tokio::join!(
        delete(first_token.clone(), second_id),
        delete(second_token.clone(), first_id),
    );

    assert!(
        active_admins(&db).await >= 1,
        "at least one administrator must remain (responses {a}, {b})"
    );
}

/// Two owners removing each other at the same time: the organization keeps an
/// owner.
#[tokio::test]
async fn two_owners_removing_each_other_leave_one_owner() {
    let (base, db) = spawn_test_app_with_db().await;
    let (first_token, first_id) = register_full(&base, "raceown1", "raceown1@example.com").await;
    let (second_token, second_id) = register_full(&base, "raceown2", "raceown2@example.com").await;
    let client = reqwest::Client::new();

    client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&first_token)
        .json(&serde_json::json!({ "name": "raceorg" }))
        .send()
        .await
        .unwrap();
    let resp = client
        .post(format!("{base}/api/v1/orgs/raceorg/members"))
        .bearer_auth(&first_token)
        .json(&serde_json::json!({ "user_id": second_id, "role": "owner" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    let remove = |token: String, target: i64| {
        let client = client.clone();
        let url = format!("{base}/api/v1/orgs/raceorg/members/{target}");
        async move {
            client
                .delete(url)
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    let (a, b) = tokio::join!(
        remove(first_token.clone(), second_id),
        remove(second_token.clone(), first_id),
    );
    let _ = (a, b);

    let org = rg_db::ops::org_ops::get_org_by_name(&db, "raceorg")
        .await
        .unwrap()
        .unwrap();
    let members = rg_db::ops::org_ops::list_org_members(&db, org.id)
        .await
        .unwrap();
    let owners: Vec<_> = members
        .iter()
        .filter(|member| member.role == "owner")
        .collect();
    assert!(
        !owners.is_empty(),
        "the organization must keep an owner: {members:?}"
    );
}
