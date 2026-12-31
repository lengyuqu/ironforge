//! Account and organization lifecycle through the HTTP routes and database locks.
//! Set IRONFORGE_TEST_DATABASE_URL to use a disposable PostgreSQL or MySQL database.

mod common;

use std::path::PathBuf;
use std::time::Duration;

use rg_core::{agent, org, repo::service as repos};
use rg_db::entities::{organization, repository};
use rg_db::ops::{agent_draft_ops, org_ops, user_ops};
use sea_orm::{EntityTrait, TransactionTrait};
use serde_json::json;

struct Fixture {
    // Server database runs share a disposable database and its bootstrap admin.
    _guard: tokio::sync::MutexGuard<'static, ()>,
    db: rg_db::DatabaseConnection,
    root: PathBuf,
    base: String,
    client: reqwest::Client,
    admin_token: String,
    admin_id: i64,
}

impl Fixture {
    async fn new() -> Self {
        static SCENARIOS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let guard = SCENARIOS.lock().await;
        let (base, db, root) = common::spawn_test_app_on_env_db_with_root().await;
        let client = reqwest::Client::new();
        let (admin_token, admin_id) = if let Some(admin) =
            user_ops::find_by_username(&db, "bootstrap_admin")
                .await
                .unwrap()
        {
            let login = client
                .post(format!("{base}/api/v1/users/login"))
                .json(&json!({"username": admin.username, "password": "Qz7$wRtm"}))
                .send()
                .await
                .unwrap();
            assert_eq!(login.status(), 200);
            let response: serde_json::Value = login.json().await.unwrap();
            (response["token"].as_str().unwrap().to_owned(), admin.id)
        } else {
            common::register_full(&base, "bootstrap_admin", "bootstrap_admin@example.invalid").await
        };
        Self {
            _guard: guard,
            db,
            root,
            base,
            client,
            admin_token,
            admin_id,
        }
    }

    async fn user(&self, name: &str) -> (String, i64) {
        common::register_full(&self.base, name, &format!("{name}@example.invalid")).await
    }

    async fn organization(&self, owner: i64, name: &str) -> organization::Model {
        org::create_org(&self.db, name, None, None, owner, "public")
            .await
            .unwrap()
    }

    async fn repo(&self, owner: i64, name: &str, org_id: Option<i64>) -> repository::Model {
        repos::create_repo(&self.db, owner, name, None, false, &self.root, org_id)
            .await
            .unwrap()
    }

    async fn repository(&self, id: i64) -> Option<repository::Model> {
        repository::Entity::find_by_id(id)
            .one(&self.db)
            .await
            .unwrap()
    }

    async fn delete_account(&self, id: i64) -> reqwest::Response {
        self.client
            .delete(format!("{}/api/v1/admin/users/{id}", self.base))
            .bearer_auth(&self.admin_token)
            .send()
            .await
            .unwrap()
    }

