//! HTTP regression for the organization grant contract and live authorization.

mod common;

use chrono::{TimeDelta, Utc};
use common::{register_user, spawn_test_app_on_env_db};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use rg_db::{
    entities::organization_grant_request as request,
    sea_orm::{sea_query::Expr, ColumnTrait, EntityTrait, QueryFilter},
};
use serde_json::{json, Value};

const OPERATIONS: &[(&str, &str)] = &[
    ("get", "/org-grants/capabilities"),
    ("get", "/orgs/{name}/grants"),
    ("get", "/orgs/{name}/grants/{id}"),
    ("patch", "/orgs/{name}/grants/{id}"),
    ("post", "/orgs/{name}/grants/requests"),
    ("get", "/orgs/{name}/grants/requests/{request_id}"),
    ("post", "/orgs/{name}/grants/requests/{request_id}/decision"),
    ("post", "/orgs/{name}/grants/{id}/revoke"),
    ("post", "/orgs/{name}/grants/{id}/sessions"),
    ("get", "/orgs/{name}/grants/repositories"),
];

async fn expect(request: RequestBuilder, status: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), status, "{}", response.url().path());
    response.json().await.unwrap_or(Value::Null)
}

#[tokio::test]
async fn scoped_rest_writes_replay_consent_resolution_and_expiry() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let web_jwt = register_user(&base, "grants-c", "grants-c@tests.invalid", "Qz7!wRtm-Org").await;
    let cookie = format!("ironforge_token={web_jwt}");
    let api = format!("{base}/api/v1");
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let openapi = expect(
        client
            .get(format!("{base}/api-docs/openapi.json"))
            .bearer_auth(&web_jwt),
        StatusCode::OK,
    )
    .await;
    for (method, template) in OPERATIONS {
        assert!(
            openapi["paths"][*template][*method].is_object(),
            "missing operation {method} {template}"
        );
    }
    assert_eq!(
        expect(
            client.get(format!("{api}/org-grants/capabilities")),
            StatusCode::OK
        )
        .await["protocol_version"],
        1
    );

    expect(
        client
            .post(format!("{api}/orgs"))
            .bearer_auth(&web_jwt)
            .json(&json!({ "name":"grants-org", "visibility":"private" })),
        StatusCode::CREATED,
    )
    .await;
    let repo_id = expect(
        client
            .post(format!("{api}/repos"))
            .bearer_auth(&web_jwt)
            .json(&json!({"name":"core","is_private":true,"org":"grants-org"})),
        StatusCode::CREATED,
    )
    .await["id"]
        .as_i64()
        .unwrap();
    let pat = expect(client.post(format!("{api}/users/tokens")).bearer_auth(&web_jwt)
        .json(&json!({"name":"grant-regression","scopes":"repo","repos":["grants-org/core"],"refs":["main"]})),
        StatusCode::CREATED).await["token"].as_str().unwrap().to_owned();
    let grant_api = format!("{api}/orgs/grants-org/grants");
    let request_id = uuid::Uuid::new_v4().to_string();
    let range = json!({
        "permission":"write", "repository_ids":[repo_id],
        "expires_at":(Utc::now() + TimeDelta::hours(3)).to_rfc3339(),
    });
    let proposal = json!({"request_id": request_id, "bounds": range});
    let submit = || {
        client
            .post(format!("{grant_api}/requests"))
            .bearer_auth(&pat)
            .json(&proposal)
    };
    let first = expect(submit(), StatusCode::CREATED).await;
    assert_eq!(
        expect(submit(), StatusCode::CREATED).await["id"],
        first["id"]
    );
    let grant_id = first["grant_id"].as_i64().unwrap();
    let decision_url = format!("{grant_api}/requests/{request_id}/decision");
    let decide = |approve| {
        client
            .post(&decision_url)
            .header("cookie", &cookie)
            .json(&json!({"approve":approve}))
    };
    expect(
        client
            .post(&decision_url)
            .bearer_auth(&web_jwt)
            .json(&json!({"approve":true})),
        StatusCode::FORBIDDEN,
    )
    .await;
    expect(
        decide(true).header("sec-fetch-site", "cross-site"),
        StatusCode::FORBIDDEN,
    )
    .await;
    expect(decide(true).header("origin", &base), StatusCode::OK).await;
    expect(decide(true), StatusCode::OK).await;
    expect(decide(false), StatusCode::CONFLICT).await;

    let exchange = |version| {
        client
            .post(format!("{grant_api}/{grant_id}/sessions"))
            .bearer_auth(&pat)
            .header("x-ironforge-grant-exchange", "1")
            .json(&json!({"expected_version":version}))
    };
    let scoped = expect(exchange(1), StatusCode::OK).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = |method, path: &str| {
        client
            .request(method, format!("{api}/{path}"))
            .bearer_auth(&scoped)
    };
    expect(
        request(Method::GET, "repos/grants-org/core"),
        StatusCode::OK,
    )
    .await;
    expect(request(Method::GET, "repos"), StatusCode::FORBIDDEN).await;
    expect(request(Method::GET, "users/me"), StatusCode::FORBIDDEN).await;
    expect(
        request(Method::GET, "repos/grants-org/core").header("cookie", &cookie),
        StatusCode::FORBIDDEN,
    )
    .await;
    let listed = expect(
        request(Method::GET, "orgs/grants-org/grants/repositories"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed[0]["id"], repo_id);
    expect(
        request(Method::POST, "repos/grants-org/core/issues")
            .json(&json!({"title":"Scoped issue"})),
        StatusCode::CREATED,
    )
    .await;

    let later_range = json!({
        "permission":"write", "repository_ids":[repo_id],
        "expires_at":(Utc::now() + TimeDelta::hours(6)).to_rfc3339(),
    });
    let overdue = expect(
        client
            .post(format!("{grant_api}/requests"))
            .bearer_auth(&pat)
            .json(&json!({"bounds":later_range})),
        StatusCode::CREATED,
    )
    .await;
    let expired_id = overdue["id"].as_str().unwrap();
    request::Entity::update_many()
        .col_expr(
            request::Column::ReviewExpiresAt,
            Expr::value(Utc::now() - TimeDelta::seconds(1)),
        )
        .filter(request::Column::Id.eq(expired_id))
        .exec(&db)
        .await
        .unwrap();
    let review = format!("{grant_api}/requests/{expired_id}");
    assert_eq!(
        expect(
            client.get(&review).header("cookie", &cookie),
            StatusCode::OK
        )
        .await["state"],
        "expired"
    );
    expect(
        client
            .post(format!("{review}/decision"))
            .header("cookie", &cookie)
            .json(&json!({"approve":true})),
        StatusCode::CONFLICT,
    )
    .await;
    expect(
        request(Method::GET, "repos/grants-org/core/issues"),
        StatusCode::OK,
    )
    .await;

    let narrow = || {
        client
            .patch(format!("{grant_api}/{grant_id}"))
            .bearer_auth(&pat)
            .json(&json!({"expected_version":1,"bounds":{
                "permission":"read","repository_ids":[repo_id],"expires_at":range["expires_at"],
            }}))
    };
    let (a, b) = tokio::join!(narrow().send(), narrow().send());
    let mut statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    expect(
        request(Method::GET, "repos/grants-org/core"),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let narrow_token = expect(exchange(2), StatusCode::OK).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let repo = expect(
        client
            .get(format!("{api}/repos/grants-org/core"))
            .bearer_auth(&narrow_token),
        StatusCode::OK,
    )
    .await;
    assert_eq!(repo["viewer_can_write"], false);
    expect(
        client
            .post(format!("{grant_api}/{grant_id}/revoke"))
            .bearer_auth(&pat)
            .json(&json!({"expected_version":2})),
        StatusCode::OK,
    )
    .await;
    expect(exchange(2), StatusCode::CONFLICT).await;
    expect(
        client
            .get(format!("{api}/repos/grants-org/core"))
            .bearer_auth(&narrow_token),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let view = expect(
        client
            .get(format!("{grant_api}/{grant_id}"))
            .bearer_auth(&pat),
        StatusCode::OK,
    )
    .await;
    assert_eq!(view["grant"]["state"], "revoked");
    assert_eq!(view["history"].as_array().unwrap().len(), 5);
    let view_text = view.to_string();
    assert!(!view_text.contains(&scoped));
    assert!(!view_text.contains(&narrow_token));
}
