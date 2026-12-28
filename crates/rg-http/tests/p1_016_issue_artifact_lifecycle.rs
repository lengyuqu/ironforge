//! Real HTTP lifecycle. Use a fresh disposable IRONFORGE_TEST_DATABASE_URL.
mod common;

use reqwest::{Client, RequestBuilder, StatusCode};
use rg_db::entities::{audit_log, issue, issue_artifact, issue_artifact_version};
use rg_db::sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::{json, Value};

async fn expect(request: RequestBuilder, status: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let actual = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(actual, status, "{}", String::from_utf8_lossy(&bytes));
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn lifecycle(issue: &Value, deleted: bool) -> Value {
    json!({
        "expected_issue_id": issue["id"],
        "expected_updated_at": issue["updated_at"],
        "deleted": deleted,
    })
}

#[tokio::test]
async fn artifacts_keep_versioned_state_through_permission_and_issue_changes() {
    let (base, db) = common::spawn_test_app_on_env_db().await;
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (owner, _) = common::register_full(&base, "docs_owner", "docs_owner@example.invalid").await;
    let (reader, reader_id) =
        common::register_full(&base, "docs_author", "docs_author@example.invalid").await;
    let repos = format!("{base}/api/v1/repos");
    for name in ["src", "target"] {
        expect(
            http.post(&repos)
                .bearer_auth(&owner)
                .json(&json!({"name":name,"is_private":true})),
            StatusCode::CREATED,
        )
        .await;
    }
    let repo = format!("{repos}/docs_owner/src");
    let repo_meta = expect(http.get(&repo).bearer_auth(&owner), StatusCode::OK).await;
    assert_eq!(repo_meta["supports_issue_artifact_lifecycle"], true);
    let team = format!("{repo}/collaborators");
    let grant = || {
        http.post(&team)
            .bearer_auth(&owner)
            .json(&json!({"user_id":reader_id,"permission":"read"}))
    };
    expect(grant(), StatusCode::CREATED).await;
    let issue_row = expect(
        http.post(format!("{repo}/issues"))
            .bearer_auth(&reader)
            .json(&json!({"title":"Issue with a document"})),
        StatusCode::CREATED,
    )
    .await;
    let issue_id = issue_row["id"].as_i64().unwrap();
    let parent = format!("{repo}/issues/{}", issue_row["number"]);
    let collection = format!("{parent}/artifacts");
    let create = || {
        http.post(&collection)
            .bearer_auth(&reader)
            .header("Idempotency-Key", "create-once")
            .json(&json!({"kind":"markdown", "title":"Old plan", "body":"# Original\n"}))
    };
    let article = expect(create(), StatusCode::CREATED).await;
    expect(
        http.post(&collection).bearer_auth(&reader).json(&json!({
            "kind":"text", "title":"Notes", "body":"Unrelated notes"
        })),
        StatusCode::CREATED,
    )
    .await;
    let artifact_id = article["id"].as_i64().unwrap();
    let item = format!("{collection}/{artifact_id}");
    let history = format!("{item}/history");
    let restore = format!("{item}/restore");
    let rollback = format!("{item}/restore-version");
    let recycle = format!("{collection}?deleted=true&type=markdown");
    let get = |url: &str| http.get(url).bearer_auth(&owner);

    let markdown = expect(
        get(&format!("{collection}?type=markdown&per_page=1")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(markdown["pagination"]["total"], 1);
    assert_eq!(markdown["data"][0]["id"], artifact_id);
    let edit = || {
        http.patch(&item)
            .bearer_auth(&reader)
            .header("Idempotency-Key", "edit-once")
            .json(&json!({"expected_version":1, "title":"New plan", "body":"# Revised\n"}))
    };
    let edited = expect(edit(), StatusCode::OK).await;

    let delete = |credential: &str, key: &str| {
        http.delete(&item)
            .bearer_auth(credential)
            .header("Idempotency-Key", key)
            .json(&json!({"expected_version":2}))
    };
    let (left, right) = tokio::join!(
        delete(&reader, "delete-once").send(),
        delete(&reader, "delete-once").send()
    );
    let mut responses = Vec::new();
    let mut replays = 0;
    for response in [left.unwrap(), right.unwrap()] {
        assert_eq!(response.status(), StatusCode::OK);
        replays += u8::from(response.headers().contains_key("idempotent-replay"));
        responses.push(response.json::<Value>().await.unwrap());
    }
    assert_eq!(replays, 1);
    let removed = &responses[0];
    assert_eq!(removed, &responses[1]);
    assert_eq!(removed["version"], 3);
    assert_eq!(removed["operation"], "delete");
    assert_eq!(removed["updated_by"], reader_id);
    assert_eq!(removed["deleted"], true);
    assert!(removed.get("body").is_none());
    assert_eq!(
        expect(delete(&reader, "stale"), StatusCode::CONFLICT).await["error"]["code"],
        "VERSION_CONFLICT"
    );

    expect(get(&item), StatusCode::NOT_FOUND).await;
    expect(create(), StatusCode::NOT_FOUND).await;
    expect(edit(), StatusCode::NOT_FOUND).await;
    expect(get(&format!("{item}?version=1")), StatusCode::NOT_FOUND).await;
    let active = expect(get(&collection), StatusCode::OK).await;
    assert_eq!(active["pagination"]["total"], 1);
    assert_eq!(active["data"][0]["kind"], "text");
    let recycled = expect(get(&recycle), StatusCode::OK).await;
    assert_eq!(recycled["data"][0]["id"], artifact_id);
    assert_eq!(recycled["data"][0]["version"], 3);
    let page = expect(get(&format!("{history}?per_page=1&page=2")), StatusCode::OK).await;
    assert_eq!(page["pagination"]["total"], 3);
    assert_eq!(page["data"][0]["operation"], "edit");
    assert!(page["data"][0].get("body").is_none());

    expect(
        http.post(format!("{parent}/lock"))
            .bearer_auth(&owner)
            .json(&json!({})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        expect(delete(&reader, "delete-once"), StatusCode::FORBIDDEN).await["error"]["code"],
        "DISCUSSION_LOCKED"
    );
    expect(
        http.post(format!("{parent}/unlock"))
            .bearer_auth(&owner)
            .json(&json!({})),
        StatusCode::OK,
    )
    .await;
    expect(
        http.delete(format!("{team}/{reader_id}"))
            .bearer_auth(&owner),
        StatusCode::NO_CONTENT,
    )
    .await;
    expect(delete(&reader, "delete-once"), StatusCode::FORBIDDEN).await;
    expect(
        http.get(&history).bearer_auth(&reader),
        StatusCode::FORBIDDEN,
    )
    .await;
    expect(grant(), StatusCode::CREATED).await;

    let parent_lifecycle = format!("{parent}/lifecycle");
    let current = expect(get(&parent_lifecycle), StatusCode::OK).await;
    let hidden = expect(
        http.put(&parent_lifecycle)
            .bearer_auth(&owner)
            .json(&lifecycle(&current, true)),
        StatusCode::OK,
    )
    .await;
    expect(get(&history), StatusCode::NOT_FOUND).await;
    expect(get(&recycle), StatusCode::NOT_FOUND).await;
    expect(delete(&reader, "delete-once"), StatusCode::NOT_FOUND).await;
    expect(
        http.put(&parent_lifecycle)
            .bearer_auth(&owner)
            .json(&lifecycle(&hidden, false)),
        StatusCode::OK,
    )
    .await;
    assert_eq!(expect(get(&recycle), StatusCode::OK).await, recycled);

    let restore_req = |key: &str| {
        http.post(&restore)
            .bearer_auth(&reader)
            .header("Idempotency-Key", key)
            .json(&json!({"expected_version":3}))
    };
    let rollback_req = |token: &str, url: &str| {
        http.post(url)
            .bearer_auth(token)
            .header("Idempotency-Key", "restore-v1")
            .json(&json!({"expected_version":4, "source_version":1}))
    };
    let (left, right) = tokio::join!(
        restore_req("restore-a").send(),
        restore_req("restore-b").send()
    );
    let mut outcomes = [left.unwrap().status(), right.unwrap().status()];
    outcomes.sort();
    assert_eq!(outcomes, [StatusCode::OK, StatusCode::CONFLICT]);
    let active = expect(get(&item), StatusCode::OK).await;
    assert_eq!(active["version"], 4);
    assert_eq!(active["body"], "# Revised\n");
    assert_eq!(expect(create(), StatusCode::CREATED).await, article);
    assert_eq!(expect(edit(), StatusCode::OK).await, edited);
    let restored = expect(rollback_req(&reader, &rollback), StatusCode::OK).await;
    assert_eq!(restored["version"], 5);
    assert_eq!(restored["body"], "# Original\n");
    assert_eq!(restored["title"], "Old plan");
    assert_eq!(restored["restored_from_version"], 1);
    assert_eq!(
        expect(delete(&reader, "delete-once"), StatusCode::OK).await,
        *removed
    );
    assert_eq!(
        expect(get(&format!("{item}?version=1")), StatusCode::OK).await,
        article
    );
    expect(get(&format!("{item}?version=3")), StatusCode::NOT_FOUND).await;

    let moved = expect(
        http.post(format!("{parent}/transfer"))
            .bearer_auth(&owner)
            .json(&json!({
                "new_owner":"docs_owner", "repo_name":"target",
            })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(moved["id"], issue_id);
    expect(get(&history), StatusCode::NOT_FOUND).await;
    expect(rollback_req(&reader, &rollback), StatusCode::NOT_FOUND).await;
    let moved_item = format!(
        "{repos}/docs_owner/target/issues/{}/artifacts/{artifact_id}",
        moved["number"]
    );
    expect(
        http.get(&moved_item).bearer_auth(&reader),
        StatusCode::FORBIDDEN,
    )
    .await;
    let moved_history = expect(get(&format!("{moved_item}/history")), StatusCode::OK).await;
    assert_eq!(moved_history["pagination"]["total"], 5);
    assert_eq!(moved_history["data"][0]["restored_from_version"], 1);
    assert_eq!(expect(get(&moved_item), StatusCode::OK).await, restored);
    let audit_count = audit_log::Entity::find()
        .filter(audit_log::Column::ResourceType.eq("issue_artifact"))
        .filter(audit_log::Column::ResourceId.eq(artifact_id))
        .count(&db)
        .await
        .unwrap();
    assert_eq!(audit_count, 3);

    issue::Entity::delete_by_id(issue_id)
        .exec(&db)
        .await
        .unwrap();
    assert!(issue_artifact::Entity::find_by_id(artifact_id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        issue_artifact_version::Entity::find()
            .filter(issue_artifact_version::Column::ArtifactId.eq(artifact_id))
            .count(&db)
            .await
            .unwrap(),
        0
    );
}

#[test]
fn openapi_documents_artifact_lifecycle_contracts() {
    let spec: Value = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    let schemas = &spec["components"]["schemas"];
    assert_eq!(
        schemas["RepoResponse"]["properties"]["supports_issue_artifact_lifecycle"]["type"],
        json!(["boolean", "null"])
    );
    let collection = "/repos/{owner}/{name}/issues/{number}/artifacts";
    let path = format!("{collection}/{{artifact_id}}");
    let params = spec["paths"][collection]["get"]["parameters"]
        .as_array()
        .unwrap();
    for (name, kind) in [("type", "string"), ("deleted", "boolean")] {
        assert!(params.iter().any(|param| param["name"] == name
            && param["in"] == "query"
            && param["schema"]["type"] == kind));
    }
    let history = &spec["paths"][format!("{path}/history")]["get"]["responses"]["200"]["content"]
        ["application/json"]["schema"]["$ref"];
    let reference = history
        .as_str()
        .and_then(|value| value.strip_prefix('#'))
        .unwrap();
    let entry = spec.pointer(reference).unwrap();
    assert_eq!(
        entry["properties"]["data"]["items"]["$ref"],
        "#/components/schemas/ArtifactHistoryEntry"
    );
    assert_eq!(
        schemas["ArtifactHistoryEntry"]["properties"]["version"]["type"],
        "integer"
    );
    assert_eq!(
        schemas["ArtifactMetadata"]["properties"]["version"]["type"],
        "integer"
    );
    for (suffix, method, model) in [
        ("", "delete", "ArtifactExpectedVersion"),
        ("/restore", "post", "ArtifactExpectedVersion"),
        ("/restore-version", "post", "RestoreArtifactVersion"),
    ] {
        let operation = &spec["paths"][format!("{path}{suffix}")][method];
        assert_eq!(
            operation["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{model}")
        );
        assert!(schemas[model]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("expected_version")));
        assert!(operation["responses"]["409"].is_object());
        assert_eq!(
            operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ArtifactVersion"
        );
        assert!(operation["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["in"] == "header" && p["name"] == "Idempotency-Key"));
    }
    assert!(schemas["RestoreArtifactVersion"]["required"]
        .as_array()
        .unwrap()
        .contains(&json!("source_version")));
}
