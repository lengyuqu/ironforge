//! OAuth account operations.
use anyhow::Context;
use sea_orm::*;

use crate::entities::oauth_account;
pub use crate::entities::oauth_account::Entity;

/// Find an OAuth account by provider + provider_user_id.
pub async fn find_by_provider_and_uid(
    db: &DatabaseConnection,
    provider: &str,
    provider_user_id: &str,
) -> Result<Option<oauth_account::Model>, DbErr> {
    Entity::find()
        .filter(oauth_account::Column::Provider.eq(provider))
        .filter(oauth_account::Column::ProviderUserId.eq(provider_user_id))
        .one(db)
        .await
}

/// Find all OAuth accounts for a user.
pub async fn find_by_user_id(
    db: &DatabaseConnection,
    user_id: i64,
) -> Result<Vec<oauth_account::Model>, DbErr> {
    Entity::find()
        .filter(oauth_account::Column::UserId.eq(user_id))
        .all(db)
        .await
}

pub async fn count_by_provider(db: &DatabaseConnection, provider: &str) -> Result<u64, DbErr> {
    Entity::find()
        .filter(oauth_account::Column::Provider.eq(provider))
        .count(db)
        .await
}

/// Upsert an OAuth account (insert or update tokens).
#[allow(clippy::too_many_arguments)]
pub async fn upsert(
    db: &DatabaseConnection,
    user_id: i64,
    provider: &str,
    provider_user_id: &str,
    provider_username: &str,
    email: &str,
    access_token: Option<&str>,
    refresh_token: Option<&str>,
    token_expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<oauth_account::Model, DbErr> {
    if let Some(existing) = find_by_provider_and_uid(db, provider, provider_user_id).await? {
        // Update tokens
        let mut am: oauth_account::ActiveModel = existing.into();
        if let Some(tok) = access_token {
            am.access_token = Set(Some(tok.to_string()));
        }
        if let Some(tok) = refresh_token {
            am.refresh_token = Set(Some(tok.to_string()));
        }
        if let Some(exp) = token_expires_at {
            am.token_expires_at = Set(Some(exp));
        }
        am.updated_at = Set(chrono::Utc::now());
        Ok(am.update(db).await?)
    } else {
        // Insert new
        let now = chrono::Utc::now();
        let am = oauth_account::ActiveModel {
            id: NotSet,
            user_id: Set(user_id),
            provider: Set(provider.to_string()),
            provider_user_id: Set(provider_user_id.to_string()),
            provider_username: Set(provider_username.to_string()),
            email: Set(email.to_string()),
            access_token: Set(access_token.map(str::to_string)),
            refresh_token: Set(refresh_token.map(str::to_string)),
            token_expires_at: Set(token_expires_at),
            created_at: Set(now),
            updated_at: Set(now),
        };
        Ok(am.insert(db).await?)
    }
}

/// Delete a link **unless it is the account's last usable way in**, in one
/// statement.
///
/// The caller has already decided what "usable" means (a local password, or a
/// link to a provider that is enabled). Putting that condition in the `DELETE`
/// closes the window between the check and the write: two concurrent unlinks of
/// two different providers would each see the other and both succeed.
///
/// `enabled_providers` is the list of provider slugs that can actually sign
/// somebody in; an empty list means only a local password counts.
///
/// Returns `true` when the row was removed.
pub async fn delete_by_id_guarding_sign_in<C: ConnectionTrait>(
    db: &C,
    id: i64,
    user_id: i64,
    enabled_providers: &[String],
) -> std::result::Result<bool, anyhow::Error> {
    let backend = db.get_database_backend();

    // Another enabled link, if any remain.
    let other_link = if enabled_providers.is_empty() {
        "0 = 1".to_string()
    } else {
        let placeholders = vec!["?"; enabled_providers.len()].join(", ");
        format!(
            "EXISTS (SELECT 1 FROM oauth_accounts AS other \
                       WHERE other.user_id = ? AND other.id <> ? \
                         AND other.provider IN ({placeholders}))"
        )
    };
    let sql = format!(
        "DELETE FROM oauth_accounts \
           WHERE id = ? AND user_id = ? \
             AND (EXISTS (SELECT 1 FROM users \
                          WHERE id = ? AND auth_provider = 'local' \
                            AND password_hash <> '') \
                  OR {other_link})"
    );

    let mut values: Vec<sea_orm::Value> = vec![id.into(), user_id.into(), user_id.into()];
    if !enabled_providers.is_empty() {
        values.push(user_id.into());
        values.push(id.into());
        for provider in enabled_providers {
            values.push(provider.as_str().into());
        }
    }

    let statement =
        sea_orm::Statement::from_sql_and_values(backend, crate::prepare_sql(backend, &sql), values);
    let result = db
        .execute_raw(statement)
        .await
        .context("db: guarded oauth unlink")?;
    Ok(result.rows_affected() > 0)
}
/// Delete an OAuth account by id (must belong to user).
pub async fn delete_by_id(db: &DatabaseConnection, id: i64, user_id: i64) -> Result<(), DbErr> {
    let some = Entity::find()
        .filter(oauth_account::Column::Id.eq(id))
        .filter(oauth_account::Column::UserId.eq(user_id))
        .one(db)
        .await?;
    if let Some(m) = some {
        Entity::delete_by_id(m.id).exec(db).await?;
    }
    Ok(())
}
