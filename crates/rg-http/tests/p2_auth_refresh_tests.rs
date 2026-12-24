//! P2 group C security boundary tests for credential self-introspection and
//! the read-only organization access diagnostic.

mod common;

use common::{register_user, spawn_test_app};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

const PW: &str = "Qz7$wRtm";

async fn register_full(base: &str, username: &str) -> (String, i64) {
    let token = register_user(base, username, &format!("{username}@example.com"), PW).await;
    let me: Value = Client::new()
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (token, me["id"].as_i64().unwrap())
}

async fn token(base: &str, jwt: &str, body: Value) -> String {
    let resp = Client::new()
        .post(format!("{base}/api/v1/users/tokens"))
        .bearer_auth(jwt)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body: Value = resp.json().await.unwrap();
    body["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn credential_metadata_describes_only_the_presented_credential() {
    let base = spawn_test_app().await;
    let (jwt, _) = register_full(&base, "credmeta").await;
    let client = Client::new();

    // A login session reports its own kind and no token metadata.
    let session: Value = client
        .get(format!("{base}/api/v1/users/me/credential"))
        .bearer_auth(&jwt)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["kind"], "session");
    assert_eq!(session["username"], "credmeta");
    assert!(session["token"].is_null());

    // A normal PAT reports scopes, no repo limit and its expiry.
    let pat = token(
        &base,
        &jwt,
        json!({"name": "full", "scopes": "repo,user", "expires_at": "2099-01-01T00:00:00Z"}),
    )
    .await;
    let info: Value = client
        .get(format!("{base}/api/v1/users/me/credential"))
        .bearer_auth(&pat)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["kind"], "personal_access_token");
    assert_eq!(info["state"], "active");
    assert_eq!(info["username"], "credmeta");
    assert_eq!(info["token"]["scopes"], json!(["repo", "user"]));
    assert!(info["token"]["repos"].is_null());
    assert_eq!(info["token"]["expires_at"], "2099-01-01T00:00:00Z");
    assert!(!info.to_string().contains(&pat), "raw token leaked");

    // A repository-scoped token cannot read /users/me, yet can read its own
    // metadata, and that metadata reports the repository restriction.
    let restricted = token(
        &base,
        &jwt,
        json!({"name": "scoped", "scopes": "repo:read", "repos": ["credmeta/demo"]}),
    )
    .await;
    let denied = client
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let info: Value = client
        .get(format!("{base}/api/v1/users/me/credential"))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["token"]["scopes"], json!(["repo:read"]));
    assert_eq!(info["token"]["repos"], json!(["credmeta/demo"]));
    // The restricted token still cannot reach any other account API.
    let tokens = client
        .get(format!("{base}/api/v1/users/tokens"))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap();
    assert_eq!(tokens.status(), StatusCode::FORBIDDEN);

    // An expired token is reported as expired instead of a vague 401.
    let expired = token(
        &base,
        &jwt,
        json!({"name": "old", "scopes": "repo", "expires_at": "2000-01-01T00:00:00Z"}),
    )
    .await;
    let info: Value = client
        .get(format!("{base}/api/v1/users/me/credential"))
        .bearer_auth(&expired)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["state"], "expired");
    assert_eq!(info["token"]["scopes"], json!(["repo"]));
    // It still cannot use any normal route.
    let denied = client
        .get(format!("{base}/api/v1/users/me"))
        .bearer_auth(&expired)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    let unknown = client
        .get(format!("{base}/api/v1/users/me/credential"))
        .bearer_auth("ifp_0000000000000000000000000000000000000000000000000000000000000000")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn org_access_separates_request_membership_and_repository_access() {
    let base = spawn_test_app().await;
    let client = Client::new();
    let (owner_jwt, owner_id) = register_full(&base, "orgaccess-owner").await;
    let (outsider_jwt, outsider_id) = register_full(&base, "orgaccess-outsider").await;
    assert_ne!(owner_id, outsider_id);

    // Private organization with one private repository.
    let created = client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner_jwt)
        .json(&json!({"name": "p2authorg", "visibility": "private"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let repo = client
        .post(format!("{base}/api/v1/repos"))
        .bearer_auth(&owner_jwt)
        .json(&json!({"name": "secret", "is_private": true, "org": "p2authorg"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        repo.status(),
        StatusCode::CREATED,
        "{:?}",
        repo.text().await
    );

    // Owner: owner membership, org admin, private repo visible with write.
    let access: Value = client
        .get(format!("{base}/api/v1/orgs/p2authorg/access"))
        .bearer_auth(&owner_jwt)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(access["organization"]["name"], "p2authorg");
    assert_eq!(access["request"]["authorized"], true);
    assert_eq!(access["request"]["credential"], "session");
    assert!(access["request"]["scopes"].is_null());
    assert_eq!(access["membership"]["is_member"], true);
    assert_eq!(access["membership"]["role"], "owner");
    assert_eq!(access["access"]["can_admin_org"], true);
    let repos = access["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["full_name"], "p2authorg/secret");
    assert_eq!(repos[0]["can_read"], true);
    assert_eq!(repos[0]["can_write"], true);
    assert_eq!(repos[0]["can_admin"], true);

    // A non-member cannot even learn that the private org exists (same 404).
    let hidden = client
        .get(format!("{base}/api/v1/orgs/p2authorg/access"))
        .bearer_auth(&outsider_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    let missing = client
        .get(format!("{base}/api/v1/orgs/no-such-org-p2/access"))
        .bearer_auth(&outsider_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // A repo-restricted token is refused by the PAT scope/allow-list layer
    // before the handler; the response is 403, not a leaky 200.
    let restricted = token(
        &base,
        &owner_jwt,
        json!({"name": "only-one", "scopes": "repo:read", "repos": ["p2authorg/secret"]}),
    )
    .await;
    let denied = client
        .get(format!("{base}/api/v1/orgs/p2authorg/access"))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    // It can still see its own metadata (for the CLI to explain the refusal).
    let meta: Value = client
        .get(format!("{base}/api/v1/users/me/credential"))
        .bearer_auth(&restricted)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(meta["token"]["repos"], json!(["p2authorg/secret"]));

    // A user-only token lacks repo:read for the organization route.
    let user_only = token(
        &base,
        &owner_jwt,
        json!({"name": "user-only-p2", "scopes": "user"}),
    )
    .await;
    let denied = client
        .get(format!("{base}/api/v1/orgs/p2authorg/access"))
        .bearer_auth(&user_only)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // Add the outsider as a plain member: membership appears, repository
    // visibility follows the member's read model, and nothing org-wide is
    // inferred from membership.
    let added = client
        .post(format!("{base}/api/v1/orgs/p2authorg/members"))
        .bearer_auth(&owner_jwt)
        .json(&json!({"user_id": outsider_id, "role": "member"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        added.status(),
        StatusCode::CREATED,
        "{:?}",
        added.text().await
    );
    let access: Value = client
        .get(format!("{base}/api/v1/orgs/p2authorg/access"))
        .bearer_auth(&outsider_jwt)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(access["membership"]["is_member"], true);
    assert_eq!(access["membership"]["role"], "member");
    assert_eq!(access["access"]["can_admin_org"], false);
    let repos = access["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["can_read"], true);
    assert!(
        !repos[0]["can_write"].as_bool().unwrap(),
        "a plain member must not automatically receive repository write"
    );

    // Removing the member makes the private org invisible again.
    let removed = client
        .delete(format!(
            "{base}/api/v1/orgs/p2authorg/members/{outsider_id}"
        ))
        .bearer_auth(&owner_jwt)
        .send()
        .await
        .unwrap();
    assert!(removed.status().is_success(), "{}", removed.status());
    let after = client
        .get(format!("{base}/api/v1/orgs/p2authorg/access"))
        .bearer_auth(&outsider_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn public_org_hides_private_repositories_from_non_members() {
    let base = spawn_test_app().await;
    let client = Client::new();
    let (owner_jwt, _) = register_full(&base, "puborg-owner").await;
    let (outsider_jwt, _) = register_full(&base, "puborg-outsider").await;
    let created = client
        .post(format!("{base}/api/v1/orgs"))
        .bearer_auth(&owner_jwt)
        .json(&json!({"name": "p2puborg", "visibility": "public"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    for (name, private) in [("open", false), ("closed", true)] {
        let resp = client
            .post(format!("{base}/api/v1/repos"))
            .bearer_auth(&owner_jwt)
            .json(&json!({"name": name, "is_private": private, "org": "p2puborg"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }
    let access: Value = client
        .get(format!("{base}/api/v1/orgs/p2puborg/access"))
        .bearer_auth(&outsider_jwt)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(access["membership"]["is_member"], false);
    assert!(access["membership"]["role"].is_null());
    assert_eq!(access["access"]["can_admin_org"], false);
    let repos = access["repositories"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["name"], "open");
    assert_eq!(repos[0]["can_write"], false);
    assert!(
        !access.to_string().contains("closed"),
        "private repo leaked"
    );
}

#[test]
fn openapi_documents_the_credential_and_org_access_routes() {
    let spec = rg_http::openapi::openapi_spec();
    assert!(
        spec.contains("\"/users/me/credential\""),
        "credential route missing from OpenAPI"
    );
    assert!(
        spec.contains("\"/orgs/{name}/access\""),
        "org access route missing from OpenAPI"
    );
    assert!(spec.contains("CredentialInfo"));
    assert!(spec.contains("OrgAccessResponse"));
}
