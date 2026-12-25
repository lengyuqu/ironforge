//! Database operations for users.

use anyhow::{Context, Result};
use sea_orm::sea_query::Expr;
use sea_orm::*;

use crate::entities::user::{self, ActiveModel, Entity as UserEntity, Model as User};

/// Find a user by username (case-insensitive on SQLite).
pub async fn find_by_username<C: ConnectionTrait>(db: &C, username: &str) -> Result<Option<User>> {
    UserEntity::find()
        .filter(user::Column::Username.eq(username))
        .one(db)
        .await
        .context("db: find user by username")
}

/// Find a user by email.
pub async fn find_by_email<C: ConnectionTrait>(db: &C, email: &str) -> Result<Option<User>> {
    UserEntity::find()
        .filter(user::Column::Email.eq(email))
        .one(db)
        .await
        .context("db: find user by email")
}

/// Find a user by id.
pub async fn find_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<Option<User>> {
    UserEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find user by id")
}

pub async fn count_by_ldap_provider<C: ConnectionTrait>(db: &C, provider_id: i64) -> Result<u64> {
    UserEntity::find()
        .filter(user::Column::LdapProviderId.eq(provider_id))
        .count(db)
        .await
        .context("db: count users by LDAP provider")
}

/// List all users with optional pagination.
pub async fn list_users<C: ConnectionTrait>(
    db: &C,
    page: u64,
    per_page: u64,
) -> Result<(Vec<User>, i64)> {
    let paginator = UserEntity::find()
        .order_by_desc(user::Column::CreatedAt)
        .paginate(db, per_page);

    let total = paginator.num_items().await.context("db: count users")?;
    let users = paginator.fetch_page(page).await.context("db: list users")?;

    Ok((users, total as i64))
}

/// Create a new user and return the persisted model.
pub async fn create<C: ConnectionTrait>(db: &C, model: ActiveModel) -> Result<User> {
    model.insert(db).await.context("db: create user")
}

/// Update a user.
pub async fn update<C: ConnectionTrait>(db: &C, model: ActiveModel) -> Result<User> {
    model.update(db).await.context("db: update user")
}

///
/// CRITICAL: SeaORM single-row update (踩坑经验 #11)
///
/// To update a single row, you MUST first `find_by_id()` to get the model,
/// then convert it into an `ActiveModel`, modify fields, and call `update()`.
///
/// CORRECT pattern (used here):
///   let model = UserEntity::find_by_id(id)
///       .one(db).await?
///       .ok_or_else(|| anyhow::anyhow!("not found"))?;
///   let mut active: ActiveModel = model.into();
///   active.field = Set(value);
///   active.update(db).await
///
/// WRONG pattern for ordinary admin/profile field updates:
///   ActiveModel { id: Set(id), ... }.update(db)  // MAY skip optimistic lock
///
/// `update_many().col_expr(...)` is still appropriate for atomic counters where
/// a read-modify-write ActiveModel cycle would lose concurrent increments.
pub async fn update_by_id<C: ConnectionTrait>(
    db: &C,
    id: i64,
    display_name: Option<Option<String>>,
    bio: Option<Option<String>>,
    is_admin: Option<bool>,
    is_active: Option<bool>,
) -> Result<User> {
    let model = UserEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find user for update")?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", id))?;

    let mut active: ActiveModel = model.into();

    if let Some(dn) = display_name {
        active.display_name = Set(dn);
    }
    if let Some(b) = bio {
        active.bio = Set(b);
    }
    if let Some(admin) = is_admin {
        active.is_admin = Set(admin);
    }
    if let Some(active_flag) = is_active {
        active.is_active = Set(active_flag);
    }

    active.update(db).await.context("db: update user by admin")
}

