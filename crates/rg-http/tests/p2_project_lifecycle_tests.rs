//! Project lifecycle through HTTP on SQLite, PostgreSQL, or MySQL.

mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, Method, StatusCode};
use rg_db::entities::project_draft;
use rg_db::sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::{json, Value};

struct User {
    id: i64,
    name: String,
    base: String,
    token: String,
}

impl User {
    async fn new(base: &str, prefix: &str) -> Self {
        let stamp = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("{prefix}-{}", &stamp[..10]);
        let (token, id) = register_full(base, &name, &format!("{name}@example.invalid")).await;
        Self {
            id,
            name,
            base: base.into(),
            token,
        }
    }

    async fn call(&self, method: Method, path: &str, body: Value, expected: StatusCode) -> Value {
        let mut request = Client::new()
            .request(method, format!("{}/api/v1/{path}", self.base))
            .bearer_auth(&self.token);
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, expected, "{path}: {text}");
        if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        }
    }

    async fn get(&self, path: &str) -> Value {
        self.call(Method::GET, path, Value::Null, StatusCode::OK)
            .await
    }

    async fn create(&self, path: &str, body: Value) -> Value {
        self.call(Method::POST, path, body, StatusCode::CREATED)
            .await
    }
}

fn num(value: &Value, field: &str) -> i64 {
    value[field].as_i64().unwrap()
}

