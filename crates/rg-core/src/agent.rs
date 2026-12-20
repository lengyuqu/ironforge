//! Agent principals: accounts that act for a person.
//!
//! An agent is a row in `users` with `kind = "agent"` and an `owner_user_id`.
//! Keeping it in `users` means everything keyed on a user id (authorship,
//! collaborators, tokens, audit) works for agents unchanged. What makes an
//! agent different is enforced in three places:
//!
//! 1. **No human entrance.** No password (`password_hash` is not a hash),
//!    `auth_provider = "agent"` (no login path accepts it), a synthetic e-mail
//!    under `.invalid` that no identity provider can assert. The only
//!    credential is a personal access token issued by the owner, and that
//!    token may only carry repository scopes ([`validate_agent_token_scopes`]),
//!    so the account, organization-management and administrator APIs stay out
//!    of reach.
//! 2. **Capped by the owner.** [`owner_cap`] is consulted by the repository
//!    permission checks: an agent can do on a repository what it was granted
//!    *and* its owner can currently do, never administer it, and nothing once
//!    the owner is gone or disabled.
//! 3. **Owns nothing.** [`ensure_human`] guards repository and organization
//!    creation, forks and transfers.
//!
//! Not covered here (later phases): review rules for agents, routing an agent's
//! notifications to its owner, an `on_behalf_of` audit column, organization-owned
//! agents.

use rg_db::entities::user::Model as User;
use rg_db::ops::user_ops;
use sea_orm::DatabaseConnection;

use crate::error::{CoreError, CoreResult};

pub const KIND_HUMAN: &str = "human";
pub const KIND_AGENT: &str = "agent";

/// `users.auth_provider` of an agent. No login path accepts it.
pub const AGENT_AUTH_PROVIDER: &str = "agent";

/// Agent usernames are `<owner>-agent-<name>`. People and organizations may not
/// use a name containing this, so a username says who an agent belongs to.
pub const AGENT_USERNAME_INFIX: &str = "-agent-";

/// Most agents one person may own (active or not).
pub const MAX_AGENTS_PER_OWNER: u64 = 50;

const MAX_AGENT_NAME_LEN: usize = 20;
const MAX_DESCRIPTION_LEN: usize = 500;

pub fn is_agent(user: &User) -> bool {
    user.kind == KIND_AGENT
}

/// Whether `user_id` is an account a decision may come from.
///
/// Returns `Ok(false)` for an unknown, soft-deleted or agent account: an
/// unreadable account must not read as "not an agent". This is the single place
/// the "agents may not approve" rule learns *who* the actor is; callers keep
/// their own error shapes. An inactive account is still a person here — the
/// callers that must refuse a disabled account say so themselves.
pub async fn is_human_account(db: &DatabaseConnection, user_id: i64) -> CoreResult<bool> {
    Ok(user_ops::find_by_id(db, user_id)
        .await?
        .is_some_and(|user| !is_agent(&user) && user.deleted_at.is_none()))
}

/// Whether `username` is in the namespace reserved for agents.
pub fn is_reserved_username(username: &str) -> bool {
    username.to_ascii_lowercase().contains(AGENT_USERNAME_INFIX)
}

/// The short name an owner gives an agent: 1–20 ASCII letters, digits, `_` or
/// `-`, starting with a letter or digit, and not itself containing the infix.
pub fn validate_agent_name(name: &str) -> CoreResult<()> {
    if name.is_empty() || name.len() > MAX_AGENT_NAME_LEN {
        return Err(CoreError::invalid_input(
            "agent name must be between 1 and 20 characters",
        ));
    }
    if !name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(CoreError::invalid_input(
            "agent name must start with a letter or digit and contain only letters, digits, hyphens and underscores",
        ));
    }
    if is_reserved_username(&format!("x{name}x")) {
        return Err(CoreError::invalid_input(
            "agent name must not contain '-agent-'",
        ));
    }
    Ok(())
}

