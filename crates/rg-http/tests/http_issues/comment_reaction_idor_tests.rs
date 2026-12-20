//! Regression test for the cross-repository IDOR of issue #78: the comment
//! reaction routes addressed a comment by id alone, so naming any public
//! repository in the path authorized reading and writing the reactions of a
//! private repository's comments.

use crate::common;
use common::{create_issue, create_repo, register_full, spawn_test_app_with_db};

#[tokio::test]
async fn a_comment_of_another_repository_is_not_found() {
    let (base, _db) = spawn_test_app_with_db().await;
    let (owner_token, _owner_id) =
        register_full(&base, "idor_owner", "idor_owner@example.com").await;
    let (stranger_token, _stranger_id) =
        register_full(&base, "idor_other", "idor_other@example.com").await;
    let client = reqwest::Client::new();

    // The comment lives in a private repository.
    let resp = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "name": "idor-private", "is_private": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let (_issue_id, number) =
        create_issue(&base, &owner_token, "idor_owner", "idor-private", "secret").await;
    let comment = client
        .post(format!(
            "{base}/api/v1/repos/idor_owner/idor-private/issues/{number}/comments"
        ))
        .bearer_auth(&owner_token)
        .json(&serde_json::json!({ "body": "internal" }))
        .send()
        .await
        .unwrap();
    assert_eq!(comment.status(), 201);
    let comment_id = comment.json::<serde_json::Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    // A public repository the stranger may read, used as the path.
    let _public_id = create_repo(&base, &stranger_token, "idor-public").await;
    let url = format!(
        "{base}/api/v1/repos/idor_other/idor-public/issues/comments/{comment_id}/reactions"
    );

    // Reading the private comment's reactions through the public repository.
    let resp = client
        .get(&url)
        .bearer_auth(&stranger_token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        404,
        "a comment of another repository must not be readable"
    );

    // Reacting to it.
    let resp = client
        .post(&url)
        .bearer_auth(&stranger_token)
        .json(&serde_json::json!({ "content": "+1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        404,
        "a comment of another repository must not be reactable"
    );

    // Removing a reaction through the same path.
    let resp = client
        .delete(&url)
        .bearer_auth(&stranger_token)
        .json(&serde_json::json!({ "content": "+1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        404,
        "a comment of another repository must not be reachable"
    );
}
