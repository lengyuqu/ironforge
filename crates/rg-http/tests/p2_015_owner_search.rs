//! The guarded Git search endpoints may acknowledge a genuinely unborn repo.

mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

#[tokio::test]
async fn guarded_default_ref_can_confirm_an_unborn_repository() {
    let (base, _) = spawn_test_app_on_env_db().await;
    let owner = "owner-search-user";
    let (token, _) = register_full(&base, owner, "owner-search-user@example.com").await;
    let http = Client::new();
    let repo = http
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&token)
        .json(&json!({"name": "unborn", "is_private": true, "auto_init": false}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    let code = format!(
        "{base}/api/v1/ai/repos/{owner}/unborn/search/code?q=needle&source=git&scoped=true"
    );
    let commits =
        format!("{base}/api/v1/repos/{owner}/unborn/search/commits?q=needle&bounded=true");
    for endpoint in [&code, &commits] {
        for (query, expected) in [
            ("", StatusCode::NOT_FOUND),
            ("&allow_empty=true&ref=main", StatusCode::BAD_REQUEST),
        ] {
            let response = http
                .get(format!("{endpoint}{query}"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }

        let anonymous = http
            .get(format!("{endpoint}&allow_empty=true"))
            .send()
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    }

    let response = http
        .get(format!("{code}&allow_empty=true&extension=rs"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let headers = response.headers();
    assert_eq!(headers["x-code-search-empty"], "true");
    assert_eq!(headers["x-code-search-scoped"], "true");
    assert_eq!(headers["x-code-search-filters"], "extension");
    assert_eq!(headers["x-code-search-repo-id"], id.to_string());
    assert_eq!(headers["x-total-count"], "0");
    assert!(!headers.contains_key("x-code-search-commit"));
    assert_eq!(response.json::<Value>().await.unwrap(), json!([]));

    let response = http
        .get(format!("{commits}&allow_empty=true&merge=false"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(response["empty_repository"], true);
    assert_eq!(response["scope_guarded"], true);
    assert_eq!(response["scan_bounded"], true);
    assert_eq!(response["repository_id"], id);
    assert_eq!(response["total"], 0);
    assert_eq!(response["commits"], json!([]));
    assert_eq!(response["applied_filters"], json!(["merge"]));
}
