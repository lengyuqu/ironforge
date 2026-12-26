//! HTTP regressions. Use only a disposable database for IRONFORGE_TEST_DATABASE_URL.
mod common;

use reqwest::{Client, Response, StatusCode};
use rg_db::entities::audit_log::{Column, Entity};
use rg_db::sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::{json, Value};

async fn body(response: Response, status: StatusCode) -> Value {
    let actual = response.status();
    let value: Value = response.json().await.unwrap();
    assert_eq!(actual, status, "{value}");
    value
}

fn transition(issue: &Value, deleted: bool) -> Value {
    json!({
        "expected_issue_id": issue["id"],
        "expected_updated_at": issue["updated_at"],
        "deleted": deleted,
    })
}

async fn audit_count(db: &rg_db::DatabaseConnection, id: i64, action: &str) -> u64 {
    Entity::find()
        .filter(Column::ResourceType.eq("issue"))
        .filter(Column::ResourceId.eq(id))
        .filter(Column::Action.eq(action))
        .count(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn type_filters_delete_restore_relations_and_permission_boundaries() {
    let (base, db) = common::spawn_test_app_on_env_db().await;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (owner, _) = common::register_full(&base, "life_owner", "life_owner@example.invalid").await;
    let (writer, writer_id) =
        common::register_full(&base, "life_writer", "life_writer@example.invalid").await;
    common::create_repo(&base, &owner, "source").await;
    common::create_repo(&base, &owner, "target").await;
    let repo = format!("{base}/api/v1/repos/life_owner/source");
    let source = format!("{repo}/issues");
    let other = format!("{base}/api/v1/repos/life_owner/target/issues");
    let capability = body(
        client.get(&repo).bearer_auth(&owner).send().await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(capability["supports_issue_type"], true);
    assert_eq!(
        client
            .post(format!("{repo}/collaborators"))
            .bearer_auth(&owner)
            .json(&json!({"user_id":writer_id,"permission":"write"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );

    let issue = body(
        client
            .post(&source)
            .bearer_auth(&owner)
            .json(&json!({"title":"lifecycle token alpha","issue_type":"bug"}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let id = issue["id"].as_i64().unwrap();
    let number = issue["number"].as_i64().unwrap();
    let target = format!("{source}/{number}");
    let lifecycle = format!("{target}/lifecycle");
    let second = body(client.post(&source).bearer_auth(&owner)
        .json(&json!({"title":"lifecycle token beta","issue_type":"task","parent":number,"blocked_by":[number]}))
        .send().await.unwrap(), StatusCode::CREATED).await;
    let second_url = format!("{source}/{}", second["number"]);
    let (_other_id, other_number) = common::create_issue(
        &base,
        &owner,
        "life_owner",
        "target",
        "lifecycle token gamma",
    )
    .await;
    assert_eq!(other_number, number);
    let compat = body(
        client
            .get(format!("{other}/{other_number}"))
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(compat["issue_type"].is_null());
    assert_eq!(
        client
            .put(format!("{other}/{other_number}/lifecycle"))
            .bearer_auth(&owner)
            .json(&transition(&issue, true))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        client
            .patch(&target)
            .bearer_auth(&owner)
            .json(&json!({"issue_type":"other"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let cleared = body(
        client
            .patch(&second_url)
            .bearer_auth(&writer)
            .json(&json!({"issue_type":null}))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(cleared["issue_type"].is_null());
    for (filter, expected) in [("bug", issue["id"].clone()), ("none", second["id"].clone())] {
        let page = body(
            client
                .get(format!("{source}?issue_type={filter}&per_page=1"))
                .bearer_auth(&owner)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(page["pagination"]["total"], 1);
        assert_eq!(page["data"][0]["id"], expected);
    }
    let search = format!("{base}/api/v1/search?type=issues&issue_type=bug");
    let found = body(
        client
            .get(&search)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(found["total"], 1);
    assert_eq!(found["applied_filters"], json!(["issue_type"]));
    assert_eq!(found["results"][0]["issue_type"], "bug");

    let comments = format!("{target}/comments");
    let comment = body(
        client
            .post(&comments)
            .bearer_auth(&owner)
            .json(&json!({"body":"retained comment"}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let comment_url = format!("{source}/comments/{}", comment["id"]);
    assert_eq!(
        client
            .get(format!("{source}/deleted"))
            .bearer_auth(&writer)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .put(&lifecycle)
            .bearer_auth(&writer)
            .json(&transition(&issue, true))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let current = body(
        client
            .get(&lifecycle)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let remove = || {
        client
            .put(&lifecycle)
            .bearer_auth(&owner)
            .json(&transition(&current, true))
            .send()
    };
    let (first, retry) = tokio::join!(remove(), remove());
    let tombstone = body(first.unwrap(), StatusCode::OK).await;
    assert_eq!(body(retry.unwrap(), StatusCode::OK).await, tombstone);
    assert!(tombstone["deleted_at"].is_string());
    assert_eq!(audit_count(&db, id, "issue.delete").await, 1);

    let page = body(
        client
            .get(format!("{source}/deleted?per_page=1"))
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(page["pagination"]["total"], 1);
    assert_eq!(page["data"][0], tombstone);
    for path in [
        target.clone(),
        comments.clone(),
        format!("{target}/assets"),
        format!("{comment_url}/assets"),
    ] {
        assert_eq!(
            client
                .get(&path)
                .bearer_auth(&owner)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(
        client
            .patch(&comment_url)
            .bearer_auth(&owner)
            .json(&json!({"body":"hidden rewrite"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .post(&comments)
            .bearer_auth(&owner)
            .json(&json!({"body":"hidden new comment"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .patch(&target)
            .bearer_auth(&owner)
            .json(&json!({"issue_type":"feature"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let relations = body(
        client
            .get(format!("{second_url}/relations"))
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(relations["parent"].is_null());
    assert_eq!(relations["blocked_by"], json!([]));
    assert_eq!(
        body(
            client
                .get(&search)
                .bearer_auth(&owner)
                .send()
                .await
                .unwrap(),
            StatusCode::OK
        )
        .await["total"],
        0
    );
    assert_eq!(
        body(
            client
                .get(&source)
                .bearer_auth(&owner)
                .send()
                .await
                .unwrap(),
            StatusCode::OK
        )
        .await["pagination"]["total"],
        1
    );

    let restore = || {
        client
            .put(&lifecycle)
            .bearer_auth(&owner)
            .json(&transition(&tombstone, false))
            .send()
    };
    let (first, retry) = tokio::join!(restore(), restore());
    let restored = body(first.unwrap(), StatusCode::OK).await;
    assert_eq!(body(retry.unwrap(), StatusCode::OK).await, restored);
    assert_eq!(restored["id"], id);
    assert_eq!(restored["number"], number);
    assert!(restored["deleted_at"].is_null());
    assert_eq!(audit_count(&db, id, "issue.restore").await, 1);
    assert_eq!(remove().await.unwrap().status(), StatusCode::CONFLICT);
    let restored_comments = body(
        client
            .get(&comments)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(restored_comments.as_array().unwrap().len(), 1);
    assert_eq!(restored_comments[0]["body"], "retained comment");
    let relations = body(
        client
            .get(format!("{second_url}/relations"))
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(relations["parent"]["number"], number);
    assert_eq!(relations["blocked_by"][0]["number"], number);

    let (movable_id, old_number) = common::create_issue(
        &base,
        &owner,
        "life_owner",
        "source",
        "move lifecycle issue",
    )
    .await;
    let old = format!("{source}/{old_number}");
    let moved = body(
        client
            .post(format!("{old}/transfer"))
            .bearer_auth(&owner)
            .json(&json!({"new_owner":"life_owner","repo_name":"target"}))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(moved["id"], movable_id);
    assert_eq!(
        client
            .get(&old)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PERMANENT_REDIRECT
    );
    assert_eq!(
        client
            .get(format!("{old}/lifecycle"))
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let moved_url = format!("{other}/{}", moved["number"]);
    let moved_lifecycle = format!("{moved_url}/lifecycle");
    let deletion = body(
        client
            .put(&moved_lifecycle)
            .bearer_auth(&owner)
            .json(&transition(&moved, true))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        client
            .get(&old)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let (_, next) = common::create_issue(&base, &owner, "life_owner", "target", "new number").await;
    assert!(next > moved["number"].as_i64().unwrap());
    body(
        client
            .put(&moved_lifecycle)
            .bearer_auth(&owner)
            .json(&transition(&deletion, false))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        client
            .get(&old)
            .bearer_auth(&owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PERMANENT_REDIRECT
    );
}

#[tokio::test]
async fn audit_failure_rolls_back_and_revoked_admin_cannot_restore() {
    let (base, db) = common::spawn_test_app_with_db().await;
    let client = Client::new();
    let (owner, _) =
        common::register_full(&base, "life_rollback", "life_rollback@example.invalid").await;
    let (admin, admin_id) =
        common::register_full(&base, "life_admin", "life_admin@example.invalid").await;
    common::create_repo(&base, &owner, "rollback").await;
    let (_, number) =
        common::create_issue(&base, &owner, "life_rollback", "rollback", "undo").await;
    let repo = format!("{base}/api/v1/repos/life_rollback/rollback");
    let url = format!("{repo}/issues/{number}/lifecycle");
    let collaborators = format!("{repo}/collaborators");
    assert_eq!(
        client
            .post(&collaborators)
            .bearer_auth(&owner)
            .json(&json!({"user_id":admin_id,"permission":"admin"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    let current = body(
        client.get(&url).bearer_auth(&admin).send().await.unwrap(),
        StatusCode::OK,
    )
    .await;
    db.execute_unprepared("CREATE TRIGGER reject_issue_audit BEFORE INSERT ON audit_logs WHEN NEW.action = 'issue.delete' BEGIN SELECT RAISE(ABORT, 'injected audit failure'); END")
        .await.unwrap();
    assert_eq!(
        client
            .put(&url)
            .bearer_auth(&admin)
            .json(&transition(&current, true))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        body(
            client.get(&url).bearer_auth(&owner).send().await.unwrap(),
            StatusCode::OK
        )
        .await,
        current
    );
    db.execute_unprepared("DROP TRIGGER reject_issue_audit")
        .await
        .unwrap();
    let tombstone = body(
        client
            .put(&url)
            .bearer_auth(&admin)
            .json(&transition(&current, true))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let revoke = client
        .delete(format!("{collaborators}/{admin_id}"))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        client
            .put(&url)
            .bearer_auth(&admin)
            .json(&transition(&tombstone, false))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        body(
            client.get(&url).bearer_auth(&owner).send().await.unwrap(),
            StatusCode::OK
        )
        .await,
        tombstone
    );
}
