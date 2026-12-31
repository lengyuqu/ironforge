//! MFA backup code operations.
use sea_orm::sea_query::Expr;
use sea_orm::*;
use sha2::{Digest, Sha256};

use crate::entities::mfa_backup_code;
pub use crate::entities::mfa_backup_code::Entity;

/// Hash a backup code with SHA-256 (for storage).
pub fn hash_code(code: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(code.as_bytes());
    hex::encode(hasher.finalize())
}

/// Generate n random backup codes (6-digit numbers as strings).
pub fn generate_codes(n: usize) -> Vec<String> {
    use rand::RngExt;
    let mut rng = rand::rng();
    (0..n)
        .map(|_| format!("{:06}", rng.random_range(0..1_000_000)))
        .collect()
}

/// Store the backup codes for a new enrollment.
pub async fn set_codes<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
    codes: &[String],
) -> Result<(), DbErr> {
    delete_codes(db, user_id).await?;

    let now = chrono::Utc::now();
    for code in codes {
        let am = mfa_backup_code::ActiveModel {
            id: NotSet,
            user_id: Set(user_id),
            code_hash: Set(hash_code(code)),
            used: Set(false),
            used_at: Set(None),
            created_at: Set(now),
        };
        am.insert(db).await?;
    }
    Ok(())
}

/// Discard every code in the previous enrollment.
pub async fn delete_codes<C: ConnectionTrait>(db: &C, user_id: i64) -> Result<(), DbErr> {
    Entity::delete_many()
        .filter(mfa_backup_code::Column::UserId.eq(user_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Verify and consume a backup code in one write.
pub async fn verify_and_consume<C: ConnectionTrait>(
    db: &C,
    user_id: i64,
    code: &str,
) -> Result<bool, DbErr> {
    let result = Entity::update_many()
        .col_expr(mfa_backup_code::Column::Used, Expr::value(true))
        .col_expr(
            mfa_backup_code::Column::UsedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(mfa_backup_code::Column::UserId.eq(user_id))
        .filter(mfa_backup_code::Column::CodeHash.eq(hash_code(code)))
        .filter(mfa_backup_code::Column::Used.eq(false))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// List backup codes status for a user.
pub async fn list_codes(
    db: &DatabaseConnection,
    user_id: i64,
) -> Result<Vec<mfa_backup_code::Model>, DbErr> {
    Entity::find()
        .filter(mfa_backup_code::Column::UserId.eq(user_id))
        .all(db)
        .await
}
