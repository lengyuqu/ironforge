mod common;

use common::{register_full, spawn_test_app_on_env_db_with_root, spawn_test_app_with_root};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};

async fn request(req: RequestBuilder, want: StatusCode) -> Value {
    let response = req.send().await.unwrap();
    let status = response.status();
    let value: Value = response.json().await.unwrap();
    assert_eq!(status, want, "{value}");
    value
}

#[tokio::test]
async fn homepage_roundtrip_and_version_protection() {
    let (base, _, _) = spawn_test_app_with_root().await;
    let (token, _) = register_full(&base, "homepage-owner", "homepage-owner@invalid.test").await;
    let (reader, _) = register_full(&base, "homepage-reader", "homepage-reader@invalid.test").await;
    let client = Client::new();
    let create_url = format!("{base}/api/v1/repos");
    let detail_url = format!("{create_url}/homepage-owner/sandbox");
    let site = "https://project.example.test/docs?q=rust";
    assert_eq!(
        request(client.get(format!("{base}/health")), StatusCode::OK).await
            ["supports_repo_homepage"],
        true
    );
    let created = request(
        client
            .post(&create_url)
            .bearer_auth(&token)
            .json(&json!({"name":"sandbox","site":site})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(created["site"], site);
    let version = &created["settings_version"];
    for (actor, new_site, status) in [
        (
            &reader,
            json!("https://forbidden.invalid"),
            StatusCode::FORBIDDEN,
        ),
        (
            &token,
            json!("javascript:alert(1)"),
            StatusCode::BAD_REQUEST,
        ),
        (
            &token,
            json!("https://user:secret@example.test"),
            StatusCode::BAD_REQUEST,
        ),
        (&token, Value::Null, StatusCode::OK),
    ] {
        request(
            client
                .patch(&detail_url)
                .bearer_auth(actor)
                .json(&json!({"expected_version": version, "site": new_site})),
            status,
        )
        .await;
    }
    let cleared = request(client.get(&detail_url), StatusCode::OK).await;
    assert!(cleared["site"].is_null());
    assert_ne!(&cleared["settings_version"], version);
    request(
        client
            .patch(&detail_url)
            .bearer_auth(&token)
            .json(&json!({"expected_version": version, "site": site})),
        StatusCode::CONFLICT,
    )
    .await;
}

#[tokio::test]
async fn language_and_archive_filters_count_visible_matches_before_paginating() {
    use sea_orm::{ConnectionTrait, Statement};
    let (base, db, _) = spawn_test_app_on_env_db_with_root().await;
    let (token, _) = register_full(&base, "language-owner", "language-owner@invalid.test").await;
    let client = Client::new();
    let create_url = format!("{base}/api/v1/repos");
    for (name, language, private) in [
        ("a-python", "Python", false),
        ("b-archived", "Rust", false),
        ("c-public", "Rust", false),
        ("d-private", "Rust", true),
    ] {
        let repo = request(
            client
                .post(&create_url)
                .bearer_auth(&token)
                .json(&json!({"name":name, "is_private":private})),
            StatusCode::CREATED,
        )
        .await;
        let backend = db.get_database_backend();
        let sql = rg_db::prepare_sql(backend,
            "INSERT INTO code_fts (repo_id, file_path, file_name, content, language) VALUES (?, ?, ?, ?, ?)");
        db.execute_raw(Statement::from_sql_and_values(
            backend,
            &sql,
            [
                repo["id"].as_i64().unwrap().into(),
                "source".into(),
                "source".into(),
                "example".into(),
                language.into(),
            ],
        ))
        .await
        .unwrap();
        if name == "b-archived" {
            request(
                client
                    .post(format!("{create_url}/language-owner/{name}/archive"))
                    .bearer_auth(&token),
                StatusCode::OK,
            )
            .await;
        }
    }
    let url = format!("{create_url}/language-owner?language=rUsT&archived=false&per_page=1");
    for (page, name, has_next) in [(1, "c-public", true), (2, "d-private", false)] {
        let page = request(
            client.get(format!("{url}&page={page}")).bearer_auth(&token),
            StatusCode::OK,
        )
        .await;
        assert_eq!(page["applied_filters"], json!(["archived", "language"]));
        assert_eq!(page["pagination"]["total"], 2);
        assert_eq!(page["pagination"]["has_next"], has_next);
        assert_eq!(page["data"][0]["name"], name);
    }
    let public = request(client.get(url), StatusCode::OK).await;
    assert_eq!(public["pagination"]["total"], 1);
    assert_eq!(public["data"][0]["name"], "c-public");
}