/// Whether demoting or deactivating this account would leave the instance
/// without an active administrator — decided **by the database**, in the same
/// statement that performs the write.
///
/// Reading the count and then writing is a race: two administrators demoting
/// each other both read "one other remains" and the instance ends up with none.
/// `update_by_id_guarded` therefore carries the condition in the `WHERE` of the
/// `UPDATE`, so the loser of the race changes nothing instead of winning a
/// check that has already gone stale. One `UPDATE` with a correlated subquery
/// behaves the same on SQLite, PostgreSQL and MySQL.
///
/// Returns `Ok(true)` when the row was written, `Ok(false)` when the guard left
/// it alone, and the database error otherwise.
pub async fn update_by_id_guarded<C: ConnectionTrait>(
    db: &C,
    id: i64,
    display_name: Option<Option<String>>,
    bio: Option<Option<String>>,
    is_admin: Option<bool>,
    is_active: Option<bool>,
) -> Result<bool> {
    let loses_admin = is_admin == Some(false);
    let loses_activity = is_active == Some(false);
    // Nothing that could remove the flag: the guard would only add a subquery.
    if !loses_admin && !loses_activity {
        update_by_id(db, id, display_name, bio, is_admin, is_active).await?;
        return Ok(true);
    }

    // The write and its condition in one statement. `EXISTS` is true when an
    // *other* active human administrator remains; the row is only touched then.
    //
    // Each profile column has two parameters: a flag saying "this field was
    // present in the request" and the value. They cannot be collapsed into one
    // `CASE WHEN ? THEN ?`: a present-but-null field has to write NULL, and a
    // single parameter cannot distinguish that from "absent".
    let sql = "UPDATE users SET \
                   is_admin = COALESCE(?, is_admin), \
                   is_active = COALESCE(?, is_active), \
                   display_name = CASE WHEN ? = 1 THEN ? ELSE display_name END, \
                   bio = CASE WHEN ? = 1 THEN ? ELSE bio END, \
                   updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ? \
                   AND EXISTS (SELECT 1 FROM users AS other \
                               WHERE other.is_admin = 1 AND other.is_active = 1 \
                                 AND other.kind = 'human' AND other.id <> ?)";
    let backend = db.get_database_backend();
    let statement = sea_orm::Statement::from_sql_and_values(
        backend,
        crate::prepare_sql(backend, sql),
        [
            is_admin.map(|v| v as i8 as i64).into(),
            is_active.map(|v| v as i8 as i64).into(),
            i64::from(display_name.is_some()).into(),
            display_name.clone().flatten().into(),
            i64::from(bio.is_some()).into(),
            bio.clone().flatten().into(),
            id.into(),
            id.into(),
        ],
    );
    let result = db
        .execute_raw(statement)
        .await
        .context("db: guarded user update")?;
    Ok(result.rows_affected() > 0)
}

/// Delete an account **unless it is the last active administrator**, in one
/// statement.
///
/// Same reasoning as [`update_by_id_guarded`]: reading the count and then
/// deleting is a race two administrators can both win, leaving the instance
/// with no administrator. `DELETE … WHERE … AND EXISTS (…)` makes the database
/// decide, and the answer is `rows_affected`.
pub async fn delete_by_id_guarding_last_admin<C: ConnectionTrait>(db: &C, id: i64) -> Result<bool> {
    let backend = db.get_database_backend();
    let sql = "DELETE FROM users WHERE id = ? \
                 AND EXISTS (SELECT 1 FROM users AS other \
                             WHERE other.is_admin = 1 AND other.is_active = 1 \
                               AND other.kind = 'human' AND other.id <> ?)";
    let statement = sea_orm::Statement::from_sql_and_values(
        backend,
        crate::prepare_sql(backend, sql),
        [id.into(), id.into()],
    );
    let result = db
        .execute_raw(statement)
        .await
        .context("db: guarded user delete")?;
    Ok(result.rows_affected() > 0)
}
/// Point a user at a different authentication provider.
///
/// `create_user` inserts `auth_provider = "oauth2"` (it exists for SSO
/// provisioning); password login only accepts `"local"`, so locally
/// provisioned accounts must say so explicitly.
pub async fn set_auth_provider<C: ConnectionTrait>(
    db: &C,
    id: i64,
    provider: &str,
) -> Result<User> {
    let model = UserEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find user for provider update")?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", id))?;
    let mut active: ActiveModel = model.into();
    active.auth_provider = Set(provider.to_string());
    active.update(db).await.context("db: set auth provider")
}