    async fn remove_member(&self, organization: &str, token: &str, id: i64) -> u16 {
        self.client
            .delete(format!(
                "{}/api/v1/orgs/{organization}/members/{id}",
                self.base
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    async fn add_org_member(&self, org_id: i64, actor: i64, member: i64, role: &str) {
        org::add_org_member(&self.db, org_id, actor, member, role)
            .await
            .unwrap();
    }

    async fn assert_primary_owner(&self, org_id: i64, owner_id: i64) {
        let org = org_ops::get_org(&self.db, org_id).await.unwrap().unwrap();
        assert_eq!(org.owner_id, owner_id);
        assert_eq!(
            org_ops::find_org_member(&self.db, org_id, owner_id)
                .await
                .unwrap()
                .unwrap()
                .role,
            "owner"
        );
    }
}

#[tokio::test]
async fn account_delete_preserves_a_shared_namespace_and_historical_org_repositories() {
    let f = Fixture::new().await;
    let (_, author) = f.user("shared-account").await;
    let (_, owner) = f.user("shared-owner").await;
    let org = f.organization(owner, "shared-account").await;
    f.add_org_member(org.id, owner, author, "member").await;
    let team = org::create_team(&f.db, org.id, owner, "shared-team", None, "write")
        .await
        .unwrap();
    org::add_team_member(&f.db, team.id, owner, author, "member")
        .await
        .unwrap();

    let personal = f.repo(author, "personal", None).await;
    let reusable = f.repo(author, "reuse", None).await;
    let collision = repos::create_repo(&f.db, author, "reuse", None, false, &f.root, Some(org.id))
        .await
        .unwrap_err();
    assert!(matches!(collision, rg_core::error::CoreError::Conflict(_)));
    let live_path = f.root.join("shared-account/reuse.git");
    std::fs::write(live_path.join("personal-marker"), "personal").unwrap();
    repos::delete_repo_with_retention(&f.db, &f.root, reusable.id, chrono::Duration::days(7))
        .await
        .unwrap();

    let reused = f.repo(author, "reuse", Some(org.id)).await;
    assert_eq!(reused.owner_id, author);
    std::fs::write(live_path.join("organization-marker"), "organization").unwrap();
    std::fs::write(f.root.join("shared-account/unrelated"), "preserve").unwrap();
    let tombstone = repos::tombstone_path(&f.root, "shared-account", "reuse", reusable.id);
    assert!(tombstone.join("personal-marker").is_file());
    let response = f.delete_account(author).await;
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());

    assert!(f.repository(personal.id).await.is_none());
    assert!(f.repository(reusable.id).await.is_none());
    assert_eq!(f.repository(reused.id).await.unwrap().owner_id, owner);
    assert!(!tombstone.exists());
    assert!(!f.root.join("shared-account/personal.git").exists());
    assert!(live_path.join("organization-marker").is_file());
    assert!(gix::open(live_path).is_ok());
    assert_eq!(
        std::fs::read_to_string(f.root.join("shared-account/unrelated")).unwrap(),
        "preserve"
    );
    assert!(org_ops::find_org_member(&f.db, org.id, author)
        .await
        .unwrap()
        .is_none());
    assert!(!org_ops::is_team_member(&f.db, team.id, author)
        .await
        .unwrap());
    f.assert_primary_owner(org.id, owner).await;
}

#[tokio::test]
async fn rejected_account_delete_keeps_all_orgs_and_retry_transfers_their_repositories() {
    let f = Fixture::new().await;
    let (_, departing) = f.user("transfer-owner").await;
    let (_, successor) = f.user("transfer-successor").await;
    let (_, creator) = f.user("transfer-creator").await;
    let first = f.organization(departing, "transfer-first").await;
    let second = f.organization(departing, "transfer-second").await;
    f.add_org_member(first.id, departing, successor, "owner")
        .await;
    f.add_org_member(first.id, departing, creator, "member")
        .await;
    let live = f.repo(creator, "live", Some(first.id)).await;
    let org_tombstone = f.repo(departing, "deleted", Some(first.id)).await;
    let personal = f.repo(departing, "local", None).await;
    repos::delete_repo_with_retention(&f.db, &f.root, org_tombstone.id, chrono::Duration::days(7))
        .await
        .unwrap();

    let response = f.delete_account(departing).await;
    assert_eq!(response.status(), 409);
    assert!(response.text().await.unwrap().contains("transfer-second"));
    f.assert_primary_owner(first.id, departing).await;
    f.assert_primary_owner(second.id, departing).await;
    assert_eq!(f.repository(live.id).await.unwrap().owner_id, creator);
    assert_eq!(
        f.repository(org_tombstone.id).await.unwrap().owner_id,
        departing
    );
    assert!(f.repository(personal.id).await.is_some());
    assert!(f.root.join("transfer-owner/local.git").is_dir());

    f.add_org_member(second.id, departing, successor, "owner")
        .await;
    let response = f.delete_account(departing).await;
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    f.assert_primary_owner(first.id, successor).await;
    f.assert_primary_owner(second.id, successor).await;
    assert_eq!(f.repository(live.id).await.unwrap().owner_id, successor);
    let soft = f.repository(org_tombstone.id).await.unwrap();
    assert_eq!(soft.owner_id, successor);
    assert!(soft.deleted_at.is_some());
    assert!(repos::tombstone_path(&f.root, &first.name, &soft.name, soft.id).is_dir());
    assert!(f.repository(personal.id).await.is_none());
    assert!(!f.root.join("transfer-owner/local.git").exists());
    assert!(org_ops::find_org_member(&f.db, first.id, departing)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn organization_deletion_leaves_retained_repository_and_shared_namespace_intact() {
    let f = Fixture::new().await;
    let (owner_token, owner) = f.user("org-delete-owner").await;
    let org = f.organization(owner, "org-delete-owner").await;
    let personal = f.repo(owner, "personal", None).await;
    let retained = f.repo(owner, "org-repo", Some(org.id)).await;
    let delete_org = || {
        f.client
            .delete(format!("{}/api/v1/orgs/{}", f.base, org.name))
            .bearer_auth(&owner_token)
            .send()
    };
    assert_eq!(delete_org().await.unwrap().status(), 409);

    repos::delete_repo_with_retention(&f.db, &f.root, retained.id, chrono::Duration::days(7))
        .await
        .unwrap();
    assert_eq!(delete_org().await.unwrap().status(), 200);
    assert!(org_ops::get_org(&f.db, org.id).await.unwrap().is_none());
    assert!(f.repository(personal.id).await.is_some());
    assert!(f.root.join("org-delete-owner/personal.git").is_dir());
    assert!(repos::tombstone_path(&f.root, &org.name, &retained.name, retained.id).is_dir());
}

#[tokio::test]
async fn staging_failure_restores_already_staged_paths_and_rolls_back_ownership() {
    let f = Fixture::new().await;
    let (_, departing) = f.user("stage-owner").await;
    let (_, successor) = f.user("stage-successor").await;
    let org = f.organization(departing, "stage-org").await;
    f.add_org_member(org.id, departing, successor, "owner")
        .await;
    let first = f.repo(departing, "first", None).await;
    let second = f.repo(departing, "second", None).await;
    let first_path = f.root.join("stage-owner/first.git");
    let second_path = f.root.join("stage-owner/second.git");
    let first_tomb = repos::tombstone_path(&f.root, "stage-owner", "first", first.id);
    let second_tomb = repos::tombstone_path(&f.root, "stage-owner", "second", second.id);
    std::fs::write(first_path.join("recovery-marker"), "untouched").unwrap();
    std::fs::create_dir(&second_tomb).unwrap();

    let response = f.delete_account(departing).await;
    assert_eq!(response.status(), 409);
    assert!(response
        .text()
        .await
        .unwrap()
        .contains("tombstone already exists"));
    assert!(first_path.join("recovery-marker").is_file() && second_path.is_dir());
    assert!(!first_tomb.exists());
    assert!(f.repository(first.id).await.is_some());
    assert!(user_ops::find_by_id(&f.db, departing)
        .await
        .unwrap()
        .is_some());
    f.assert_primary_owner(org.id, departing).await;

    std::fs::rename(second_tomb, f.root.join("quarantined-test-fixture")).unwrap();
    assert_eq!(f.delete_account(departing).await.status(), 200);
    assert!(!first_path.exists() && !second_path.exists());
    f.assert_primary_owner(org.id, successor).await;
}

#[tokio::test]
async fn owner_removal_waits_for_the_org_transaction_and_keeps_a_valid_owner() {
    let f = Fixture::new().await;
    let (primary_token, primary) = f.user("overlap-primary").await;
    let (coowner_token, coowner) = f.user("overlap-coowner").await;
    let (_, disabled) = f.user("overlap-disabled").await;
    let org = f.organization(primary, "overlap-org").await;
    f.add_org_member(org.id, primary, coowner, "owner").await;
    f.add_org_member(org.id, primary, disabled, "owner").await;
    user_ops::update_by_id(&f.db, disabled, None, None, None, Some(false))
        .await
        .unwrap();
    let repo = f.repo(primary, "owner-repo", Some(org.id)).await;

    let tx = f.db.begin().await.unwrap();
    org_ops::lock_org(&tx, org.id).await.unwrap();
    org_ops::remove_org_member(&tx, org.id, coowner)
        .await
        .unwrap();

    let removal = f.remove_member(&org.name, &primary_token, primary);
    tokio::pin!(removal);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut removal)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    assert_eq!(removal.await, 409);
    f.assert_primary_owner(org.id, primary).await;
    assert_eq!(f.repository(repo.id).await.unwrap().owner_id, primary);

    f.add_org_member(org.id, primary, coowner, "owner").await;
    assert_eq!(
        f.remove_member(&org.name, &coowner_token, primary).await,
        200
    );
    f.assert_primary_owner(org.id, coowner).await;
    assert!(org_ops::find_org_member(&f.db, org.id, primary)
        .await
        .unwrap()
        .is_none());
    assert_eq!(f.repository(repo.id).await.unwrap().owner_id, coowner);

    // Old data can have a primary user without the corresponding owner row.
    // Removing the remaining active owner must leave another valid primary.
    org_ops::remove_org_member(&f.db, org.id, coowner)
        .await
        .unwrap();
    f.add_org_member(org.id, coowner, primary, "owner").await;
    assert_eq!(
        f.remove_member(&org.name, &coowner_token, primary).await,
        409
    );
    assert!(org_ops::find_org_member(&f.db, org.id, primary)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn account_delete_waits_for_admin_demotion_and_preserves_the_last_admin() {
    let f = Fixture::new().await;
    let (_, peer) = f.user("admin-guard-peer").await;
    user_ops::update_by_id(&f.db, peer, None, None, Some(true), None)
        .await
        .unwrap();
    assert_eq!(user_ops::count_active_admins(&f.db, None).await.unwrap(), 2);

    let tx = user_ops::begin_admin_change(&f.db).await.unwrap();
    user_ops::update_by_id(&tx, peer, None, None, Some(false), None)
        .await
        .unwrap();

    let deletion = rg_core::user::service::delete_user(&f.db, &f.root, f.admin_id);
    tokio::pin!(deletion);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut deletion)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    assert!(matches!(
        deletion.await,
        Err(rg_core::error::CoreError::Conflict(_))
    ));
    assert_eq!(user_ops::count_active_admins(&f.db, None).await.unwrap(), 1);
    assert!(
        user_ops::find_by_id(&f.db, f.admin_id)
            .await
            .unwrap()
            .unwrap()
            .is_admin
    );

    user_ops::update_by_id(&f.db, peer, None, None, Some(true), None)
        .await
        .unwrap();
    let (demoted, disabled) = tokio::join!(
        rg_core::user::service::update_user_admin(&f.db, f.admin_id, None, None, Some(false), None,),
        rg_core::user::service::update_user_admin(&f.db, peer, None, None, None, Some(false),),
    );
    use rg_core::error::CoreError;
    assert!(matches!(
        (demoted, disabled),
        (Ok(_), Err(CoreError::Conflict(_))) | (Err(CoreError::Conflict(_)), Ok(_)),
    ));
    assert_eq!(user_ops::count_active_admins(&f.db, None).await.unwrap(), 1);
    // Restore the admin fixture for the other tests on the server database.
    user_ops::update_by_id(&f.db, f.admin_id, None, None, Some(true), None)
        .await
        .unwrap();
    user_ops::delete_by_id(&f.db, peer).await.unwrap();
}

#[tokio::test]
async fn admin_agent_deactivation_and_deletion_close_draft_reservations() {
    let f = Fixture::new().await;
    let (_, owner) = f.user("agent-lifecycle-owner").await;
    let stopped = agent::create_agent(&f.db, owner, "stopped", None)
        .await
        .unwrap();
    let deleted = agent::create_agent(&f.db, owner, "deleted", None)
        .await
        .unwrap();
    let untouched = agent::create_agent(&f.db, owner, "running", None)
        .await
        .unwrap();
    let repo = f.repo(owner, "drafts", None).await;
    let mut drafts = Vec::new();
    for prefix in [
        format!("agent/{}/nested/feature/", stopped.username),
        format!("agent/{}/nested/feature/", deleted.id),
        format!("agent/{}/nested/feature/", untouched.username),
    ] {
        drafts.push(
            agent_draft_ops::create(
                &f.db,
                repo.id,
                &prefix,
                owner,
                3600,
                chrono::Utc::now() + chrono::Duration::hours(1),
                300,
            )
            .await
            .unwrap(),
        );
    }

    let response = f
        .client
        .patch(format!("{}/api/v1/admin/users/{}", f.base, stopped.id))
        .bearer_auth(&f.admin_token)
        .json(&json!({"is_active": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let response = f.delete_account(deleted.id).await;
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert!(
        !user_ops::find_by_id(&f.db, stopped.id)
            .await
            .unwrap()
            .unwrap()
            .is_active
    );
    assert!(user_ops::find_by_id(&f.db, deleted.id)
        .await
        .unwrap()
        .is_none());
    for (draft, expected) in drafts.iter().zip(["expiring", "expiring", "active"]) {
        let draft = agent_draft_ops::find_by_id(&f.db, draft.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(draft.state, expected);
    }
}
