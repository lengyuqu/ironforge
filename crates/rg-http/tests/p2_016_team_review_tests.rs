//! Run on SQLite or an isolated PostgreSQL/MySQL database via IRONFORGE_TEST_DATABASE_URL.

mod common;

use chrono::Utc;
use reqwest::{Client, RequestBuilder, StatusCode};
use rg_db::entities::{pull_request, repository, team};
use rg_db::ops::{notification_ops, org_ops, pr_event_ops, repo_ops};
use sea_orm::{ActiveModelTrait, Set};
use serde_json::{json, Value};

async fn response(request: RequestBuilder, expected: StatusCode) -> Value {
    let result = request.send().await.unwrap();
    let status = result.status();
    let text = result.text().await.unwrap();
    assert_eq!(status, expected, "{text}");
    if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_requests_are_stable_private_and_serialized() {
    let (base, db) = common::spawn_test_app_on_env_db().await;
    common::register_bootstrap_admin(&base).await;
    let (owner_token, owner) =
        common::register_full(&base, "team-owner", "owner@example.invalid").await;
    let (author_token, author) =
        common::register_full(&base, "team-author", "author@example.invalid").await;
    let (_, reviewer) =
        common::register_full(&base, "team-reviewer", "reviewer@example.invalid").await;
    let (_, direct) = common::register_full(&base, "team-direct", "direct@example.invalid").await;
    let (outsider_token, outsider) =
        common::register_full(&base, "team-outsider", "outside@example.invalid").await;
    let org = org_ops::create_org(&db, "team-org", None, None, owner, "private")
        .await
        .unwrap();
    let other_org = org_ops::create_org(&db, "other-team-org", None, None, outsider, "private")
        .await
        .unwrap();
    let team = org_ops::create_team(&db, org.id, "Backend", None, "read")
        .await
        .unwrap();
    let overlapping = org_ops::create_team(&db, org.id, "shared", None, "read")
        .await
        .unwrap();
    org_ops::create_team(&db, other_org.id, "Backend", None, "read")
        .await
        .unwrap();
    for person in [author, reviewer, direct] {
        org_ops::add_org_member(&db, org.id, person, "member")
            .await
            .unwrap();
        org_ops::add_team_member(&db, team.id, person, "member")
            .await
            .unwrap();
        org_ops::add_team_member(&db, overlapping.id, person, "member")
            .await
            .unwrap();
    }
    let now = Utc::now();
    let repo_model = |name: &str| repository::ActiveModel {
        owner_id: Set(owner),
        org_id: Set(Some(org.id)),
        name: Set(name.into()),
        default_branch: Set("main".into()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    let repo = repo_ops::create(&db, repo_model("repo")).await.unwrap();
    let other_repo = repo_ops::create(&db, repo_model("other")).await.unwrap();
    let pr = pull_request::ActiveModel {
        repo_id: Set(repo.id),
        number: Set(1),
        title: Set("Review me".into()),
        state: Set("open".into()),
        author_id: Set(author),
        head_branch: Set("feature".into()),
        base_branch: Set("main".into()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();

    let client = Client::new();
    let pull = format!("{base}/api/v1/repos/{}/repo/pulls/1", org.name);
    let team_request = |token: &str, org: &str, team: &str| {
        client
            .post(format!("{pull}/team-reviewers"))
            .bearer_auth(token)
            .json(&json!({"organization": org, "team": team}))
    };
    let list = |token: &str, include_teams: bool| {
        client
            .get(format!("{pull}/reviewers?include_teams={include_teams}"))
            .bearer_auth(token)
    };
    response(
        client
            .post(format!("{pull}/reviewers"))
            .bearer_auth(&owner_token)
            .json(&json!({"username": "team-direct"})),
        StatusCode::CREATED,
    )
    .await;
    response(
        team_request(&outsider_token, &org.name, "Backend"),
        StatusCode::FORBIDDEN,
    )
    .await;
    response(
        team_request(&owner_token, &other_org.name, "Backend"),
        StatusCode::NOT_FOUND,
    )
    .await;

    rg_core::pull_request::discussion::set_discussion_locked(&db, repo.id, pr.id, owner, true)
        .await
        .unwrap();
    let locked = response(
        team_request(&author_token, &org.name, "Backend"),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(locked["error"]["code"], "DISCUSSION_LOCKED");
    let (one, two) = tokio::join!(
        team_request(&owner_token, &org.name, "backend").send(),
        team_request(&owner_token, &org.name, "Backend").send()
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    let mut statuses = [one.status(), two.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    let first: Value = one.json().await.unwrap();
    let second: Value = two.json().await.unwrap();
    assert_eq!(first, second);
    assert_eq!(first["handle"], "team-org/Backend");
    assert_eq!(first["eligible_member_count"], 2);
    let legacy = response(list(&owner_token, false), StatusCode::OK).await;
    assert_eq!(legacy.as_array().unwrap().len(), 1);
    assert_eq!(legacy[0]["username"], "team-direct");
    assert_eq!(
        response(list(&outsider_token, true), StatusCode::OK).await,
        legacy
    );

    let keyed_request = || {
        team_request(&owner_token, &org.name, "shared")
            .header("Idempotency-Key", "team-review-request")
    };
    let keyed = response(keyed_request(), StatusCode::CREATED).await;
    assert_eq!(response(keyed_request(), StatusCode::CREATED).await, keyed);
    assert_eq!(
        notification_ops::list_notifications(&db, reviewer, false)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(notification_ops::list_notifications(&db, direct, false)
        .await
        .unwrap()
        .is_empty());
    assert!(notification_ops::list_notifications(&db, author, false)
        .await
        .unwrap()
        .is_empty());
    let rows = response(list(&owner_token, true), StatusCode::OK).await;
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert_eq!(rows[0], legacy[0]);

    org_ops::remove_team_member(&db, team.id, reviewer)
        .await
        .unwrap();
    let mut renamed: team::ActiveModel = team.clone().into();
    renamed.name = Set("renamed".into());
    renamed.update(&db).await.unwrap();
    let rows = response(list(&owner_token, true), StatusCode::OK).await;
    let renamed = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["team_id"] == team.id)
        .unwrap();
    assert_eq!(renamed["handle"], "team-org/renamed");
    assert_eq!(renamed["eligible_member_count"], 1);
    response(
        team_request(&owner_token, &org.name, "Backend"),
        StatusCode::NOT_FOUND,
    )
    .await;
    org_ops::set_team_repositories(&db, team.id, &[other_repo.id])
        .await
        .unwrap();
    let rows = response(list(&owner_token, true), StatusCode::OK).await;
    let unassigned = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["team_id"] == team.id)
        .unwrap();
    assert_eq!(unassigned["eligible_member_count"], 0);

    let remove = || {
        client
            .delete(format!("{pull}/team-reviewers/{}/renamed", org.name))
            .bearer_auth(&owner_token)
    };
    let ((), ()) = tokio::join!(
        async {
            response(remove(), StatusCode::NO_CONTENT).await;
        },
        async {
            response(remove(), StatusCode::NO_CONTENT).await;
        }
    );
    response(
        team_request(&owner_token, &org.name, "renamed"),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let events = pr_event_ops::list_by_pr(&db, pr.id).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "review_team_requested")
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "review_team_removed")
            .count(),
        1
    );
    let timeline = response(
        client
            .get(format!("{pull}/timeline"))
            .bearer_auth(&outsider_token),
        StatusCode::OK,
    )
    .await;
    assert!(!timeline
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["kind"].as_str().unwrap().starts_with("review_team_")));

    let mut archive: repository::ActiveModel = repo.into();
    archive.archived = Set(true);
    archive.update(&db).await.unwrap();
    response(
        team_request(&owner_token, &org.name, "shared"),
        StatusCode::FORBIDDEN,
    )
    .await;
    org_ops::delete_team(&db, overlapping.id).await.unwrap();
    assert_eq!(
        response(list(&owner_token, true), StatusCode::OK).await,
        legacy
    );
}

#[test]
fn openapi_describes_team_methods_and_the_opt_in_list() {
    let spec: Value = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    let root = "/repos/{owner}/{name}/pulls/{number}";
    let post = &spec["paths"][format!("{root}/team-reviewers")]["post"];
    assert!(post["requestBody"]["content"]["application/json"]["schema"]["$ref"].is_string());
    assert!(post["responses"]["201"]["content"]["application/json"]["schema"]["$ref"].is_string());
    let delete =
        &spec["paths"][format!("{root}/team-reviewers/{{organization}}/{{team}}")]["delete"];
    assert!(delete["responses"]["204"].is_object());
    assert!(
        spec["paths"][format!("{root}/reviewers")]["get"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|parameter| parameter["name"] == "include_teams")
    );
}