pub fn agent_username(owner_username: &str, name: &str) -> String {
    format!("{owner_username}{AGENT_USERNAME_INFIX}{name}")
}

/// What an owner sees about one of their agents.
#[derive(Debug, serde::Serialize)]
pub struct AgentInfo {
    pub id: i64,
    pub username: String,
    pub kind: &'static str,
    pub owner_user_id: i64,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl From<User> for AgentInfo {
    fn from(user: User) -> Self {
        Self {
            id: user.id,
            username: user.username,
            kind: KIND_AGENT,
            owner_user_id: user.owner_user_id.unwrap_or_default(),
            description: user.agent_description,
            is_active: user.is_active,
            created_at: user.created_at,
        }
    }
}

fn validate_description(description: Option<&str>) -> CoreResult<()> {
    if description.is_some_and(|d| d.chars().count() > MAX_DESCRIPTION_LEN) {
        return Err(CoreError::invalid_input(
            "agent description must be at most 500 characters",
        ));
    }
    Ok(())
}

/// The account, required to be an active person. Used wherever only a person
/// may act (owning things, managing agents).
pub async fn ensure_human(db: &DatabaseConnection, user_id: i64) -> CoreResult<User> {
    let user = user_ops::find_by_id(db, user_id)
        .await?
        .ok_or_else(|| CoreError::not_found("user not found"))?;
    if is_agent(&user) {
        return Err(CoreError::forbidden(
            "an agent account may not do this; ask its owner",
        ));
    }
    Ok(user)
}

/// Create an agent owned by `owner_id`.
pub async fn create_agent(
    db: &DatabaseConnection,
    owner_id: i64,
    name: &str,
    description: Option<&str>,
) -> CoreResult<AgentInfo> {
    let owner = ensure_human(db, owner_id).await?;
    if !owner.is_active {
        return Err(CoreError::forbidden("account is disabled"));
    }
    validate_agent_name(name)?;
    validate_description(description)?;
    if user_ops::count_agents_by_owner(db, owner.id).await? >= MAX_AGENTS_PER_OWNER {
        return Err(CoreError::conflict(format!(
            "an account may own at most {MAX_AGENTS_PER_OWNER} agents"
        )));
    }
    let username = agent_username(&owner.username, name);
    // Owners are resolved "user first, then organization": an agent named like
    // an organization that predates the reserved namespace would shadow it.
    if rg_db::ops::org_ops::get_org_by_name(db, &username)
        .await?
        .is_some()
    {
        return Err(CoreError::conflict(format!(
            "the name '{username}' is taken by an organization"
        )));
    }
    // `.invalid` is reserved (RFC 2606): nothing can be delivered to it and no
    // identity provider has a reason to assert it.
    let email = format!("agent-{}@agents.invalid", uuid::Uuid::new_v4());
    match user_ops::create_agent(db, &username, &email, owner.id, description).await {
        Ok(agent) => Ok(agent.into()),
        Err(error) if crate::user::service::is_unique_violation(&error) => Err(
            CoreError::conflict(format!("agent '{username}' already exists")),
        ),
        Err(error) => Err(error.into()),
    }
}

pub async fn list_agents(db: &DatabaseConnection, owner_id: i64) -> CoreResult<Vec<AgentInfo>> {
    Ok(user_ops::list_agents_by_owner(db, owner_id)
        .await?
        .into_iter()
        .map(Into::into)
        .collect())
}

/// Delete an agent account its owner no longer wants.
///
/// Deactivating ([update_agent]) is the reversible option and is enough for an
/// agent that merely stopped working; deleting is for an account that should
/// not exist at all. It is also what user::service::delete_user demands before
/// a person who owns agents can be deleted, so without it that flow had no way
/// to finish.
pub async fn delete_agent(
    db: &DatabaseConnection,
    owner_id: i64,
    username: &str,
) -> CoreResult<User> {
    let agent = find_owned_agent(db, owner_id, username).await?;

    // Close the draft namespaces the agent reserved before its row goes.
    // `agent_draft_namespaces.owner_user_id` has no foreign key, so the rows
    // survive the account: the directories stayed reserved, pushes into them
    // were still accepted, and nothing could hand them to a replacement.
    match rg_db::ops::agent_draft_ops::close_draft_namespaces_for_agent(
        db,
        agent.id,
        &agent.username,
    )
    .await
    {
        Ok(0) => {}
        Ok(closed) => tracing::info!(
            agent_id = agent.id,
            closed,
            "closed an agent's draft namespaces"
        ),
        // Not fatal: the account still has to go, and the cleanup tick will
        // close the gate once the TTL passes anyway.
        Err(error) => tracing::error!(
            agent_id = agent.id,
            %error,
            "failed to close an agent's draft namespaces; the TTL cleanup will catch them"
        ),
    }

    user_ops::delete_by_id(db, agent.id).await?;
    Ok(agent)
}

/// The agent `username`, if `owner_id` owns it. Anything else — unknown name, a
/// person, someone else's agent — is the same "not found".
pub async fn find_owned_agent(
    db: &DatabaseConnection,
    owner_id: i64,
    username: &str,
) -> CoreResult<User> {
    match user_ops::find_by_username(db, username).await? {
        Some(user) if is_agent(&user) && user.owner_user_id == Some(owner_id) => Ok(user),
        _ => Err(CoreError::not_found("agent not found")),
    }
}

/// Change an agent's description and/or active flag.
///
/// Deactivating also bumps `token_version`, so sessions already minted from the
/// agent's tokens stop working at once; the tokens themselves are refused while
/// the account is inactive and work again if it is reactivated.
pub async fn update_agent(
    db: &DatabaseConnection,
    owner_id: i64,
    username: &str,
    description: Option<Option<String>>,
    is_active: Option<bool>,
) -> CoreResult<AgentInfo> {
    let agent = find_owned_agent(db, owner_id, username).await?;
    if let Some(description) = &description {
        validate_description(description.as_deref())?;
    }
    let updated = user_ops::update_agent(db, agent.id, description, is_active).await?;
    if is_active == Some(false) && agent.is_active {
        user_ops::bump_token_version(db, agent.id).await?;
    }
    Ok(updated.into())
}

/// An agent's token may only carry repository scopes: `user` and `admin` would
/// let it manage the account it runs as, or the instance.
pub fn validate_agent_token_scopes(normalized_scopes: &str) -> CoreResult<()> {
    if normalized_scopes
        .split(',')
        .any(|scope| !scope.trim().starts_with("repo"))
    {
        return Err(CoreError::invalid_input(
            "an agent token may only have repository scopes (repo, repo:write, repo:collab, repo:read)",
        ));
    }
    Ok(())
}

/// How an account's repository permissions are limited by who it acts for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerCap {
    /// A person: no cap.
    None,
    /// An agent: at most what this (active, human) owner can do.
    Owner(i64),
    /// An agent whose owner is missing, disabled or not a person: nothing.
    Denied,
}

