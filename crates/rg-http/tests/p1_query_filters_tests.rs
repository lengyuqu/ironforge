//! Run against SQLite by default or an isolated database in IRONFORGE_TEST_DATABASE_URL.

mod common;

use common::{register_full, spawn_test_app_on_env_db};
use reqwest::{Method, StatusCode};
use rg_db::entities::{issue, repository};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

struct Session {
    base: String,
    token: String,
    client: reqwest::Client,
}

impl Session {
    async fn request(&self, method: Method, path: &str, data: Value, status: StatusCode) -> Value {
        let mut request = self
            .client
            .request(method, format!("{}/api/v1/{path}", self.base))
            .bearer_auth(&self.token);
        if !data.is_null() {
            request = request.json(&data);
        }
        let response = request.send().await.unwrap();
        let actual = response.status();
        let body = response.text().await.unwrap();
        assert_eq!(actual, status, "{path}: {body}");
        serde_json::from_str(&body).unwrap_or(Value::Null)
    }

    async fn search(&self, query: &str) -> Value {
        self.request(
            Method::GET,
            &format!("search?{query}"),
            Value::Null,
            StatusCode::OK,
        )
        .await
    }
}

fn last_second(db: &sea_orm::DatabaseConnection) -> chrono::DateTime<chrono::Utc> {
    let timestamp = if db.get_database_backend() == sea_orm::DatabaseBackend::MySql {
        // The existing MySQL columns store whole seconds and round up
        // fractional values at the end of a day.
        "2026-12-26T23:59:59Z"
    } else {
        "2026-12-26T23:59:59.500Z"
    };
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .unwrap()
        .to_utc()
}