#[tokio::test]
async fn associations_check_both_sides_and_concurrent_writes_are_idempotent() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let owner = User::new(&base, "owner").await;
    let member = User::new(&base, "member").await;
    let outsider = User::new(&base, "outsider").await;
    let org_name = format!("org-{}", owner.name);
    let other_name = format!("other-{}", owner.name);
    let org = rg_core::org::create_org(&db, &org_name, None, None, owner.id, "private")
        .await
        .unwrap();
    let other = rg_core::org::create_org(&db, &other_name, None, None, owner.id, "private")
        .await
        .unwrap();
    for id in [org.id, other.id] {
        rg_core::org::create_team(&db, id, owner.id, "Planning", None, "read")
            .await
            .unwrap();
    }
    rg_db::ops::org_ops::add_org_member(&db, org.id, member.id, "member")
        .await
        .unwrap();
    rg_db::ops::org_ops::add_org_member(&db, org.id, outsider.id, "member")
        .await
        .unwrap();
    let team = rg_db::ops::org_ops::find_team_by_name(&db, org.id, "Planning")
        .await
        .unwrap()
        .unwrap();
    rg_db::ops::org_ops::add_team_member(&db, team.id, outsider.id, "member")
        .await
        .unwrap();

    let scope = format!("organization_id={}", org.id);
    let project = owner
        .create(&format!("projects?{scope}"), json!({"name":"Board"}))
        .await;
    let id = num(&project, "id");
    let role = format!("projects/{id}/roles/{}?{scope}", member.name);
    owner
        .call(
            Method::PUT,
            &role,
            json!({"role":"manager","expected_version":1}),
            StatusCode::OK,
        )
        .await;
    owner
        .create("repos", json!({"name":"private","is_private":true}))
        .await;
    let link = format!("projects/{id}/links?{scope}");
    let repo_link = format!("{link}&kind=repository&target={}/private", owner.name);
    let team_link = format!("{link}&kind=team&target={org_name}/Planning");
    let foreign = format!("{link}&kind=team&target={other_name}/Planning");
    member
        .call(Method::PUT, &repo_link, Value::Null, StatusCode::NOT_FOUND)
        .await;
    member
        .call(Method::PUT, &team_link, Value::Null, StatusCode::FORBIDDEN)
        .await;
    owner
        .call(Method::PUT, &foreign, Value::Null, StatusCode::NOT_FOUND)
        .await;

    let (first, second) = tokio::join!(
        owner.call(Method::PUT, &repo_link, Value::Null, StatusCode::OK),
        owner.call(Method::PUT, &repo_link, Value::Null, StatusCode::OK)
    );
    assert_ne!(first["changed"], second["changed"]);
    assert_eq!(first["link"], second["link"]);
    owner
        .call(Method::PUT, &team_link, Value::Null, StatusCode::OK)
        .await;
    outsider
        .call(Method::GET, &link, Value::Null, StatusCode::NOT_FOUND)
        .await;
    assert_eq!(member.get(&link).await.as_array().unwrap().len(), 1);
    assert_eq!(member.get(&link).await[0]["kind"], "team");
    rg_core::collaborator::service::add_collaborator(
        &db,
        &owner.name,
        "private",
        member.id,
        "read".into(),
    )
    .await
    .unwrap();
    assert_eq!(member.get(&link).await.as_array().unwrap().len(), 2);
    member
        .call(
            Method::DELETE,
            &repo_link,
            Value::Null,
            StatusCode::FORBIDDEN,
        )
        .await;
    rg_core::collaborator::service::remove_collaborator(&db, &owner.name, "private", member.id)
        .await
        .unwrap();
    assert_eq!(member.get(&link).await.as_array().unwrap().len(), 1);
    for expected in [true, false] {
        let result = owner
            .call(Method::DELETE, &repo_link, Value::Null, StatusCode::OK)
            .await;
        assert_eq!(result["changed"], expected);
    }
    assert_eq!(
        owner.get(&format!("projects/{id}?{scope}")).await["item_count"],
        0
    );
    let version = num(
        &owner.get(&format!("projects/{id}?{scope}")).await,
        "version",
    );
    owner
        .call(
            Method::DELETE,
            &format!("{role}&expected_version={version}"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    member
        .call(Method::GET, &link, Value::Null, StatusCode::NOT_FOUND)
        .await;
}

#[tokio::test]
async fn recycle_bin_hides_references_and_serializes_conflicting_restores() {
    let (base, _) = spawn_test_app_on_env_db().await;
    let owner = User::new(&base, "recycler").await;
    let other = User::new(&base, "other").await;
    let p = owner.create("projects", json!({"name":"Reusable"})).await;
    let id = num(&p, "id");
    let resource = format!("projects/{id}");
    owner
        .create("repos", json!({"name":"recovery","is_private":true}))
        .await;
    let repo = format!("{}/recovery", owner.name);
    let issue = owner
        .create(
            &format!("repos/{repo}/issues"),
            json!({"title":"Retained issue"}),
        )
        .await;
    let issue_id = num(&issue, "id");
    let item = owner
        .create(
            &format!("{resource}/items"),
            json!({"repo":repo,"type":"issue","number":1}),
        )
        .await;
    let item_id = num(&item, "id");
    let link = format!("{resource}/links?kind=repository&target={repo}");
    owner
        .call(Method::PUT, &link, Value::Null, StatusCode::OK)
        .await;
    let version = num(&owner.get(&resource).await, "version");
    let closed = owner
        .call(
            Method::POST,
            &format!("{resource}/close"),
            json!({"expected_version":version}),
            StatusCode::OK,
        )
        .await;
    let version = num(&closed, "version");
    assert_eq!(
        owner.get(&format!("search?type=issues&project={id}")).await["total"],
        1
    );
    assert_eq!(
        owner
            .get(&format!("projects/links/issue/{issue_id}"))
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    owner
        .call(
            Method::DELETE,
            &format!("{resource}?expected_version=1"),
            Value::Null,
            StatusCode::CONFLICT,
        )
        .await;
    let deleted = owner
        .call(
            Method::DELETE,
            &format!("{resource}?expected_version={version}"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert!(deleted["deleted_at"].is_string());
    let deleted_version = num(&deleted, "version");
    for path in [
        resource.clone(),
        format!("{resource}/items"),
        format!("{resource}/links"),
        format!("{resource}/fields"),
        format!("{resource}/drafts"),
    ] {
        owner
            .call(Method::GET, &path, Value::Null, StatusCode::NOT_FOUND)
            .await;
    }
    owner
        .call(Method::PUT, &link, Value::Null, StatusCode::NOT_FOUND)
        .await;
    owner
        .call(
            Method::POST,
            &format!("{resource}/reopen"),
            json!({"expected_version":deleted_version}),
            StatusCode::NOT_FOUND,
        )
        .await;
    assert_eq!(
        owner.get("projects?search=Reusable").await["pagination"]["total"],
        0
    );
    assert_eq!(
        owner.get(&format!("search?type=issues&project={id}")).await["total"],
        0
    );
    assert_eq!(
        owner.get(&format!("projects/links/issue/{issue_id}")).await,
        json!([])
    );
    assert_eq!(
        owner.get(&format!("projects/deleted?id={id}")).await["data"][0]["id"],
        id
    );
    assert_eq!(other.get("projects/deleted").await["data"], json!([]));
    other
        .call(
            Method::POST,
            &format!("{resource}/restore"),
            json!({"expected_version":deleted_version}),
            StatusCode::NOT_FOUND,
        )
        .await;
    other.create("projects", json!({"name":"Reusable"})).await;
    let competing = owner.create("projects", json!({"name":"REUSABLE"})).await;
    let competing_id = num(&competing, "id");
    let restore = format!("{resource}/restore");
    owner
        .call(
            Method::POST,
            &restore,
            json!({"expected_version":deleted_version}),
            StatusCode::CONFLICT,
        )
        .await;
    let competing = owner
        .call(
            Method::DELETE,
            &format!("projects/{competing_id}?expected_version=1"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    let body = json!({"expected_version":deleted_version});
    let comp_body = json!({"expected_version":competing["version"]});
    let client = Client::new();
    let (a, b) = tokio::join!(
        client
            .post(format!("{base}/api/v1/{restore}"))
            .bearer_auth(&owner.token)
            .json(&body)
            .send(),
        client
            .post(format!("{base}/api/v1/projects/{competing_id}/restore"))
            .bearer_auth(&owner.token)
            .json(&comp_body)
            .send()
    );
    let mut statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    if owner.get(&format!("projects/deleted?id={id}")).await["pagination"]["total"] == 1 {
        let live = owner.get(&format!("projects/{competing_id}")).await;
        owner
            .call(
                Method::PATCH,
                &format!("projects/{competing_id}"),
                json!({"name":"Renamed","expected_version":live["version"]}),
                StatusCode::OK,
            )
            .await;
        owner
            .call(Method::POST, &restore, body, StatusCode::OK)
            .await;
    }
    assert_eq!(owner.get(&resource).await["state"], "closed");
    assert_eq!(
        owner.get(&format!("{resource}/items/{item_id}")).await["id"],
        item_id
    );
    assert_eq!(
        owner.get(&format!("{resource}/links")).await[0]["target"],
        repo
    );
    assert_eq!(
        owner.get(&format!("search?type=issues&project={id}")).await["total"],
        1
    );
}

#[tokio::test]
async fn explicit_draft_copy_remaps_planning_excludes_receipts_and_rolls_back() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let owner = User::new(&base, "template").await;
    let other = User::new(&base, "reader").await;
    let source = owner.create("projects", json!({"name":"Source"})).await;
    let id = num(&source, "id");
    let resource = format!("projects/{id}");
    owner
        .call(
            Method::PUT,
            &format!("{resource}/template"),
            json!({"is_template":true,"expected_version":1}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        owner.get("projects?templates=true").await["data"][0]["id"],
        id
    );
    assert_eq!(
        other.get("projects?templates=true").await["data"],
        json!([])
    );
    owner
        .create(
            &format!("{resource}/fields"),
            json!({"name":"Stage","key":"stage","kind":"text","expected_version":2}),
        )
        .await;
    let iteration = owner.create(&format!("{resource}/iterations"), json!({"name":"Window","start_date":"2029-12-01","end_date":"2029-12-03","expected_version":3})).await;
    let iteration_id = num(&iteration, "id");
    let draft = owner
        .create(
            &format!("{resource}/drafts"),
            json!({"title":"Copy this","body":"Draft body"}),
        )
        .await;
    let draft_id = num(&draft, "id");
    owner.call(Method::PATCH, &format!("{resource}/drafts/{draft_id}"), json!({"field_values":{"stage":"ready"},"iteration_id":iteration_id,"expected_version":1}), StatusCode::OK).await;
    owner
        .create("repos", json!({"name":"converted","is_private":true}))
        .await;
    let repo = format!("{}/converted", owner.name);
    let conversion = owner
        .create(
            &format!("{resource}/drafts"),
            json!({"title":"A real issue"}),
        )
        .await;
    owner
        .call(
            Method::POST,
            &format!("{resource}/drafts/{}/convert", conversion["id"]),
            json!({"repo":repo,"expected_version":1}),
            StatusCode::OK,
        )
        .await;

    let structure = owner
        .create(
            "projects/copy",
            json!({"source_project_id":id,"name":"Structure"}),
        )
        .await;
    assert_eq!(
        owner
            .get(&format!("projects/{}/drafts", structure["id"]))
            .await,
        json!([])
    );
    other
        .call(
            Method::POST,
            "projects/copy",
            json!({"source_project_id":id,"name":"Forbidden","drafts":true}),
            StatusCode::FORBIDDEN,
        )
        .await;
    let copy = owner
        .create(
            "projects/copy",
            json!({"source_project_id":id,"name":"With drafts","drafts":true}),
        )
        .await;
    let copy_id = num(&copy, "id");
    assert_eq!(copy["item_count"], 0);
    assert_eq!(copy["is_template"], false);
    let copied_drafts = owner
        .get(&format!("projects/{copy_id}/drafts?include_converted=true"))
        .await;
    assert_eq!(copied_drafts.as_array().unwrap().len(), 1);
    let draft = &copied_drafts[0];
    assert_ne!(draft["id"], draft_id);
    assert_eq!(draft["field_values"]["stage"], "ready");
    assert_eq!(draft["body"], "Draft body");
    assert_eq!(draft["converted"], false);
    let copy_iterations = owner.get(&format!("projects/{copy_id}/iterations")).await;
    assert_eq!(draft["iteration_id"], copy_iterations[0]["id"]);
    assert_ne!(draft["iteration_id"], iteration_id);

    let mut damaged: project_draft::ActiveModel = project_draft::Entity::find_by_id(draft_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap()
        .into();
    damaged.iteration_id = Set(Some(num(&copy_iterations[0], "id")));
    damaged.update(&db).await.unwrap();
    owner
        .call(
            Method::POST,
            "projects/copy",
            json!({"source_project_id":id,"name":"Rollback","drafts":true}),
            StatusCode::CONFLICT,
        )
        .await;
    assert_eq!(
        owner.get("projects?search=Rollback").await["pagination"]["total"],
        0
    );
}