/// Make `user_id` an administrator if it is the first user the instance ever
/// had, i.e. the lowest id in the table. Returns whether it was promoted.
///
/// Called right after a registration insert. Deciding by "lowest id" instead of
/// "table was empty before my insert" keeps concurrent first registrations
/// from both qualifying: only one row can hold the minimum id. Soft-deleted
/// rows still count, so an instance that has had users never hands out admin
/// to a later registrant.
pub async fn promote_if_first_user<C: ConnectionTrait>(db: &C, user_id: i64) -> Result<bool> {
    let first = UserEntity::find()
        .order_by_asc(user::Column::Id)
        .one(db)
        .await
        .context("db: find first user")?;
    if first.map(|u| u.id) != Some(user_id) {
        return Ok(false);
    }
    UserEntity::update_many()
        .col_expr(user::Column::IsAdmin, Expr::value(true))
        .filter(user::Column::Id.eq(user_id))
        .exec(db)
        .await
        .context("db: promote first user to admin")?;
    Ok(true)
}

/// Create a user with high-level parameters (used by SSO).
pub async fn create_user<C: ConnectionTrait>(
    db: &C,
    username: &str,
    email: &str,
    password_hash: &str,
    display_name: &str,
) -> Result<User> {
    use crate::entities::user;
    let now = chrono::Utc::now();
    let model = user::ActiveModel {
        id: NotSet,
        username: Set(username.to_string()),
        email: Set(email.to_string()),
        password_hash: Set(if password_hash.is_empty() {
            "".into()
        } else {
            password_hash.to_string()
        }),
        display_name: Set(if display_name.is_empty() {
            None
        } else {
            Some(display_name.to_string())
        }),
        avatar_url: Set(None),
        bio: Set(None),
        is_admin: Set(false),
        is_active: Set(true),
        auth_provider: Set("oauth2".into()),
        ldap_dn: Set(None),
        ldap_uid: Set(None),
        ldap_provider_id: Set(None),
        totp_secret: Set(None),
        mfa_enabled: Set(false),
        mfa_type: Set(None),
        backup_codes: Set(None),
        last_login_at: Set(None),
        login_attempts: Set(0),
        locked_until: Set(None),
        token_version: Set(0),
        kind: Set("human".into()),
        owner_user_id: Set(None),
        agent_description: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
    };
    create(db, model).await
}

/// Create a directory-backed user after successful LDAP authentication.
pub async fn create_ldap_user<C: ConnectionTrait>(
    db: &C,
    ldap_provider_id: i64,
    username: &str,
    email: &str,
    display_name: Option<&str>,
    ldap_dn: &str,
    ldap_uid: Option<&str>,
) -> Result<User> {
    let now = chrono::Utc::now();
    create(
        db,
        user::ActiveModel {
            id: NotSet,
            username: Set(username.to_string()),
            email: Set(email.to_string()),
            password_hash: Set(String::new()),
            display_name: Set(display_name.map(str::to_string)),
            avatar_url: Set(None),
            bio: Set(None),
            is_admin: Set(false),
            is_active: Set(true),
            auth_provider: Set("ldap".into()),
            ldap_dn: Set(Some(ldap_dn.to_string())),
            ldap_uid: Set(ldap_uid.map(str::to_string)),
            ldap_provider_id: Set(Some(ldap_provider_id)),
            totp_secret: Set(None),
            mfa_enabled: Set(false),
            mfa_type: Set(None),
            backup_codes: Set(None),
            last_login_at: Set(None),
            login_attempts: Set(0),
            locked_until: Set(None),
            token_version: Set(0),
            kind: Set("human".into()),
            owner_user_id: Set(None),
            agent_description: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            deleted_at: Set(None),
        },
    )
    .await
}

