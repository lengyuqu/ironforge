use crate::common;

use common::{register_full, spawn_test_app_with_root};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};

async fn checked(request: RequestBuilder, expected: StatusCode) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    assert_eq!(status, expected, "{body}");
    body
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reference_management_preserves_git_targets_and_write_rules() {
    let (base, db, root) = spawn_test_app_with_root().await;
    let (owner, _) = register_full(&base, "ref-writer", "ref-writer@example.test").await;
    let (reader, _) = register_full(&base, "ref-reader", "ref-reader@example.test").await;
    let client = Client::new();
    let api = format!("{base}/api/v1");
    let repo = format!("{api}/repos/ref-writer/work");
    let stored = checked(
        client
            .post(format!("{api}/repos"))
            .bearer_auth(&owner)
            .json(&json!({"name":"work","auto_init":true})),
        StatusCode::CREATED,
    )
    .await;
    let repo_id = stored["id"].as_i64().unwrap();
    let path = root.join("ref-writer/work.git");
    let read_ref = |reference| rg_git::ops::try_rev_parse(&path, reference).unwrap();
    let base_commit = read_ref("refs/heads/main").unwrap();

    // A Git-created annotated tag is a source commit for a branch, but its
    // deletion preflight must retain the tag object rather than the peeled ID.
    let gateway = rg_git::cli_gateway::global_gateway().as_ref().unwrap();
    for args in [
        vec![
            "-c",
            "user.name=Ref test",
            "-c",
            "user.email=ref@example.test",
            "tag",
            "-a",
            "-m",
            "Annotated",
            "release/annotated",
            "main",
        ],
        vec!["pack-refs", "--all"],
    ] {
        gateway
            .run(&args, Some(&path))
            .unwrap()
            .ensure_success()
            .unwrap();
    }
    let post = |route: &str, body: Value| {
        client
            .post(format!("{repo}{route}"))
            .bearer_auth(&owner)
            .json(&body)
    };
    let new_branch = "/refs/branches";
    let rename = "/refs/branches/rename";
    let new_tag = "/refs/tags";
    let delete_tag = "/refs/tags/delete";
    let topic = json!({"name":"topic/old","source":"refs/tags/release/annotated"});
    checked(
        client
            .post(format!("{repo}{new_branch}"))
            .bearer_auth(&reader)
            .json(&topic),
        StatusCode::FORBIDDEN,
    )
    .await;
    let created = checked(post(new_branch, topic.clone()), StatusCode::CREATED).await;
    assert_eq!(created["sha"], base_commit);
    checked(post(new_branch, topic), StatusCode::CONFLICT).await;
    checked(
        post(
            new_branch,
            json!({"name":"topic","source":"refs/heads/main"}),
        ),
        StatusCode::CONFLICT,
    )
    .await;
    checked(
        post(
            new_branch,
            json!({"name":"topic/.invalid","source":"refs/heads/main"}),
        ),
        StatusCode::BAD_REQUEST,
    )
    .await;
    checked(
        post(
            new_branch,
            json!({"name":"missing","source":"refs/heads/missing"}),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;

    let move_branch = json!({"name":"topic/old","new_name":"topic/new","dry_run":true});
    let preview = checked(post(rename, move_branch.clone()), StatusCode::OK).await;
    assert_eq!(preview["sha"], base_commit);
    assert!(read_ref("refs/heads/topic/new").is_none());
    let newer = checked(
        post(
            "/contents/advanced.md",
            json!({"branch":"topic/old","message":"Advance tip","content":"test"}),
        ),
        StatusCode::OK,
    )
    .await;
    let stale = checked(
        post(
            rename,
            json!({"name":"topic/old","new_name":"topic/new","expected_sha":preview["sha"]}),
        ),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale["error"]["reason"], "REF_ADVANCED");
    assert!(read_ref("refs/heads/topic/new").is_none());
    assert_eq!(
        read_ref("refs/heads/topic/old").as_deref(),
        newer["commit_sha"].as_str()
    );

    let preview = checked(post(rename, move_branch), StatusCode::OK).await;
    gateway
        .run(&["pack-refs", "--all"], Some(&path))
        .unwrap()
        .ensure_success()
        .unwrap();
    checked(
        post(
            rename,
            json!({"name":"topic/old","new_name":"topic/new","expected_sha":preview["sha"]}),
        ),
        StatusCode::OK,
    )
    .await;
    assert!(read_ref("refs/heads/topic/old").is_none());
    assert_eq!(
        read_ref("refs/heads/topic/new").as_deref(),
        newer["commit_sha"].as_str()
    );
    let forbidden = checked(
        post(
            rename,
            json!({"name":"main","new_name":"default-renamed","dry_run":true}),
        ),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(forbidden["error"]["reason"], "DEFAULT_BRANCH");

    checked(
        post(
            "/branches/protection",
            json!({"branch_name":"policy/*","require_pr":true}),
        ),
        StatusCode::CREATED,
    )
    .await;
    checked(
        post(
            new_branch,
            json!({"name":"policy/locked","source":"refs/heads/main"}),
        ),
        StatusCode::FORBIDDEN,
    )
    .await;

    let pat = checked(
        client.post(format!("{api}/users/tokens")).bearer_auth(&owner)
            .json(&json!({"name":"limited","scopes":"repo:write","repos":["ref-writer/work"],"refs":["allowed/*"]})),
        StatusCode::CREATED,
    ).await;
    checked(
        client
            .post(format!("{repo}{new_branch}"))
            .bearer_auth(pat["token"].as_str().unwrap())
            .json(&json!({"name":"outside/branch","source":"refs/heads/main"})),
        StatusCode::FORBIDDEN,
    )
    .await;

    checked(
        post(new_tag, json!({"name":"release","source":base_commit})),
        StatusCode::CONFLICT,
    )
    .await;
    for name in ["v1", "v10"] {
        let created = checked(
            post(new_tag, json!({"name":name,"source":base_commit})),
            StatusCode::CREATED,
        )
        .await;
        assert_eq!(created["sha"], base_commit);
    }
    checked(
        post("/tags/protection", json!({"pattern":"v10"})),
        StatusCode::CREATED,
    )
    .await;
    checked(
        post(delete_tag, json!({"name":"v10","dry_run":true})),
        StatusCode::FORBIDDEN,
    )
    .await;
    checked(
        post(
            delete_tag,
            json!({"name":"v1","expected_sha":preview["sha"]}),
        ),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        read_ref("refs/tags/v1").as_deref(),
        Some(base_commit.as_str())
    );

    let annotated = read_ref("refs/tags/release/annotated").unwrap();
    let tag_preview = checked(
        post(
            delete_tag,
            json!({"name":"release/annotated","dry_run":true}),
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(tag_preview["sha"], annotated);
    assert_ne!(tag_preview["sha"], base_commit);
    checked(
        post(
            delete_tag,
            json!({"name":"release/annotated","expected_sha":annotated}),
        ),
        StatusCode::OK,
    )
    .await;
    assert!(read_ref("refs/tags/release/annotated").is_none());
    assert!(read_ref("refs/tags/v10").is_some());

    // Git and browser writes share the existing post-push publication path.
    use rg_db::entities::repo_event;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    for _ in 0..60 {
        let events = repo_event::Entity::find()
            .filter(repo_event::Column::RepoId.eq(repo_id))
            .all(&db)
            .await
            .unwrap();
        if events.iter().any(|event| event.event_type == "tag.deleted") {
            for kind in ["branch.created", "branch.deleted", "tag.created"] {
                assert!(
                    events.iter().any(|event| event.event_type == kind),
                    "missing {kind}"
                );
            }
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("reference events were not published");
}
