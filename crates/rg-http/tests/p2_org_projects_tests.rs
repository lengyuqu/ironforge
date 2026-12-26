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

#[tokio::test]
async fn planning_and_draft_conversion_are_versioned_and_atomic() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let suffix = &nonce[..10];
    let owner = User::register(&base, format!("planner-{suffix}")).await;
    let writer = User::register(&base, format!("writer-{suffix}")).await;
    let org = rg_core::org::create_org(
        &db,
        &format!("org-{suffix}"),
        None,
        None,
        owner.id,
        "private",
    )
    .await
    .unwrap();
    rg_db::ops::org_ops::add_org_member(&db, org.id, writer.id, "member")
        .await
        .unwrap();
    let scope = format!("organization_id={}", org.id);
    let project = result(
        owner
            .request(&base, Method::POST, &format!("projects?{scope}"))
            .json(&json!({"name":"Plan"})),
        StatusCode::CREATED,
    )
    .await;
    let project_id = project["id"].as_i64().unwrap();
    let resource = format!("projects/{project_id}");
    let field_path = format!("{resource}/fields?{scope}");
    for (number, (key, kind, choices)) in [
        ("stage", "single_select", json!(["queued", "ready"])),
        ("due", "date", json!([])),
        ("details", "text", json!([])),
    ]
    .into_iter()
    .enumerate()
    {
        result(owner.request(&base, Method::POST, &field_path).json(&json!({
            "key": key, "kind": kind, "name": key, "options": choices, "expected_version": number+1
        })), StatusCode::CREATED).await;
    }
    result(
        owner
            .request(&base, Method::POST, &field_path)
            .json(&json!({
                "key": "status", "kind": "text", "name": "status", "expected_version": 4
            })),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let iteration = result(
        owner.request(&base, Method::POST, &format!("{resource}/iterations?{scope}")).json(&json!({
            "name": "Long plan", "start_date": "2100-01-01", "end_date": "2100-01-01", "expected_version": 4
        })), StatusCode::CREATED,
    ).await;
    let iteration_id = iteration["id"].as_i64().unwrap();
    result(
        owner
            .request(
                &base,
                Method::PUT,
                &format!("{resource}/roles/{}?{scope}", writer.name),
            )
            .json(&json!({"role":"editor","expected_version":5})),
        StatusCode::OK,
    )
    .await;
    let repo_path = format!("{}/target", owner.name);
    let repository = result(
        owner
            .request(&base, Method::POST, "repos")
            .json(&json!({"name":"target","is_private":true})),
        StatusCode::CREATED,
    )
    .await;
    let repository_id = repository["id"].as_i64().unwrap();
    let draft = result(
        writer
            .request(&base, Method::POST, &format!("{resource}/drafts?{scope}"))
            .json(&json!({"title":"Convert once","body":"draft body"})),
        StatusCode::CREATED,
    )
    .await;
    assert!(draft.get("source_repo_id").is_none() && draft.get("number").is_none());
    let draft_path = format!("{resource}/drafts/{}", draft["id"]);
    let planned = result(writer.request(&base, Method::PATCH, &format!("{draft_path}?{scope}"))
        .json(&json!({"field_values":{"stage":"ready","due":"2100-01-01","details":"private note"},
                      "iteration_id":iteration_id,"expected_version":1})), StatusCode::OK).await;
    assert_eq!(planned["version"], 2);
    let conversion = format!("{draft_path}/convert?{scope}");
    let request = json!({"repo": repo_path, "expected_version":2});
    result(
        writer
            .request(&base, Method::POST, &conversion)
            .json(&request),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(
        rg_db::ops::issue_ops::find_by_repo_and_number(&db, repository_id, 1)
            .await
            .unwrap()
            .is_none()
    );

    let (first, retry) = tokio::join!(
        result(
            owner
                .request(&base, Method::POST, &conversion)
                .json(&request),
            StatusCode::OK
        ),
        result(
            owner
                .request(&base, Method::POST, &conversion)
                .json(&request),
            StatusCode::OK
        ),
    );
    assert_eq!(first, retry);
    let issue = rg_db::ops::issue_ops::find_by_repo_and_number(&db, repository_id, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first["issue_id"], issue.id);
    assert!(
        rg_db::ops::issue_ops::find_by_repo_and_number(&db, repository_id, 2)
            .await
            .unwrap()
            .is_none()
    );
    let item_path = format!("{resource}/items/{}", first["item_id"]);
    let visible = result(
        owner.request(&base, Method::GET, &format!("{item_path}?{scope}")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(visible["field_values"], planned["field_values"]);
    assert_eq!(visible["iteration_id"], iteration_id);
    result(
        writer.request(&base, Method::GET, &format!("{item_path}?{scope}")),
        StatusCode::NOT_FOUND,
    )
    .await;
    result(
        writer.request(&base, Method::GET, &format!("{draft_path}?{scope}")),
        StatusCode::NOT_FOUND,
    )
    .await;

    let patch = format!("{item_path}/planning?{scope}");
    let (a, b) = tokio::join!(
        owner
            .request(&base, Method::PATCH, &patch)
            .json(&json!({"expected_version":1,"field_values":{"details":"one"}}))
            .send(),
        owner
            .request(&base, Method::PATCH, &patch)
            .json(&json!({"expected_version":1,"field_values":{"details":"two"}}))
            .send(),
    );
    let mut statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);

    result(
        owner
            .request(
                &base,
                Method::PATCH,
                &format!("{resource}/fields/stage?{scope}"),
            )
            .json(&json!({"options":["queued"],"expected_version":6})),
        StatusCode::OK,
    )
    .await;
    let history = result(
        owner.request(&base, Method::GET, &format!("{item_path}?{scope}")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(history["field_values"]["stage"], "ready");
    result(
        owner
            .request(&base, Method::PATCH, &patch)
            .json(&json!({"expected_version":2,"field_values":{"stage":"ready"}})),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let other = rg_core::org::create_org(
        &db,
        &format!("copy-{suffix}"),
        None,
        None,
        owner.id,
        "private",
    )
    .await
    .unwrap();
    let copied = result(
        owner.request(&base, Method::POST, &format!("projects/copy?organization_id={}", other.id))
            .json(&json!({"source_project_id":project_id,"source_organization_id":org.id,"name":"Copy"})),
        StatusCode::CREATED,
    ).await;
    assert_eq!(copied["item_count"], 0);
    let clone_uri = format!(
        "projects/{}/fields?organization_id={}",
        copied["id"], other.id
    );
    let copied_fields = result(
        owner.request(&base, Method::GET, &clone_uri),
        StatusCode::OK,
    )
    .await;
    assert_eq!(copied_fields.as_array().unwrap().len(), 3);
    assert_eq!(copied["organization_id"], other.id);

    result(
        owner.request(
            &base,
            Method::DELETE,
            &format!("{resource}/iterations/{iteration_id}?{scope}&expected_version=7"),
        ),
        StatusCode::OK,
    )
    .await;
    let updated = result(
        owner.request(&base, Method::GET, &format!("{item_path}?{scope}")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(updated["version"], 3);
    assert!(updated["iteration_id"].is_null());
    result(
        owner
            .request(&base, Method::PATCH, &patch)
            .json(&json!({"expected_version":3,"iteration_id":iteration_id})),
        StatusCode::NOT_FOUND,
    )
    .await;
}
