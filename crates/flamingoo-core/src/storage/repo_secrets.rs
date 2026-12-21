//! Encrypted secrets storage repository (metadata listing never returns ciphertext).

use std::collections::BTreeMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use zeroize::Zeroizing;

use crate::error::CoreError;
use crate::ids::{PipelineId, SecretId};
use crate::security::SecretVault;
use crate::storage::now_iso;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretMeta {
    pub id: String,
    pub scope: String,
    pub pipeline_id: Option<String>,
    pub name: String,
    pub key_version: i64,
    pub description: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_secret(
    pool: &SqlitePool,
    vault: &SecretVault,
    scope: &str,
    pipeline_id: Option<PipelineId>,
    name: &str,
    plaintext: &str,
    description: Option<&str>,
    created_by: &str,
) -> Result<SecretId, CoreError> {
    let id = SecretId::new();
    let enc = vault.encrypt(id, scope, name, plaintext)?;
    let now = now_iso();
    let pid = pipeline_id.map(|p| p.as_string());

    // Delete any conflicting row inside a transaction so AAD stays bound to the fresh SecretId.
    let mut tx = pool.begin().await?;
    if scope == "global" {
        sqlx::query("DELETE FROM secrets WHERE scope = 'global' AND name = ?")
            .bind(name)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query(
            "DELETE FROM secrets WHERE scope = 'pipeline' AND pipeline_id = ? AND name = ?",
        )
        .bind(&pid)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(
        r#"
        INSERT INTO secrets
            (id, scope, pipeline_id, name, ciphertext, nonce, key_version, description, created_by, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(scope)
    .bind(&pid)
    .bind(name)
    .bind(&enc.ciphertext)
    .bind(&enc.nonce)
    .bind(enc.key_version)
    .bind(description)
    .bind(created_by)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Resolves and decrypts allowlisted secrets for a job (pipeline scope overrides global).
pub async fn decrypt_allowlisted_secrets(
    pool: &SqlitePool,
    vault: &SecretVault,
    pipeline_id: PipelineId,
    names: &[String],
) -> Result<BTreeMap<String, Zeroizing<String>>, CoreError> {
    let mut resolved = BTreeMap::new();
    if names.is_empty() {
        return Ok(resolved);
    }

    let pid = pipeline_id.as_string();
    for name in names {
        let row: Option<(String, String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
            r#"
            SELECT id, scope, ciphertext, nonce
            FROM secrets
            WHERE name = ? AND ((scope = 'pipeline' AND pipeline_id = ?) OR scope = 'global')
            ORDER BY CASE scope WHEN 'pipeline' THEN 0 ELSE 1 END
            LIMIT 1
            "#,
        )
        .bind(name)
        .bind(&pid)
        .fetch_optional(pool)
        .await?;

        if let Some((id_str, scope, ciphertext, nonce)) = row {
            let sid = SecretId::from_str(&id_str)?;
            let plain = vault.decrypt(sid, &scope, name, &ciphertext, &nonce)?;
            resolved.insert(name.clone(), plain);
        }
    }
    Ok(resolved)
}
