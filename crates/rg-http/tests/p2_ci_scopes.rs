#[path = "common/mod.rs"]
mod common;

use reqwest::{Client, Method};
use rg_db::entities::audit_log;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

#[tokio::test]
async fn scoped_routes_match_openapi_enforce_pat_and_hide_secret_material() {
    let (base, db) = common::spawn_test_app_on_env_db().await;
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

/// A role revoked while a request waits for the configuration lock must
/// take effect before the configuration and its audit record are committed.
#[tokio::test]
#[ignore = "requires a dedicated PostgreSQL database"]
async fn scoped_configuration_rechecks_admin_after_waiting() {
    use rg_db::ops::{ci_scope_ops, org_ops};
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
    let (base, db) = common::spawn_test_app_on_env_db().await;
    let pg = DatabaseBackend::Postgres;
    assert_eq!(db.get_database_backend(), pg);
    let (owner_token, owner) =
        common::register_full(&base, "ci-owner", "ci-owner@example.invalid").await;
    let (token, actor) = common::register_full(&base, "ci-admin", "ci-admin@example.invalid").await;
    let org = org_ops::create_org(&db, "wait-org", None, None, owner, "private")
        .await
        .unwrap();
    let api = format!("{base}/api/v1");
    let client = Client::new();
    org_ops::add_org_member(&db, org.id, actor, "admin")
        .await
        .unwrap();
    let project: Value = client
        .post(format!("{api}/repos"))
        .bearer_auth(&owner_token)
        .json(&json!({"name":"service","org":"wait-org","private":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let repo_id = project["id"].as_i64().unwrap();
    let environments = format!("{api}/repos/wait-org/service/actions/environments");
    client
        .post(&environments)
        .bearer_auth(&owner_token)
        .json(&json!({"name":"production","protected":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let env = rg_db::ops::ci_environment_ops::find_by_name(&db, repo_id, "production")
        .await
        .unwrap()
        .unwrap();
    let tx = db.begin().await.unwrap();
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            pg,
            "SELECT pg_backend_pid() AS pid FROM organizations WHERE id = $1 FOR UPDATE",
            [org.id.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    let pid = row.try_get::<i32>("", "pid").unwrap();
    tx.query_one_raw(Statement::from_sql_and_values(
        pg,
        "SELECT id FROM ci_environments WHERE id = $1 FOR UPDATE",
        [env.id.into()],
    ))
    .await
    .unwrap()
    .unwrap();
    let env_task = tokio::spawn(
        client
            .put(format!("{environments}/by-name/production/secrets/DEPLOY"))
            .bearer_auth(&token)
            .json(&json!({"value":"fixture-only"}))
            .send(),
    );
    let task = tokio::spawn(
        client
            .put(format!("{api}/orgs/wait-org/actions/variables/MODE"))
            .bearer_auth(&token)
            .json(&json!({"value":"ok","scope":{"visibility":"private"}}))
            .send(),
    );
    let mut waiting = false;
    for _ in 0..150 {
        let row = db
            .query_one_raw(Statement::from_sql_and_values(
                pg,
                "SELECT COUNT(*) AS n FROM pg_stat_activity WHERE datname = current_database()
             AND $1 = ANY(pg_blocking_pids(pid)) AND wait_event_type = 'Lock'",
                [pid.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        if row.try_get::<i64>("", "n").unwrap() == 2 {
            waiting = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(waiting, "request did not reach the scope lock");
    org_ops::remove_org_member(&db, org.id, actor)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for pending in [task, env_task] {
        let response = pending.await.unwrap().unwrap();
        assert!(
            matches!(response.status().as_u16(), 403 | 404),
            "unexpected HTTP {}",
            response.status()
        );
    }
    assert!(ci_scope_ops::env_list(&db, env.id)
        .await
        .unwrap()
        .is_empty());
    assert!(
        ci_scope_ops::org_get(&db, org.id, ci_scope_ops::Kind::Variable, "MODE")
            .await
            .unwrap()
            .is_none()
    );
}
