//! Key-value `settings` and `api_tokens` repositories.

use sqlx::SqlitePool;

use crate::error::CoreError;
use crate::ids::ApiTokenId;
use crate::storage::now_iso;

pub async fn get_setting(pool: &SqlitePool, key: &str) -> Result<Option<String>, CoreError> {
    let val = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await?;
    Ok(val)
}

pub async fn set_setting(pool: &SqlitePool, key: &str, value: &str) -> Result<(), CoreError> {
    let now = now_iso();
    sqlx::query(
        r#"
        INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?)
        ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
        "#,
    )
    .bind(key)
    .bind(value)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically bumps `session_epoch` and returns the new epoch value.
pub async fn bump_session_epoch(pool: &SqlitePool) -> Result<u64, CoreError> {
    let mut tx = pool.begin().await?;
    let current: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'session_epoch'")
            .fetch_optional(&mut *tx)
            .await?;
    let next = current
        .as_deref()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1)
        .saturating_add(1);
    let now = now_iso();
    sqlx::query(
        r#"
        INSERT INTO settings (key, value, updated_at) VALUES ('session_epoch', ?, ?)
        ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
        "#,
    )
    .bind(next.to_string())
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(next)
}

pub async fn insert_api_token(
    pool: &SqlitePool,
    id: ApiTokenId,
    label: &str,
    token_hash: &str,
    created_by: &str,
    expires_at: Option<&str>,
) -> Result<(), CoreError> {
    let now = now_iso();
    sqlx::query(
        r#"
        INSERT INTO api_tokens (id, label, token_hash, created_by, expires_at, created_at)
        VALUES (?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(label)
    .bind(token_hash)
    .bind(created_by)
    .bind(expires_at)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}
