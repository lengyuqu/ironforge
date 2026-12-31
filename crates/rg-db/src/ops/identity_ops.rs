//! Coordination for identity changes that span several tables.

use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, DatabaseTransaction, DbErr, EntityTrait, QueryFilter};

use crate::entities::user;

/// Acquire the account write lock before the transaction reads user state.
/// SQLite takes its writer lock before creating a read snapshot; PostgreSQL
/// and MySQL serialize writers on this user row. The actual state is unchanged.
pub async fn lock_user(tx: &DatabaseTransaction, user_id: i64) -> Result<(), DbErr> {
    user::Entity::update_many()
        .col_expr(
            user::Column::TokenVersion,
            Expr::col(user::Column::TokenVersion),
        )
        .filter(user::Column::Id.eq(user_id))
        .exec(tx)
        .await?;
    Ok(())
}

/// Whether the account can sign in using the built-in password flow.
pub fn has_local_password(user: &user::Model) -> bool {
    user.auth_provider == "local" && !user.password_hash.trim().is_empty()
}