#[tokio::test]
async fn authorized_advanced_filters_use_current_links_and_exact_filtered_counts() {
    let (base, db) = spawn_test_app_on_env_db().await;
    let tag = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let owner = format!("filters{tag}");
    let viewer = format!("viewer{tag}");
    let (owner_token, _) = register_full(&base, &owner, &format!("{owner}@example.invalid")).await;
    let (viewer_token, viewer_id) =
        register_full(&base, &viewer, &format!("{viewer}@example.invalid")).await;
    let alice = Session {
        base: base.clone(),
        token: owner_token,
        client: reqwest::Client::new(),
    };
    let bob = Session {
        base,
        token: viewer_token,
        client: reqwest::Client::new(),
    };
    let project = alice
        .request(
            Method::POST,
            "projects",
            json!({"name":"Planning"}),
            StatusCode::CREATED,
        )
        .await;
    let project_id = project["id"].as_i64().unwrap();
    let mut repositories = Vec::new();
    for name in ["private-a", "private-b"] {
        let repo = alice
            .request(
                Method::POST,
                "repos",
                json!({
                    "name":name, "is_private":true
                }),
                StatusCode::CREATED,
            )
            .await;
        let repo_id = repo["id"].as_i64().unwrap();
        let full_name = format!("{owner}/{name}");
        let path = format!("repos/{full_name}");
        alice
            .request(
                Method::POST,
                &format!("{path}/collaborators"),
                json!({"username":viewer,"permission":"write"}),
                StatusCode::CREATED,
            )
            .await;
        let item = alice
            .request(
                Method::POST,
                &format!("{path}/issues"),
                json!({
                    "title":"Readme title", "body":"baroque 文本", "assignees":[owner],
                }),
                StatusCode::CREATED,
            )
            .await;
        let issue_id = item["id"].as_i64().unwrap();
        alice
            .request(
                Method::POST,
                &format!("projects/{project_id}/items"),
                json!({
                    "repo":full_name, "type":"issue", "number":1,
                }),
                StatusCode::CREATED,
            )
            .await;
        bob.request(
            Method::POST,
            &format!("{path}/issues/1/comments"),
            json!({
                "body":"Unicode キーワード with 100% literal CAFÉ"
            }),
            StatusCode::CREATED,
        )
        .await;
        alice
            .request(
                Method::POST,
                &format!("{path}/issues/1/lock"),
                Value::Null,
                StatusCode::OK,
            )
            .await;
        let instant = last_second(&db);
        issue::Entity::update_many()
            .col_expr(issue::Column::State, Expr::val("closed"))
            .col_expr(issue::Column::ClosedAt, Expr::val(instant))
            .filter(issue::Column::Id.eq(issue_id))
            .exec(&db)
            .await
            .unwrap();
        repository::Entity::update_many()
            .col_expr(repository::Column::License, Expr::val("MIT"))
            .col_expr(repository::Column::ForksCount, Expr::val(3_i64))
            .col_expr(repository::Column::Topics, Expr::val(",tools,,,rust,,"))
            .filter(repository::Column::Id.eq(repo_id))
            .exec(&db)
            .await
            .unwrap();
        repositories.push(path);
    }

    assert_eq!(
        alice
            .search(&format!(
                "type=issues&owner={owner}&match=comments&q=CAF%C3%89"
            ))
            .await["total"],
        2
    );
    let qualifier = format!(
        "type=issues&project={project_id}&locked=true&commenter={viewer}&comments=1&closed=2026-12-26&match=comments&q=100%25+literal&per_page=1"
    );
    let first = alice.search(&format!("{qualifier}&page=1")).await;
    let second = alice.search(&format!("{qualifier}&page=2")).await;
    for page in [&first, &second] {
        assert_eq!(page["total"], 2);
        assert_eq!(page["results"].as_array().unwrap().len(), 1);
        assert!(page["applied_filters"]
            .as_array()
            .unwrap()
            .contains(&json!("project")));
    }
    assert_ne!(first["results"][0]["id"], second["results"][0]["id"]);
    assert_eq!(
        alice
            .search(&format!("type=issues&owner={owner}&commenter={owner}"))
            .await["total"],
        0
    );
    assert_eq!(
        alice
            .search(&format!("type=issues&owner={owner}&closed=%3E2026-12-26"))
            .await["total"],
        0
    );
    assert_eq!(alice.search(&format!("type=issues&owner={owner}&match=comments&q=%E3%82%AD%E3%83%BC%E3%83%AF%E3%83%BC%E3%83%89")).await["total"], 2);
    assert_eq!(
        alice
            .search(&format!(
                "type=repos&owner={owner}&license=mit&forks=%3E%3D3&topics=2"
            ))
            .await["total"],
        2
    );
    assert_eq!(
        alice
            .search(&format!("type=repos&owner={owner}&license=mit&topics=3"))
            .await["total"],
        0
    );
    assert_eq!(
        bob.search(&format!("type=issues&project={project_id}"))
            .await["total"],
        0
    );
    assert_eq!(
        bob.search(&format!("type=issues&owner={owner}&no_project=true"))
            .await["total"],
        2
    );
    for path in &repositories {
        alice
            .request(
                Method::POST,
                &format!("{path}/issues"),
                json!({
                    "title":"Assigned open item", "assignees":[owner],
                }),
                StatusCode::CREATED,
            )
            .await;
    }
    let restricted = alice
        .request(
            Method::POST,
            "users/tokens",
            json!({
                "name":"scoped", "scopes":"repo:read", "repos":[format!("{owner}/private-a")],
            }),
            StatusCode::CREATED,
        )
        .await;
    let limited = Session {
        base: alice.base.clone(),
        token: restricted["token"].as_str().unwrap().to_string(),
        client: reqwest::Client::new(),
    };
    limited
        .request(
            Method::GET,
            "search?type=issues&no_project=true",
            Value::Null,
            StatusCode::FORBIDDEN,
        )
        .await;
    let status = alice
        .request(
            Method::GET,
            &format!(
        "users/me/work-items?section=assigned_issues&exclude={owner}%2Fprivate-a&per_page=1"
    ),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(status["applied_filters"], json!(["exclude"]));
    assert_eq!(status["pagination"]["total"], 1);
    assert_eq!(status["data"][0]["repo"], "private-b");
    alice
        .request(
            Method::DELETE,
            &format!("{}/collaborators/{viewer_id}", repositories[1]),
            Value::Null,
            StatusCode::NO_CONTENT,
        )
        .await;
    let after = bob
        .search(&format!("type=issues&owner={owner}&no_project=true"))
        .await;
    assert_eq!(after["total"], 2);
    assert_eq!(after["results"][0]["repo_name"], "private-a");
}

#[tokio::test]
async fn pull_comments_locks_and_close_dates_use_their_own_stored_facts() {
    use rg_db::entities::{pr_review, pull_discussion_lock, pull_request};
    use sea_orm::{ActiveModelTrait, Set};

    let (base, db) = spawn_test_app_on_env_db().await;
    let name = format!("prfilt{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    let (token, id) = register_full(&base, &name, &format!("{name}@example.invalid")).await;
    let actor = Session {
        base,
        token,
        client: reqwest::Client::new(),
    };
    let repo = actor
        .request(
            Method::POST,
            "repos",
            json!({"name":"code","is_private":true}),
            StatusCode::CREATED,
        )
        .await;
    let repo_id = repo["id"].as_i64().unwrap();
    let closed = last_second(&db);
    let mut ids = Vec::new();
    for number in 1..=2 {
        let row = pull_request::ActiveModel {
            repo_id: Set(repo_id),
            number: Set(number),
            title: Set(format!("Title {number}")),
            state: Set("closed".into()),
            is_draft: Set(false),
            auto_merge_enabled: Set(false),
            author_id: Set(id),
            head_branch: Set(format!("feature-{number}")),
            base_branch: Set("main".into()),
            created_at: Set(closed),
            updated_at: Set(closed),
            closed_at: Set(Some(closed)),
            merged_at: Set((number == 2).then_some(closed)),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        ids.push(row.id);
    }
    pull_discussion_lock::ActiveModel {
        pull_request_id: Set(ids[0]),
        lock_reason: Set(Some("spam".into())),
    }
    .insert(&db)
    .await
    .unwrap();
    for (action, body) in [
        ("approve", None),
        ("dismiss", Some("Dismissal note")),
        ("comment", Some("Actual review 例示")),
    ] {
        pr_review::ActiveModel {
            pr_id: Set(ids[0]),
            repo_id: Set(repo_id),
            reviewer_id: Set(id),
            action: Set(action.into()),
            body: Set(body.map(str::to_owned)),
            created_at: Set(closed),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
    }
    let page = actor.search(&format!("type=prs&owner={name}&locked=true&commenter={name}&comments=1&closed=2026-12-26&match=comments&q=Actual+review")).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["results"][0]["id"], ids[0]);
    assert_eq!(
        actor
            .search(&format!("type=prs&owner={name}&closed=2026-12-26"))
            .await["total"],
        1
    );
    assert_eq!(
        actor
            .search(&format!(
                "type=prs&owner={name}&state=merged&closed=2026-12-26"
            ))
            .await["total"],
        0
    );
    assert_eq!(
        actor
            .search(&format!("type=prs&owner={name}&locked=false&comments=0"))
            .await["total"],
        1
    );
}
