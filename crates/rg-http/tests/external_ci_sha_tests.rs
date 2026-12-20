//! The external CI webhook must store a commit status that can be read back.
//!
//! Statuses are looked up by exact SHA, so an abbreviated id (which every Git
//! client accepts) was stored and then invisible to every view. The webhook now
//! resolves the id to a full commit of the repository, refuses one it does not
//! have, and normalises the case.

mod common;

use common::{register_full, spawn_test_app_with_db};

async fn head_sha(base: &str, token: &str, repo: &str) -> String {
    let resp = reqwest::Client::new()
        .get(format!("{base}/api/v1/repos/extci_sha/{repo}/log?limit=1"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let first = body["commits"]
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or_else(|| panic!("no commits in {repo}: {body}"));
    first["sha"]
        .as_str()
        .or_else(|| first["id"].as_str())
        .expect("a commit sha")
        .to_string()
}

async fn post_status(
    base: &str,
    token: &str,
    repo: &str,
    body: serde_json::Value,
) -> (u16, String) {
    let resp = reqwest::Client::new()
        .post(format!(
            "{base}/api/v1/repos/extci_sha/{repo}/webhooks/external/ci"
        ))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.text().await.unwrap_or_default())
}

async fn setup() -> (String, String, String) {
    let (base, _db) = spawn_test_app_with_db().await;
    let (token, _id) = register_full(&base, "extci_sha", "extci_sha@example.com").await;

    // `auto_init` gives the repository one commit, which is what a commit status
    // needs a target for.
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "name": "status-repo", "auto_init": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "create the repository");

    let sha = head_sha(&base, &token, "status-repo").await;
    (base, token, sha)
}

/// A full id is stored as-is and readable back through the commit view.
#[tokio::test]
async fn a_full_id_is_stored_and_read_back() {
    let (base, token, sha) = setup().await;

    let (status, text) = post_status(
        &base,
        &token,
        "status-repo",
        serde_json::json!({ "sha": sha, "context": "ci/build", "state": "success" }),
    )
    .await;
    assert_eq!(status, 200, "{text}");

    let resp = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/repos/extci_sha/status-repo/commits/{sha}/statuses"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let statuses = body.as_array().expect("a list of statuses");
    assert_eq!(statuses.len(), 1, "the status is readable: {body}");
    assert_eq!(statuses[0]["context"], "ci/build");
}

/// An abbreviation is resolved to the full id, so the status is still readable
/// by the full id.
#[tokio::test]
async fn an_abbreviated_id_is_resolved_to_the_full_one() {
    let (base, token, sha) = setup().await;
    let short = &sha[..12];

    let (status, text) = post_status(
        &base,
        &token,
        "status-repo",
        serde_json::json!({ "sha": short, "context": "ci/short", "state": "failure" }),
    )
    .await;
    assert_eq!(status, 200, "{text}");

    let resp = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/repos/extci_sha/status-repo/commits/{sha}/statuses"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    let statuses = body.as_array().expect("a list of statuses");
    assert_eq!(
        statuses.len(),
        1,
        "an abbreviated id must be stored under the full one: {body}"
    );
    assert_eq!(statuses[0]["sha"], sha.as_str());
}

/// Upper case is the same id; storing it verbatim would make it unreachable by
/// the lower-case lookups.
#[tokio::test]
async fn an_upper_case_id_is_normalised() {
    let (base, token, sha) = setup().await;
    let upper = sha.to_ascii_uppercase();

    let (status, text) = post_status(
        &base,
        &token,
        "status-repo",
        serde_json::json!({ "sha": upper, "context": "ci/upper", "state": "success" }),
    )
    .await;
    assert_eq!(status, 200, "{text}");

    let resp = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/repos/extci_sha/status-repo/commits/{sha}/statuses"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body.as_array().map(Vec::len), Some(1), "readable: {body}");
}

/// A commit the repository does not have is refused, not stored.
#[tokio::test]
async fn an_unknown_commit_is_refused() {
    let (base, token, _sha) = setup().await;

    let (status, text) = post_status(
        &base,
        &token,
        "status-repo",
        serde_json::json!({
            "sha": "0000000000000000000000000000000000000000",
            "context": "ci/ghost",
            "state": "success"
        }),
    )
    .await;
    assert_eq!(status, 400, "an unknown commit is a client error: {text}");
}

/// Malformed ids are refused before anything is written.
#[tokio::test]
async fn a_non_hex_id_is_refused() {
    let (base, token, _sha) = setup().await;

    for bad in ["", "zzzz", "not-a-sha"] {
        let (status, text) = post_status(
            &base,
            &token,
            "status-repo",
            serde_json::json!({ "sha": bad, "context": "ci/bad", "state": "success" }),
        )
        .await;
        assert_eq!(status, 400, "{bad:?} must be refused: {text}");
    }
}
