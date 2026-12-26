//! HTTP project authorization on the configured disposable database.
mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use rg_db::entities::{organization, project, project_member_role};
use rg_db::sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{json, Value};

struct User {
    id: i64,
    name: String,
    token: String,
}

impl User {
    async fn register(base: &str, name: String) -> Self {
        let (token, id) = register_full(base, &name, &format!("{name}@example.invalid")).await;
        Self { id, name, token }
    }

    fn request(&self, base: &str, method: Method, path: &str) -> RequestBuilder {
        Client::new()
            .request(method, format!("{base}/api/v1/{path}"))
            .bearer_auth(&self.token)
    }
}

async fn result(request: RequestBuilder, status: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(actual, status, "response: {body}");
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&body).unwrap()
    }
}

#[tokio::test]
async fn organization_role_lifecycle_uses_stable_org_and_membership_ids() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let suffix = &nonce[..10];
    let owner = User::register(&base, format!("owner-{suffix}")).await;
    let member = User::register(&base, format!("member-{suffix}")).await;
    let original = format!("org-{suffix}");
    let renamed = format!("new-{suffix}");
    let org = rg_core::org::create_org(&db, &original, None, None, owner.id, "private")
        .await
        .unwrap();
    let membership = rg_db::ops::org_ops::add_org_member(&db, org.id, member.id, "member")
        .await
        .unwrap();
    let scope = format!("organization_id={}", org.id);
    let created = result(
        owner
            .request(&base, Method::POST, &format!("projects?{scope}"))
            .json(&json!({"name": "42"})),
        StatusCode::CREATED,
    )
    .await;
    let id = created["id"].as_i64().unwrap();
    let resource = format!("projects/{id}?{scope}");
    let role = format!("projects/{id}/roles/{}?{scope}", member.name);
    let capability = format!("projects/capabilities/organization?organization={original}");
    assert_eq!(
        result(
            member.request(&base, Method::GET, &capability),
            StatusCode::OK
        )
        .await["organization_id"],
        org.id
    );
    result(
        member.request(&base, Method::GET, &resource),
        StatusCode::FORBIDDEN,
    )
    .await;
    result(
        owner
            .request(&base, Method::PUT, &role)
            .json(&json!({"role": "editor", "expected_version": 1})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        result(
            member.request(&base, Method::GET, &resource),
            StatusCode::OK
        )
        .await["project_role"],
        "editor"
    );
    result(
        owner
            .request(&base, Method::PUT, &role)
            .json(&json!({"role": "viewer", "expected_version": 1})),
        StatusCode::CONFLICT,
    )
    .await;
    let mut update: organization::ActiveModel = org.clone().into();
    update.name = Set(renamed.clone());
    update.update(&db).await.unwrap();
    let replacement = rg_core::org::create_org(&db, &original, None, None, owner.id, "private")
        .await
        .unwrap();
    result(
        owner.request(
            &base,
            Method::GET,
            &format!("projects/{id}?organization_id={}", replacement.id),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(
        result(
            member.request(&base, Method::GET, &resource),
            StatusCode::OK
        )
        .await["id"],
        id
    );
    rg_core::org::remove_org_member(&db, org.id, owner.id, member.id)
        .await
        .unwrap();
    assert!(project_member_role::Entity::find_by_id((id, membership.id))
        .one(&db)
        .await
        .unwrap()
        .is_none());
    rg_db::ops::org_ops::add_org_member(&db, org.id, member.id, "member")
        .await
        .unwrap();
    result(
        member.request(&base, Method::GET, &resource),
        StatusCode::FORBIDDEN,
    )
    .await;

    rg_core::org::delete_org(&db, org.id, owner.id)
        .await
        .unwrap();
    assert!(project::Entity::find()
        .filter(project::Column::OrganizationId.eq(org.id))
        .one(&db)
        .await
        .unwrap()
        .is_none());
    result(
        owner.request(&base, Method::GET, &resource),
        StatusCode::NOT_FOUND,
    )
    .await;
}
