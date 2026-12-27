//! Exercise issue artifacts over HTTP using SQLite or an isolated test server DB.
mod common;

use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use rg_db::sea_orm::{ConnectionTrait, EntityTrait, Statement};
use serde_json::{json, Value};

async fn expect(response: Response, status: StatusCode) -> Value {
    let actual = response.status();
    let headers = response.headers().clone();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(actual, status, "{}", String::from_utf8_lossy(&bytes));
    if actual == StatusCode::NO_CONTENT {
        Value::Null
    } else {
        assert!(headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json"));
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn write(
    client: &Client,
    method: Method,
    url: &str,
    token: &str,
    data: &Value,
    key: Option<&str>,
) -> RequestBuilder {
    let req = client.request(method, url).bearer_auth(token).json(data);
    if let Some(key) = key {
        req.header("Idempotency-Key", key)
    } else {
        req
    }
}

async fn count(db: &rg_db::DatabaseConnection, table: &str) -> i64 {
    db.query_one_raw(Statement::from_string(
        db.get_database_backend(),
        format!("SELECT COUNT(*) AS total FROM {table}"),
    ))
    .await
    .unwrap()
    .unwrap()
    .try_get("", "total")
    .unwrap()
}

#[tokio::test]
async fn authorization_cas_durable_key_and_cascade() {
    let (base, db) = common::spawn_test_app_on_env_db().await;
    let http = Client::new();
    let (owner, owner_id) =
        common::register_full(&base, "artifact_owner", "artifact_owner@example.invalid").await;
    let (reader, reader_id) =
        common::register_full(&base, "artifact_reader", "artifact_reader@example.invalid").await;
    let outsider = common::register_full(
        &base,
        "artifact_outsider",
        "artifact_outsider@example.invalid",
    )
    .await
    .0;
    expect(
        http.post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name":"artifact_source","is_private":true}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let repo = format!("{base}/api/v1/repos/artifact_owner/artifact_source");
    let create_issue = |title: &str| {
        http.post(format!("{repo}/issues"))
            .bearer_auth(&reader)
            .json(&json!({"title": title}))
    };
    expect(
        write(
            &http,
            Method::POST,
            &format!("{repo}/collaborators"),
            &owner,
            &json!({"user_id":reader_id,"permission":"read"}),
            None,
        )
        .send()
        .await
        .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let issue = expect(
        create_issue("artifact issue").send().await.unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let other = expect(
        create_issue("other issue").send().await.unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let issue_path = format!("{repo}/issues/{}", issue["number"]);
    let collection = format!("{issue_path}/artifacts");
    let other_collection = format!("{repo}/issues/{}/artifacts", other["number"]);

    let article = json!({"title":"Checklist","kind":"markdown","body":"# Initial\n<script>plain source</script>\n"});
    for invalid in [
        json!({"title":"Checklist","kind":"markdown","body":"text","url":"https://example.org"}),
        json!({"title":"URL","kind":"link","url":"javascript:alert(1)"}),
        json!({"title":"URL","kind":"link","url":"https://private:credential@example.org"}),
        json!({"title":"multiline\nheader","kind":"text","body":"valid"}),
        json!({"title":"Control","kind":"text","body":"bad\u{202e}input"}),
        json!({"title":"Too large","kind":"text","body":"x".repeat(32 * 1024 + 1)}),
        json!({"title":"No body","kind":"text"}),
    ] {
        expect(
            write(&http, Method::POST, &collection, &owner, &invalid, None)
                .send()
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert_eq!(count(&db, "issue_artifacts").await, 0);

    let create = || {
        write(
            &http,
            Method::POST,
            &collection,
            &reader,
            &article,
            Some("one-document"),
        )
    };
    let (left, right) = tokio::join!(create().send(), create().send());
    let first = expect(left.unwrap(), StatusCode::CREATED).await;
    assert_eq!(first, expect(right.unwrap(), StatusCode::CREATED).await);
    assert_eq!(first["issue_id"], issue["id"]);
    assert_eq!(first["created_by"], reader_id);
    assert_eq!(first["version"], 1);
    assert_eq!(first["body"], article["body"]);
    let item = format!("{collection}/{}", first["id"]);
    let mismatched = write(
        &http,
        Method::POST,
        &collection,
        &reader,
        &json!({"title":"Other","kind":"text","body":"Changed"}),
        Some("one-document"),
    );
    let rejected = expect(
        mismatched.send().await.unwrap(),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(rejected["error"]["reason"], "IDEMPOTENCY_KEY_REUSED");

    let wrong = format!("{other_collection}/{}", first["id"]);
    expect(
        http.get(&wrong).bearer_auth(&owner).send().await.unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    let edit = json!({"expected_version":1,"title":"Renamed"});
    expect(
        write(&http, Method::PATCH, &wrong, &owner, &edit, None)
            .send()
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    expect(
        write(&http, Method::PATCH, &item, &outsider, &edit, None)
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
    )
    .await;
    expect(
        write(
            &http,
            Method::PATCH,
            &item,
            &owner,
            &json!({"expected_version":1,"url":"https://example.org"}),
            None,
        )
        .send()
        .await
        .unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let lock = || {
        http.post(format!("{issue_path}/lock"))
            .bearer_auth(&owner)
            .json(&json!({}))
    };
    expect(lock().send().await.unwrap(), StatusCode::OK).await;
    expect(create().send().await.unwrap(), StatusCode::FORBIDDEN).await;
    let edit_version = || {
        write(
            &http,
            Method::PATCH,
            &item,
            &owner,
            &edit,
            Some("edit-once"),
        )
    };
    let (left, right) = tokio::join!(edit_version().send(), edit_version().send());
    let second = expect(left.unwrap(), StatusCode::OK).await;
    assert_eq!(second, expect(right.unwrap(), StatusCode::OK).await);
    assert_eq!(second["updated_by"], owner_id);
    assert_eq!(second["version"], 2);
    assert_eq!(second["body"], first["body"]);
    let stale = expect(
        write(&http, Method::PATCH, &item, &owner, &edit, None)
            .send()
            .await
            .unwrap(),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale["error"]["code"], "VERSION_CONFLICT");
    let version_one = format!("{item}?version=1");
    assert_eq!(
        expect(
            http.get(&version_one)
                .bearer_auth(&reader)
                .send()
                .await
                .unwrap(),
            StatusCode::OK
        )
        .await,
        first
    );
    assert_eq!(count(&db, "issue_artifacts").await, 1);
    assert_eq!(count(&db, "issue_artifact_versions").await, 2);

    // Physical issue cleanup must remove both the artifact and its version audit.
    let result = rg_db::entities::issue::Entity::delete_by_id(issue["id"].as_i64().unwrap())
        .exec(&db)
        .await
        .unwrap();
    assert_eq!(result.rows_affected, 1);
    assert_eq!(count(&db, "issue_artifacts").await, 0);
    assert_eq!(count(&db, "issue_artifact_versions").await, 0);
}