/// The cap that applies to `actor_id`. An unknown account is `Denied`.
pub async fn owner_cap(db: &DatabaseConnection, actor_id: i64) -> CoreResult<OwnerCap> {
    let Some(actor) = user_ops::find_by_id(db, actor_id).await? else {
        return Ok(OwnerCap::Denied);
    };
    if !is_agent(&actor) {
        return Ok(OwnerCap::None);
    }
    let Some(owner_id) = actor.owner_user_id else {
        return Ok(OwnerCap::Denied);
    };
    match user_ops::find_by_id(db, owner_id).await? {
        Some(owner) if owner.is_active && !is_agent(&owner) => Ok(OwnerCap::Owner(owner.id)),
        _ => Ok(OwnerCap::Denied),
    }
}

// ---------------------------------------------------------------------------
// T24: who to tell on behalf of an account (separate block, append-only)
// ---------------------------------------------------------------------------

/// The person accountable for `user_id`, i.e. who a notification meant for this
/// account should reach: the owner of an agent, or the account itself for a
/// person. `None` when there is nobody to tell: the account does not exist, is
/// disabled, or is an agent whose owner is missing, disabled or not a person.
///
/// Same rule as [`owner_cap`] (an agent is held to its owner), so the two
/// cannot disagree about who stands behind an agent. The result is never an
/// agent, so it is safe to use as a recipient of anything that leaves the
/// instance.
pub async fn accountable_user(db: &DatabaseConnection, user_id: i64) -> CoreResult<Option<i64>> {
    let Some(user) = user_ops::find_by_id(db, user_id).await? else {
        return Ok(None);
    };
    if !is_agent(&user) {
        return Ok(user.is_active.then_some(user.id));
    }
    match owner_cap(db, user_id).await? {
        OwnerCap::Owner(owner_id) => Ok(Some(owner_id)),
        OwnerCap::None | OwnerCap::Denied => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// T26: who an account is, for API responses (separate block, append-only)
// ---------------------------------------------------------------------------

/// Who an account in an API response is: a person or an agent, and for an agent
/// the person behind it. Flat on purpose (no nested owner object), so the type
/// is not recursive and a client reads one level.
///
/// `owner_id` / `owner_username` are `null` for a person. For an agent,
/// `owner_id` is `users.owner_user_id` as stored; `owner_username` is `null`
/// only when that owner row no longer exists.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ActorRef {
    pub id: i64,
    pub username: String,
    pub kind: &'static str,
    pub owner_id: Option<i64>,
    pub owner_username: Option<String>,
}

/// The [`ActorRef`] of every id in `ids` that still exists, in two queries at
/// most (the accounts, then the owners of the agents among them) however many
/// ids there are. Ids of deleted accounts are absent: callers render `null`.
pub async fn resolve_actors(
    db: &DatabaseConnection,
    ids: impl IntoIterator<Item = i64>,
) -> CoreResult<std::collections::HashMap<i64, ActorRef>> {
    let mut wanted: Vec<i64> = ids.into_iter().collect();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let users = user_ops::find_by_ids(db, &wanted).await?;
    let mut owner_ids: Vec<i64> = users
        .iter()
        .filter(|user| is_agent(user))
        .filter_map(|user| user.owner_user_id)
        .collect();
    owner_ids.sort_unstable();
    owner_ids.dedup();
    let owner_names: std::collections::HashMap<i64, String> = if owner_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        user_ops::find_by_ids(db, &owner_ids)
            .await?
            .into_iter()
            .map(|owner| (owner.id, owner.username))
            .collect()
    };
    Ok(users
        .into_iter()
        .map(|user| {
            let actor = if is_agent(&user) {
                ActorRef {
                    id: user.id,
                    owner_username: user
                        .owner_user_id
                        .and_then(|owner_id| owner_names.get(&owner_id).cloned()),
                    owner_id: user.owner_user_id,
                    username: user.username,
                    kind: KIND_AGENT,
                }
            } else {
                ActorRef {
                    id: user.id,
                    username: user.username,
                    kind: KIND_HUMAN,
                    owner_id: None,
                    owner_username: None,
                }
            };
            (actor.id, actor)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_names_are_short_plain_and_outside_the_reserved_infix() {
        for ok in ["ci", "reviewer-1", "a", "x_y", "0day"] {
            assert!(validate_agent_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "_x",
            "a b",
            "a/b",
            "名字",
            &"x".repeat(21),
            "a-agent-b",
        ] {
            assert!(validate_agent_name(bad).is_err(), "{bad}");
        }
        // A name may not complete the infix at either edge of the username.
        assert!(validate_agent_name("agent-").is_ok());
    }

    #[test]
    fn the_reserved_namespace_is_case_insensitive() {
        assert!(is_reserved_username("bob-agent-ci"));
        assert!(is_reserved_username("Bob-AGENT-ci"));
        assert!(!is_reserved_username("agent"));
        assert!(!is_reserved_username("secret-agent"));
        assert_eq!(agent_username("bob", "ci"), "bob-agent-ci");
    }

    #[test]
    fn agent_tokens_take_repository_scopes_only() {
        assert!(validate_agent_token_scopes("repo:write,repo:read").is_ok());
        assert!(validate_agent_token_scopes("repo").is_ok());
        assert!(validate_agent_token_scopes("repo,user").is_err());
        assert!(validate_agent_token_scopes("admin").is_err());
    }
}

// ---------------------------------------------------------------------------
// T25: commit identity (appended block; independent of the sections above)
// ---------------------------------------------------------------------------

/// The `(name, email)` pair written as author and committer when IronForge
/// itself creates a commit for `user` (REST file commit, delete, batch commit,
/// applied review suggestions).
///
/// Humans keep their stored email. An agent's stored email is a random
/// `agent-<uuid>@agents.invalid`, which says nothing in `git log`; its commit
/// email is derived from the username instead, so `git log` shows
/// `alice-agent-bot <alice-agent-bot@agents.invalid>` and the owner is readable
/// from the name. Derived at commit time only: nothing is stored or backfilled.
/// No `Co-authored-by` trailer is added.
pub fn commit_identity(user: &User) -> (String, String) {
    if is_agent(user) {
        (
            user.username.clone(),
            format!("{}@agents.invalid", user.username),
        )
    } else {
        (user.username.clone(), user.email.clone())
    }
}

#[cfg(test)]
mod commit_identity_tests {
    use super::*;

    fn user(kind: &str, username: &str, email: &str) -> User {
        let now = chrono::Utc::now();
        User {
            id: 1,
            username: username.into(),
            email: email.into(),
            password_hash: String::new(),
            display_name: None,
            avatar_url: None,
            bio: None,
            is_admin: false,
            is_active: true,
            auth_provider: "local".into(),
            ldap_dn: None,
            ldap_uid: None,
            ldap_provider_id: None,
            totp_secret: None,
            mfa_enabled: false,
            mfa_type: None,
            backup_codes: None,
            last_login_at: None,
            login_attempts: 0,
            locked_until: None,
            token_version: 0,
            kind: kind.into(),
            owner_user_id: None,
            agent_description: None,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        }
    }

    #[test]
    fn an_agent_commits_under_its_username_and_a_derived_address() {
        let agent = user(KIND_AGENT, "alice-agent-bot", "agent-1234@agents.invalid");
        assert_eq!(
            commit_identity(&agent),
            (
                "alice-agent-bot".to_string(),
                "alice-agent-bot@agents.invalid".to_string()
            )
        );
    }

    #[test]
    fn a_person_keeps_the_stored_email() {
        let human = user("human", "alice", "alice@example.com");
        assert_eq!(
            commit_identity(&human),
            ("alice".to_string(), "alice@example.com".to_string())
        );
    }
}

#[cfg(test)]
mod actor_ref_tests {
    use super::*;

    async fn memory_db() -> DatabaseConnection {
        let db = rg_db::connect("sqlite::memory:").await.unwrap();
        rg_db::run_migrations(&db).await.unwrap();
        db
    }

    async fn person(db: &DatabaseConnection, name: &str) -> User {
        user_ops::create_user(db, name, &format!("{name}@example.com"), "", "")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_person_resolves_without_an_owner_and_an_agent_with_one() {
        let db = memory_db().await;
        let alice = person(&db, "alice").await;
        let bot = create_agent(&db, alice.id, "bot", None).await.unwrap();

        let refs = resolve_actors(&db, [alice.id, bot.id]).await.unwrap();
        assert_eq!(
            refs[&alice.id],
            ActorRef {
                id: alice.id,
                username: "alice".into(),
                kind: "human",
                owner_id: None,
                owner_username: None,
            }
        );
        assert_eq!(
            refs[&bot.id],
            ActorRef {
                id: bot.id,
                username: "alice-agent-bot".into(),
                kind: "agent",
                owner_id: Some(alice.id),
                owner_username: Some("alice".into()),
            }
        );
        // Flat on the wire: one level, owner as two plain fields.
        let wire = serde_json::to_value(&refs[&bot.id]).unwrap();
        assert_eq!(wire["owner_id"], alice.id);
        assert_eq!(wire["owner_username"], "alice");
        assert!(wire["owner_username"].is_string());
    }

    #[tokio::test]
    async fn unknown_ids_are_absent_and_an_agent_whose_owner_is_gone_keeps_its_owner_id() {
        let db = memory_db().await;
        let alice = person(&db, "alice").await;
        let bot = create_agent(&db, alice.id, "bot", None).await.unwrap();
        user_ops::delete_by_id(&db, alice.id).await.unwrap();

        let refs = resolve_actors(&db, [bot.id, 987_654]).await.unwrap();
        assert!(!refs.contains_key(&987_654));
        assert_eq!(refs[&bot.id].owner_id, Some(alice.id));
        assert_eq!(refs[&bot.id].owner_username, None);
        assert!(resolve_actors(&db, []).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn resolving_many_actors_takes_two_queries_not_one_per_actor() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let mut db = memory_db().await;
        let mut ids = Vec::new();
        for owner in ["o1", "o2", "o3"] {
            let owner = person(&db, owner).await;
            ids.push(owner.id);
            for n in 0..10 {
                ids.push(
                    create_agent(&db, owner.id, &format!("a{n}"), None)
                        .await
                        .unwrap()
                        .id,
                );
            }
        }
        // Repeat ids: still deduplicated.
        ids.extend(ids.clone());

        let queries = Arc::new(AtomicUsize::new(0));
        let counter = queries.clone();
        db.set_metric_callback(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let refs = resolve_actors(&db, ids).await.unwrap();
        assert_eq!(refs.len(), 33);
        assert_eq!(queries.load(Ordering::SeqCst), 2);
    }
}

// ---------------------------------------------------------------------------
// T24: the single "may a decision come from this account" predicate
// ---------------------------------------------------------------------------

#[cfg(test)]
mod human_account_tests {
    use super::*;
    use rg_db::entities::user::ActiveModel;
    use sea_orm::{ActiveModelTrait, Set};

    async fn memory_db() -> DatabaseConnection {
        let db = rg_db::connect("sqlite::memory:").await.unwrap();
        rg_db::run_migrations(&db).await.unwrap();
        db
    }

    async fn person(db: &DatabaseConnection, name: &str) -> User {
        user_ops::create_user(db, name, &format!("{name}@example.com"), "", "")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_person_may_decide_and_an_agent_may_not() {
        let db = memory_db().await;
        let alice = person(&db, "alice").await;
        let bot = create_agent(&db, alice.id, "bot", None).await.unwrap();

        assert!(is_human_account(&db, alice.id).await.unwrap());
        assert!(!is_human_account(&db, bot.id).await.unwrap());
    }

    #[tokio::test]
    async fn an_account_that_cannot_be_read_is_not_a_person() {
        let db = memory_db().await;
        // Unknown id: no row at all.
        assert!(!is_human_account(&db, 987_654).await.unwrap());

        // Soft-deleted row: present, but must not pass as a person.
        let bob = person(&db, "bob").await;
        let bob_id = bob.id;
        let mut active: ActiveModel = bob.into();
        active.deleted_at = Set(Some(chrono::Utc::now()));
        active.update(&db).await.unwrap();
        assert!(!is_human_account(&db, bob_id).await.unwrap());
    }

    #[tokio::test]
    async fn a_disabled_person_is_still_a_person() {
        // Inactivity is the callers' own rule (e.g. `create_agent`): this
        // predicate answers only "is the account a person", not "may it act".
        let db = memory_db().await;
        let carol = person(&db, "carol").await;
        let carol_id = carol.id;
        let mut active: ActiveModel = carol.into();
        active.is_active = Set(false);
        active.update(&db).await.unwrap();
        assert!(is_human_account(&db, carol_id).await.unwrap());
    }
}