/// Refresh non-authoritative LDAP identity metadata after a successful bind.
/// Email is deliberately not changed here because it is globally unique and
/// may require an administrator to resolve a directory collision.
pub async fn sync_ldap_identity<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
    ldap_provider_id: i64,
    display_name: Option<&str>,
    ldap_dn: &str,
    ldap_uid: Option<&str>,
) -> Result<User> {
    let model = UserEntity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", user_id))?;
    let mut active: ActiveModel = model.into();
    active.display_name = Set(display_name.map(str::to_string));
    active.ldap_dn = Set(Some(ldap_dn.to_string()));
    active.ldap_uid = Set(ldap_uid.map(str::to_string));
    active.ldap_provider_id = Set(Some(ldap_provider_id));
    active.updated_at = Set(chrono::Utc::now());
    update(db, active).await
}

/// Update the TOTP secret for a user (encrypted).
pub async fn update_totp_secret<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
    encrypted_secret: &str,
) -> Result<User> {
    let model = UserEntity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", user_id))?;
    let mut active: ActiveModel = model.into();
    active.totp_secret = Set(Some(encrypted_secret.to_string()));
    active.updated_at = Set(chrono::Utc::now());
    active
        .update(db)
        .await
        .map_err(|e| anyhow::anyhow!("db: {}", e))
}

/// Enable MFA for a user.
pub async fn enable_mfa<C: ConnectionTrait>(db: &C, user_id: i64, mfa_type: &str) -> Result<User> {
    let model = UserEntity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", user_id))?;
    let mut active: ActiveModel = model.into();
    active.mfa_enabled = Set(true);
    active.mfa_type = Set(Some(mfa_type.to_string()));
    active.updated_at = Set(chrono::Utc::now());
    active
        .update(db)
        .await
        .map_err(|e| anyhow::anyhow!("db: {}", e))
}

/// Disable MFA for a user.
pub async fn disable_mfa<C: ConnectionTrait>(db: &C, user_id: i64) -> Result<User> {
    let model = UserEntity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", user_id))?;
    let mut active: ActiveModel = model.into();
    active.mfa_enabled = Set(false);
    active.mfa_type = Set(None);
    active.totp_secret = Set(None);
    active.backup_codes = Set(None);
    active.updated_at = Set(chrono::Utc::now());
    active
        .update(db)
        .await
        .map_err(|e| anyhow::anyhow!("db: {}", e))
}

/// Record a successful login and reset login_attempts/locked_until.
pub async fn record_successful_login<C: ConnectionTrait>(db: &C, user_id: i64) -> Result<User> {
    let model = UserEntity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", user_id))?;
    let mut active: ActiveModel = model.into();
    active.last_login_at = Set(Some(chrono::Utc::now()));
    active.login_attempts = Set(0);
    active.locked_until = Set(None);
    active
        .update(db)
        .await
        .map_err(|e| anyhow::anyhow!("db: {}", e))
}

/// Reset primary-factor failures while MFA is still pending. This deliberately
/// does not update `last_login_at`, which represents a completed login.
pub async fn reset_login_failures<C: ConnectionTrait>(db: &C, user_id: i64) -> Result<User> {
    let model = UserEntity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", user_id))?;
    let mut active: ActiveModel = model.into();
    active.login_attempts = Set(0);
    active.locked_until = Set(None);
    active.updated_at = Set(chrono::Utc::now());
    active
        .update(db)
        .await
        .map_err(|e| anyhow::anyhow!("db: {}", e))
}

