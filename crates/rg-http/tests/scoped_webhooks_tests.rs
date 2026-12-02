mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

async fn checked(request: RequestBuilder, expected: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let path = response.url().path().to_owned();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    assert_eq!(status, expected, "{path}: {body}");
    body
}

async fn receiver() -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::{extract::Path, routing::post, Router};
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let seen = attempts.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/{kind}",
        post(move |Path(kind): Path<String>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(kind);
                StatusCode::OK
            }
        }),
    );
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), attempts)
}

async fn wait_for_history(request: RequestBuilder, count: usize) -> Vec<Value> {
    for _ in 0..60 {
        let body = checked(request.try_clone().unwrap(), StatusCode::OK).await;
        let rows = body.as_array().unwrap();
        if rows.len() == count {
            return rows.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("did not observe {count} webhook deliveries");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scope_permissions_dispatch_default_copies_and_redelivery() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let (admin, admin_id) =
        register_full(&base, "scope-site-admin", "scope-site-admin@example.test").await;
    let (org_owner, _) =
        register_full(&base, "scope-org-owner", "scope-org-owner@example.test").await;
    let (outsider, _) = register_full(&base, "scope-outsider", "scope-outsider@example.test").await;
    let mut admin_row: rg_db::entities::user::ActiveModel =
        rg_db::ops::user_ops::find_by_id(&db, admin_id)
            .await
            .unwrap()
            .unwrap()
            .into();
    admin_row.is_admin = sea_orm::Set(true);
    use sea_orm::ActiveModelTrait;
    admin_row.update(&db).await.unwrap();
    let client = Client::new();
    let request = |token: &str, method: Method, path: &str| {
        client
            .request(method, format!("{base}/api/v1{path}"))
            .bearer_auth(token)
    };

    checked(
        request(&org_owner, Method::POST, "/orgs").json(&json!({"name":"scope-hooks-org"})),
        StatusCode::CREATED,
    )
    .await;
    checked(
        request(&outsider, Method::POST, "/repos").json(&json!({"name":"old-repo"})),
        StatusCode::CREATED,
    )
    .await;
    let (endpoint, attempts) = receiver().await;
    let hook = |kind: &str| {
        json!({
            "url": format!("{endpoint}/{kind}?configured=private"),
            "secret": "only-used-in-this-test",
            "events": ["issues"],
            "channel": "gitea"
        })
    };
    let org_hooks = "/orgs/scope-hooks-org/hooks";
    let system_hooks = "/admin/hooks/system";
    let defaults = "/admin/hooks/default";
    checked(
        request(&outsider, Method::GET, org_hooks),
        StatusCode::FORBIDDEN,
    )
    .await;
    checked(
        request(&outsider, Method::GET, system_hooks),
        StatusCode::FORBIDDEN,
    )
    .await;
    checked(
        request(&org_owner, Method::POST, defaults).json(&hook("default")),
        StatusCode::FORBIDDEN,
    )
    .await;
    let org = checked(
        request(&org_owner, Method::POST, org_hooks).json(&hook("organization")),
        StatusCode::CREATED,
    )
    .await;
    let sys = checked(
        request(&admin, Method::POST, system_hooks).json(&hook("system")),
        StatusCode::CREATED,
    )
    .await;
    let template = checked(
        request(&admin, Method::POST, defaults).json(&hook("default")),
        StatusCode::CREATED,
    )
    .await;
    use sea_orm::{ConnectionTrait, DbBackend};
    if db.get_database_backend() == DbBackend::MySql {
        let oversized_url = format!("{endpoint}/{}", "a".repeat(256));
        checked(
            request(&admin, Method::POST, defaults)
                .json(&json!({"url": &oversized_url, "events": ["push"]})),
            StatusCode::BAD_REQUEST,
        )
        .await;
        checked(
            request(
                &admin,
                Method::PATCH,
                &format!("{defaults}/{}", template["id"]),
            )
            .json(&json!({"url": oversized_url})),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert!(org["secret"].is_null());
    assert_eq!(org["url"], endpoint);
    assert_eq!(org["scope"], "organization");
    assert_eq!(sys["scope"], "system");
    assert_eq!(template["scope"], "default");
    checked(
        request(
            &org_owner,
            Method::GET,
            &format!("{org_hooks}/{}", sys["id"]),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;
    checked(
        request(
            &admin,
            Method::GET,
            &format!("{system_hooks}/{}", org["id"]),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;
    checked(
        request(
            &admin,
            Method::GET,
            &format!("{defaults}/{}/deliveries", template["id"]),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;

    let new_repo = checked(
        request(&org_owner, Method::POST, "/repos")
            .json(&json!({"name":"new-repo","org":"scope-hooks-org","is_private":true})),
        StatusCode::CREATED,
    )
    .await;
    let new_path = "/repos/scope-hooks-org/new-repo";
    let old_path = "/repos/scope-outsider/old-repo";
    let copied = checked(
        request(&org_owner, Method::GET, &format!("{new_path}/hooks")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(copied.as_array().unwrap().len(), 1);
    assert_eq!(copied[0]["repo_id"], new_repo["id"]);
    assert_eq!(copied[0]["channel"], "gitea");
    assert_eq!(
        checked(
            request(&outsider, Method::GET, &format!("{old_path}/hooks")),
            StatusCode::OK
        )
        .await,
        json!([])
    );
    checked(
        request(
            &admin,
            Method::PATCH,
            &format!("{defaults}/{}", template["id"]),
        )
        .json(&json!({"active":false})),
        StatusCode::OK,
    )
    .await;

    checked(
        request(&org_owner, Method::POST, &format!("{new_path}/issues"))
            .json(&json!({"title":"Organization event"})),
        StatusCode::CREATED,
    )
    .await;
    checked(
        request(&outsider, Method::POST, &format!("{old_path}/issues"))
            .json(&json!({"title":"Personal event"})),
        StatusCode::CREATED,
    )
    .await;

    let org_base = format!("{org_hooks}/{}", org["id"]);
    let sys_base = format!("{system_hooks}/{}", sys["id"]);
    let copied_base = format!("{new_path}/hooks/{}", copied[0]["id"]);
    let org_history = || request(&org_owner, Method::GET, &format!("{org_base}/deliveries"));
    let sys_history = || request(&admin, Method::GET, &format!("{sys_base}/deliveries"));
    let copied_history = || {
        request(
            &org_owner,
            Method::GET,
            &format!("{copied_base}/deliveries"),
        )
    };
    let rows = wait_for_history(org_history(), 1).await;
    let record = &rows[0];
    assert_eq!(record["source_repo_id"], new_repo["id"]);
    assert_eq!(record["source_repository"], "scope-hooks-org/new-repo");
    let sys_rows = wait_for_history(sys_history(), 2).await;
    assert!(sys_rows
        .iter()
        .any(|row| row["source_repository"] == "scope-outsider/old-repo"));
    let copied_rows = wait_for_history(copied_history(), 1).await;
    let copied_record = &copied_rows[0];
    let copied_payload = copied_record["request_payload"].as_str().unwrap();
    assert!(copied_payload.len() > 255);
    assert!(copied_payload.contains("Organization event"));
    {
        let mut received = attempts.lock().unwrap().clone();
        received.sort();
        assert_eq!(received, ["default", "organization", "system", "system"]);
    }

    let record_id = record["id"].as_i64().unwrap();
    checked(
        request(
            &admin,
            Method::POST,
            &format!("{sys_base}/deliveries/{record_id}/redeliver"),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;
    checked(
        request(
            &org_owner,
            Method::POST,
            &format!("{org_base}/deliveries/{record_id}/redeliver"),
        ),
        StatusCode::OK,
    )
    .await;
    wait_for_history(org_history(), 2).await;
    checked(
        request(
            &org_owner,
            Method::POST,
            &format!("{copied_base}/deliveries/{}/redeliver", copied_record["id"]),
        ),
        StatusCode::OK,
    )
    .await;
    let replayed = wait_for_history(copied_history(), 2).await;
    assert!(replayed
        .iter()
        .all(|row| row["request_payload"] == copied_payload));
    assert_eq!(
        attempts
            .lock()
            .unwrap()
            .iter()
            .filter(|kind| *kind == "default")
            .count(),
        2
    );
    assert_eq!(
        attempts
            .lock()
            .unwrap()
            .iter()
            .filter(|kind| *kind == "organization")
            .count(),
        2
    );
    assert_eq!(
        attempts
            .lock()
            .unwrap()
            .iter()
            .filter(|kind| *kind == "system")
            .count(),
        2
    );

    let sample = checked(
        request(&org_owner, Method::POST, &format!("{org_base}/test")),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(sample["event"], "webhook.test");
    checked(
        request(
            &org_owner,
            Method::POST,
            &format!("{org_base}/deliveries/{}/redeliver", sample["id"]),
        ),
        StatusCode::BAD_REQUEST,
    )
    .await;

    // A transfer keeps the recorded source but prevents an old org hook from replaying it.
    use rg_db::entities::repository;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    repository::Entity::update_many()
        .filter(repository::Column::Id.eq(new_repo["id"].as_i64().unwrap()))
        .col_expr(
            repository::Column::OrgId,
            sea_orm::sea_query::Expr::value(None::<i64>),
        )
        .exec(&db)
        .await
        .unwrap();
    checked(
        request(
            &org_owner,
            Method::POST,
            &format!("{org_base}/deliveries/{record_id}/redeliver"),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;
}
