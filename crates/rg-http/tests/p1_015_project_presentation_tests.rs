//! Project presentation and query authorization over the real HTTP routes.

mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};

struct User {
    id: i64,
    name: String,
    token: String,
}

impl User {
    async fn new(base: &str, prefix: &str) -> Self {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("{prefix}-{}", &nonce[..10]);
        let (token, id) = register_full(base, &name, &format!("{name}@example.invalid")).await;
        Self { id, name, token }
    }

    async fn call(&self, method: Method, url: &str, body: Value) -> (StatusCode, Value) {
        let mut request = Client::new().request(method, url).bearer_auth(&self.token);
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let payload = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).expect("project endpoints return JSON")
        };
        (status, payload)
    }

    async fn expect(&self, method: Method, url: &str, body: Value, status: StatusCode) -> Value {
        let (actual, payload) = self.call(method, url, body).await;
        assert_eq!(actual, status, "{url}: {payload}");
        payload
    }

    async fn get(&self, url: &str) -> Value {
        self.expect(Method::GET, url, Value::Null, StatusCode::OK)
            .await
    }

    async fn create(&self, url: &str, body: Value) -> Value {
        self.expect(Method::POST, url, body, StatusCode::CREATED)
            .await
    }
}

#[tokio::test]
async fn organization_readers_see_only_authorized_matching_items_and_current_projects() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let api = format!("{base}/api/v1");
    let owner = User::new(&base, "presentation").await;
    let member = User::new(&base, "reader").await;
    let editor = User::new(&base, "editor").await;
    let other = User::new(&base, "outsider").await;
    let org = rg_core::org::create_org(&db, &owner.name, None, None, owner.id, "private")
        .await
        .unwrap();
    for user in [&member, &editor] {
        rg_core::org::add_org_member(&db, org.id, owner.id, user.id, "member")
            .await
            .unwrap();
    }
    let scope = format!("organization_id={}", org.id);
    let collection = format!("{api}/projects?{scope}");
    let created = owner.create(&collection, json!({"name":"Release"})).await;
    let id = created["id"].as_i64().unwrap();
    let project = format!("{api}/projects/{id}");
    let scoped = format!("{project}?{scope}");
    assert_eq!(created["visibility"], "private");
    assert!(created["readme"].is_null());
    assert_eq!(member.get(&collection).await["data"], json!([]));
    owner
        .expect(
            Method::PUT,
            &format!("{project}/roles/{}?{scope}", editor.name),
            json!({"role":"editor","expected_version":created["version"]}),
            StatusCode::OK,
        )
        .await;
    let version = owner.get(&scoped).await["version"].clone();
    let edit = json!({"readme":"# Release\n\nProject instructions","visibility":"organization","expected_version":version});
    let (first, second) = tokio::join!(
        owner.call(Method::PATCH, &scoped, edit.clone()),
        owner.call(Method::PATCH, &scoped, edit.clone()),
    );
    assert!(matches!(
        (first.0, second.0),
        (StatusCode::OK, StatusCode::CONFLICT) | (StatusCode::CONFLICT, StatusCode::OK)
    ));
    let shared = member.get(&scoped).await;
    assert_eq!(shared["readme"], edit["readme"]);
    assert_eq!(shared["project_role"], "viewer");
    assert_eq!(shared["can_edit_items"], false);
    assert_eq!(member.get(&collection).await["data"][0]["id"], id);
    assert_eq!(editor.get(&scoped).await["project_role"], "editor");
    assert_eq!(editor.get(&scoped).await["can_edit_items"], true);
    for user in [&member, &editor] {
        user.expect(
            Method::PATCH,
            &scoped,
            json!({"visibility":"private","expected_version":shared["version"]}),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    other
        .expect(Method::GET, &scoped, Value::Null, StatusCode::FORBIDDEN)
        .await;
    assert_eq!(
        Client::new().get(&scoped).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    owner
        .expect(Method::GET, &project, Value::Null, StatusCode::NOT_FOUND)
        .await;

    for (name, private) in [("open-repo", false), ("hidden-repo", true)] {
        owner
            .create(
                &format!("{api}/repos"),
                json!({"name":name,"is_private":private}),
            )
            .await;
    }
    let public = format!("{}/open-repo", owner.name);
    let hidden = format!("{}/hidden-repo", owner.name);
    let items = format!("{project}/items?{scope}");
    let mut visible_item_id = None;
    let mut hidden_item_id = None;
    for (repo, title, status) in [
        (&public, "One", "in_progress"),
        (&public, "Two", "in_progress"),
        (&public, "Other status", "done"),
        (&hidden, "Hidden planner metadata", "in_progress"),
    ] {
        let issue = owner
            .create(
                &format!("{api}/repos/{repo}/issues"),
                json!({"title":title,"labels":["needs review"],"assignees":[owner.name]}),
            )
            .await;
        let item = owner
            .create(
                &items,
                json!({"repo":repo,"type":"issue","number":issue["number"],"status":status}),
            )
            .await;
        if repo == &hidden {
            hidden_item_id = item["id"].as_i64();
        } else if title == "One" {
            visible_item_id = item["id"].as_i64();
        }
    }
    let query_url = reqwest::Url::parse_with_params(
        &format!("{items}&page=2&per_page=1"),
        [(
            "query",
            r#"is:issue is:open status:"In Progress" label:"needs review" archived:false"#,
        )],
    )
    .unwrap();
    let page = member.get(query_url.as_str()).await;
    assert_eq!(page["pagination"]["total"], 2);
    assert_eq!(page["item_count"], 2);
    assert_eq!(page["data"].as_array().unwrap().len(), 1);
    assert_eq!(
        page["status_counts"],
        json!({"todo":0,"in_progress":2,"done":0})
    );
    assert_eq!(member.get(&scoped).await["item_count"], 3);
    let hidden_item = format!("{project}/items/{}?{scope}", hidden_item_id.unwrap());
    member
        .expect(
            Method::GET,
            &hidden_item,
            Value::Null,
            StatusCode::NOT_FOUND,
        )
        .await;
    let info = format!("{project}/items/{}?{scope}", visible_item_id.unwrap());
    editor
        .expect(
            Method::PATCH,
            &info,
            json!({"archived":true,"expected_version":1}),
            StatusCode::OK,
        )
        .await;
    let page = member.get(query_url.as_str()).await;
    assert_eq!(page["pagination"]["total"], 1);
    assert_eq!(page["data"], json!([]));
    editor
        .expect(
            Method::PATCH,
            &info,
            json!({"archived":false,"expected_version":2}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        member.get(query_url.as_str()).await["pagination"]["total"],
        2
    );

    let pat = member
        .create(
            &format!("{api}/users/tokens"),
            json!({
                "name":"restricted","scopes":"repo","repos":[public]
            }),
        )
        .await;
    let restricted_member = User {
        id: member.id,
        name: member.name.clone(),
        token: pat["token"].as_str().unwrap().to_string(),
    };
    restricted_member
        .expect(Method::GET, &scoped, Value::Null, StatusCode::FORBIDDEN)
        .await;
    assert_eq!(
        restricted_member.get(&collection).await["pagination"]["total"],
        0
    );
    let owner_pat = owner
        .create(
            &format!("{api}/users/tokens"),
            json!({
                "name":"restricted","scopes":"repo","repos":[public]
            }),
        )
        .await;
    let restricted_owner = User {
        id: owner.id,
        name: owner.name.clone(),
        token: owner_pat["token"].as_str().unwrap().to_string(),
    };
    assert_eq!(restricted_owner.get(&scoped).await["item_count"], 3);
    let version = owner.get(&scoped).await["version"].clone();
    restricted_owner
        .expect(
            Method::PATCH,
            &scoped,
            json!({"readme":"Cannot change","expected_version":version}),
            StatusCode::FORBIDDEN,
        )
        .await;

    let draft_path = format!("{project}/drafts?{scope}");
    owner
        .create(
            &draft_path,
            json!({"title":"Unlinked draft","body":"Draft body"}),
        )
        .await;
    assert_eq!(member.get(&draft_path).await, json!([]));
    let copy = json!({"source_project_id":id,"source_organization_id":org.id,"name":"Child"});
    let mut with_drafts = copy.clone();
    with_drafts["drafts"] = json!(true);
    member
        .expect(
            Method::POST,
            &format!("{api}/projects/copy"),
            with_drafts,
            StatusCode::FORBIDDEN,
        )
        .await;
    let copied = member.create(&format!("{api}/projects/copy"), copy).await;
    assert_eq!(copied["visibility"], "private");
    assert!(copied["readme"].is_null());

    let version = owner.get(&scoped).await["version"].clone();
    let template = owner
        .expect(
            Method::PUT,
            &format!("{project}/template?{scope}"),
            json!({"is_template":true,"expected_version":version}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        member.get(&format!("{collection}&templates=true")).await["data"][0]["id"],
        id
    );
    let archived = owner
        .expect(
            Method::DELETE,
            &format!("{scoped}&expected_version={}", template["version"]),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(member.get(&collection).await["data"], json!([]));
    owner
        .expect(
            Method::POST,
            &format!("{project}/restore?{scope}"),
            json!({"expected_version":archived["version"]}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(member.get(&scoped).await["readme"], edit["readme"]);
    rg_core::org::remove_org_member(&db, org.id, owner.id, member.id)
        .await
        .unwrap();
    member
        .expect(Method::GET, &scoped, Value::Null, StatusCode::FORBIDDEN)
        .await;
    member
        .expect(Method::GET, &items, Value::Null, StatusCode::FORBIDDEN)
        .await;
    assert_eq!(editor.get(&scoped).await["project_role"], "editor");
}

#[tokio::test]
async fn personal_projects_refuse_sharing_and_can_clear_readme() {
    let (base, _) = spawn_test_app_on_env_db().await;
    let user = User::new(&base, "personal").await;
    let list = format!("{base}/api/v1/projects");
    let row = user.create(&list, json!({"name":"Personal"})).await;
    let url = format!("{list}/{}", row["id"]);
    for visibility in ["public", "organization"] {
        user.expect(
            Method::PATCH, &url,
            json!({"readme":"Must not write","visibility":visibility,"expected_version":row["version"]}),
            StatusCode::BAD_REQUEST,
        ).await;
    }
    assert_eq!(user.get(&url).await, row);
    let updated = user
        .expect(
            Method::PATCH,
            &url,
            json!({"readme":"Personal notes","expected_version":row["version"]}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(updated["visibility"], "private");
    assert_eq!(updated["readme"], "Personal notes");
    let cleared = user
        .expect(
            Method::PATCH,
            &url,
            json!({"readme":null,"expected_version":updated["version"]}),
            StatusCode::OK,
        )
        .await;
    assert!(cleared["readme"].is_null());
}