/// Increment failed login attempts and lock account if threshold exceeded.
pub async fn record_failed_login<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
    max_attempts: i32,
) -> Result<bool> {
    let now = chrono::Utc::now();
    let threshold = std::cmp::max(max_attempts, 1);
    let locked_until = now + chrono::Duration::minutes(15);
    let result = UserEntity::update_many()
        // Keep this assignment before LoginAttempts. MySQL evaluates UPDATE
        // assignments left-to-right, while PostgreSQL/SQLite use the old row;
        // this ordering therefore makes the threshold expression portable.
        .col_expr(
            user::Column::LockedUntil,
            Expr::case(
                Expr::col(user::Column::LoginAttempts).gte(threshold - 1),
                Expr::value(locked_until),
            )
            .finally(Expr::col(user::Column::LockedUntil))
            .into(),
        )
        .col_expr(
            user::Column::LoginAttempts,
            Expr::col(user::Column::LoginAttempts).add(1),
        )
        .col_expr(user::Column::UpdatedAt, Expr::value(now))
        .filter(user::Column::Id.eq(user_id))
        .exec(db)
        .await
        .context("db: atomically record failed login")?;
    if result.rows_affected == 0 {
        anyhow::bail!("user {} not found", user_id);
    }
    let updated = find_by_id(db, user_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("user {} not found after failed login update", user_id))?;
    Ok(updated
        .locked_until
        .is_some_and(|locked_until| locked_until > now))
}

/// Delete a user by ID.
pub async fn delete_by_id<C: ConnectionTrait>(db: &C, id: i64) -> Result<()> {
    let model = UserEntity::find_by_id(id)
        .one(db)
        .await
        .context("db: find user for delete")?
        .ok_or_else(|| anyhow::anyhow!("user {} not found", id))?;

    model.delete(db).await.context("db: delete user")?;
    Ok(())
}

/// Atomically increment `token_version`, revoking every previously issued
/// JWT for the user (claims embed the version at issuance time; the session
/// guard rejects mismatches). Call on password reset, MFA disable and admin
/// deactivation.
pub async fn bump_token_version<C: ConnectionTrait>(db: &C, user_id: i64) -> Result<()> {
    let result = UserEntity::update_many()
        .col_expr(
            user::Column::TokenVersion,
            Expr::col(user::Column::TokenVersion).add(1),
        )
        .col_expr(user::Column::UpdatedAt, Expr::value(chrono::Utc::now()))
        .filter(user::Column::Id.eq(user_id))
        .exec(db)
        .await
        .context("db: bump token version")?;
    if result.rows_affected == 0 {
        anyhow::bail!("user {} not found", user_id);
    }
    Ok(())
}

/// Create an agent account owned by `owner_user_id`.
///
/// The row has no usable password (`password_hash` is not a hash, so every
/// verification fails) and `auth_provider = "agent"`, which no login path
/// accepts. It is never an administrator.
pub async fn create_agent<C: ConnectionTrait>(
    db: &C,
    username: &str,
    email: &str,
    owner_user_id: i64,
    description: Option<&str>,
) -> Result<User> {
    let now = chrono::Utc::now();
    let model = user::ActiveModel {
        id: NotSet,
        username: Set(username.to_string()),
        email: Set(email.to_string()),
        password_hash: Set("!".into()),
        display_name: Set(None),
        avatar_url: Set(None),
        bio: Set(None),
        is_admin: Set(false),
        is_active: Set(true),
        auth_provider: Set("agent".into()),
        ldap_dn: Set(None),
        ldap_uid: Set(None),
        ldap_provider_id: Set(None),
        totp_secret: Set(None),
        mfa_enabled: Set(false),
        mfa_type: Set(None),
        backup_codes: Set(None),
        last_login_at: Set(None),
        login_attempts: Set(0),
        locked_until: Set(None),
        token_version: Set(0),
        kind: Set("agent".into()),
        owner_user_id: Set(Some(owner_user_id)),
        agent_description: Set(description.map(str::to_string)),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
    };
    create(db, model).await
}

/// The agents `owner_user_id` owns, oldest first.
pub async fn list_agents_by_owner<C: ConnectionTrait>(
    db: &C,
    owner_user_id: i64,
) -> Result<Vec<User>> {
    UserEntity::find()
        .filter(user::Column::Kind.eq("agent"))
        .filter(user::Column::OwnerUserId.eq(owner_user_id))
        .order_by_asc(user::Column::Id)
        .all(db)
        .await
        .context("db: list agents by owner")
}

