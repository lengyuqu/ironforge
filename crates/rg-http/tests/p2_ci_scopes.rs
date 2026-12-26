#[path = "common/mod.rs"]
mod common;

use reqwest::{Client, Method};
use rg_db::entities::audit_log;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

#[tokio::test]
async fn scoped_routes_match_openapi_enforce_pat_and_hide_secret_material() {
    let (base, db) = common::spawn_test_app_with_db().await;
    common::register_bootstrap_admin(&base).await;
    let (owner, _) = common::register_full(&base, "scope-owner", "owner@scope.invalid").await;
    let (outsider, _) = common::register_full(&base, "scope-other", "other@scope.invalid").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let pat: Value = client
        .post(format!("{api}/users/tokens"))
        .bearer_auth(&owner)
        .json(&json!({"name": "scope-test", "scopes": "repo,user"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let pat = pat["token"].as_str().unwrap();
    client
        .post(format!("{api}/orgs"))
        .bearer_auth(pat)
        .json(&json!({"name": "scope-team"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let org = format!("{api}/orgs/scope-team/actions");
    let repo = format!("{api}/repos/scope-team/project/actions");
    let project: Value = client
        .post(format!("{api}/repos"))
        .bearer_auth(pat)
        .json(&json!({"name": "project", "org": "scope-team"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let repo_id = project["id"].as_i64().unwrap();
    let other = common::create_repo(&base, &outsider, "unrelated").await;
    client
        .post(format!("{repo}/environments"))
        .bearer_auth(pat)
        .json(&json!({"name": "production", "protected": true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let openapi: Value = client
        .get(format!("{base}/api-docs/openapi.json"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let env_secret = format!("{repo}/environments/by-name/production/secrets");
    let env_item = format!("{env_secret}/DEPLOY");
    let org_item = format!("{org}/secrets/DEPLOY");
    let variable_item = format!("{org}/variables/MODE");
    let material = format!(
        "volatile-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    );
    let selected = json!({"visibility": "selected", "repository_ids": [repo_id, repo_id]});
    let operations = [
        (Method::PUT, "/orgs/{name}/actions/secrets/{secret_name}", org_item.clone(),
         Some(json!({"value": material, "scope": {"visibility": "all"}})), 201),
        (Method::PUT, "/orgs/{name}/actions/secrets/{secret_name}", org_item.clone(),
         Some(json!({"value": material, "scope": selected})), 201),
        (Method::GET, "/orgs/{name}/actions/secrets", format!("{org}/secrets"), None, 200),
        (Method::PUT, "/orgs/{name}/actions/variables/{variable_name}", variable_item.clone(),
         Some(json!({"value": "test", "scope": {"visibility": "private"}})), 201),
        (Method::GET, "/orgs/{name}/actions/variables", format!("{org}/variables"), None, 200),
        (Method::GET, "/orgs/{name}/actions/variables/{variable_name}", variable_item.clone(), None, 200),
        (Method::PUT, "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets/{secret_name}",
         env_item.clone(), Some(json!({"value": material})), 201),
        (Method::GET, "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets",
         env_secret, None, 200),
        (Method::GET, "/repos/{owner}/{name}/actions/configuration/effective",
         format!("{repo}/configuration/effective?environment=production"), None, 200),
        (Method::DELETE, "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets/{secret_name}",
         env_item, None, 204),
        (Method::DELETE, "/orgs/{name}/actions/variables/{variable_name}", variable_item, None, 204),
        (Method::DELETE, "/orgs/{name}/actions/secrets/{secret_name}", org_item.clone(), None, 204),
    ];
    for (method, path, address, payload, status) in operations {
        assert!(
            openapi["paths"][path][method.as_str().to_ascii_lowercase()].is_object(),
            "OpenAPI operation missing for {method} {path}"
        );
        let request = client.request(method.clone(), address).bearer_auth(pat);
        let request = match payload {
            Some(payload) => request.json(&payload),
            None => request,
        };
        let response = request.send().await.unwrap();
        assert_eq!(response.status().as_u16(), status, "{method} {path}");
        let body = response.text().await.unwrap();
        assert!(
            !body.contains(&material),
            "management response exposed a Secret value"
        );
        if path.ends_with("/effective") {
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                body[0],
                json!({"name":"DEPLOY", "kind":"secret", "scope":"environment", "effective":true})
            );
            assert_eq!(
                body[1],
                json!({"name":"DEPLOY", "kind":"secret", "scope":"organization", "effective":false})
            );
        }
    }

    let forbidden = client
        .get(format!("{org}/secrets"))
        .bearer_auth(outsider)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);
    let invalid = client.put(&org_item).bearer_auth(pat)
        .json(&json!({"value": material, "scope": {"visibility":"selected", "repository_ids":[other]}}))
        .send().await.unwrap();
    assert_eq!(invalid.status(), 400);
    assert_eq!(
        client
            .get(org_item)
            .bearer_auth(pat)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );

    let audit = audit_log::Entity::find()
        .filter(audit_log::Column::Action.eq("ci.config.update"))
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let details = audit.details.unwrap();
    assert!(!details.contains(&material));
    let recorded: Value = serde_json::from_str(&details).unwrap();
    assert_eq!(recorded["scope_changed"], true);
    assert_eq!(recorded["repository_ids"], json!([repo_id]));
}