/// How many agents `owner_user_id` owns (active or not).
pub async fn count_agents_by_owner<C: ConnectionTrait>(db: &C, owner_user_id: i64) -> Result<u64> {
    UserEntity::find()
        .filter(user::Column::Kind.eq("agent"))
        .filter(user::Column::OwnerUserId.eq(owner_user_id))
        .count(db)
        .await
        .context("db: count agents by owner")
}

/// Set an agent's description and/or active flag. `None` leaves a field alone.
pub async fn update_agent<C: ConnectionTrait>(
    db: &C,
    agent_id: i64,
    description: Option<Option<String>>,
    is_active: Option<bool>,
) -> Result<User> {
    let mut update = UserEntity::update_many()
        .col_expr(user::Column::UpdatedAt, Expr::value(chrono::Utc::now()))
        .filter(user::Column::Id.eq(agent_id))
        .filter(user::Column::Kind.eq("agent"));
    if let Some(description) = description {
        update = update.col_expr(user::Column::AgentDescription, Expr::value(description));
    }
    if let Some(is_active) = is_active {
        update = update.col_expr(user::Column::IsActive, Expr::value(is_active));
    }
    update.exec(db).await.context("db: update agent")?;
    find_by_id(db, agent_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("agent {} not found", agent_id))
}

/// Local accounts that log in through one LDAP provider.
///
/// `kind = 'human'` excludes agents: an agent has no directory entry and must
/// never be swept up by a sync that deactivates the missing. The value is
/// `human`, not `user` — `user_ops::create_ldap_user` writes `human`, and a
/// filter on the wrong word returns an empty list, which makes the whole sync
/// a silent no-op rather than an error.
pub async fn list_by_ldap_provider<C: ConnectionTrait>(
    db: &C,
    provider_id: i64,
) -> Result<Vec<User>> {
    UserEntity::find()
        .filter(user::Column::AuthProvider.eq("ldap"))
        .filter(user::Column::LdapProviderId.eq(provider_id))
        .filter(user::Column::Kind.eq("human"))
        .order_by_asc(user::Column::Id)
        .all(db)
        .await
        .context("db: list users by LDAP provider")
}

/// Flip `is_active` on one regular account.
///
/// Deliberately touches no other column: a directory sync that deactivates
/// someone must not rewrite their profile as a side effect.
pub async fn set_active<C: ConnectionTrait>(db: &C, user_id: i64, is_active: bool) -> Result<u64> {
    let result = UserEntity::update_many()
        .col_expr(user::Column::IsActive, Expr::value(is_active))
        .col_expr(user::Column::UpdatedAt, Expr::value(chrono::Utc::now()))
        .filter(user::Column::Id.eq(user_id))
        .filter(user::Column::Kind.eq("human"))
        .exec(db)
        .await
        .context("db: set user active flag")?;
    Ok(result.rows_affected)
}

/// Users by id, in one query per 500 ids (no N+1 for a page of rows). Ids that
/// do not exist are simply absent from the result.
pub async fn find_by_ids<C: ConnectionTrait>(db: &C, ids: &[i64]) -> Result<Vec<User>> {
    let mut found = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(500) {
        let mut rows = UserEntity::find()
            .filter(user::Column::Id.is_in(chunk.iter().copied()))
            .all(db)
            .await
            .context("db: find users by ids")?;
        found.append(&mut rows);
    }
    Ok(found)
}

/// Count the active administrators of the instance, optionally ignoring one
/// account.
///
/// The answer decides whether an administrative action would leave the
/// instance without an administrator, so it is a single aggregate query rather
/// than a scan of the user table.
pub async fn count_active_admins<C: ConnectionTrait>(
    db: &C,
    excluding: Option<i64>,
) -> Result<u64> {
    let mut query = UserEntity::find()
        .filter(user::Column::IsAdmin.eq(true))
        .filter(user::Column::IsActive.eq(true))
        .filter(user::Column::Kind.eq("human"));
    if let Some(id) = excluding {
        query = query.filter(user::Column::Id.ne(id));
    }
    query.count(db).await.context("db: count active admins")
}
