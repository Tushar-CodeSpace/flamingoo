//! Immutable audit trail repository (appended synchronously inside mutation transactions).

use serde::{Deserialize, Serialize};
use sqlx::{Executor, Sqlite, SqlitePool};

use crate::error::CoreError;
use crate::storage::now_iso;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: i64,
    pub event_type: String,
    pub actor: String,
    pub actor_ip: Option<String>,
    pub resource_type: Option<String>,
    pub resource_id: Option<String>,
    pub outcome: String,
    pub detail_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewAuditEvent<'a> {
    pub event_type: &'a str,
    pub actor: &'a str,
    pub actor_ip: Option<&'a str>,
    pub resource_type: Option<&'a str>,
    pub resource_id: Option<&'a str>,
    pub outcome: &'a str,
    pub detail_json: &'a str,
}

/// Inserts an audit row using the provided executor (pass `&mut *tx` for atomic commits).
pub async fn append_audit<'e, E>(exec: E, event: NewAuditEvent<'_>) -> Result<i64, CoreError>
where
    E: Executor<'e, Database = Sqlite>,
{
    let now = now_iso();
    let res = sqlx::query(
        r#"
        INSERT INTO audit_events
            (event_type, actor, actor_ip, resource_type, resource_id, outcome, detail_json, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(event.event_type)
    .bind(event.actor)
    .bind(event.actor_ip)
    .bind(event.resource_type)
    .bind(event.resource_id)
    .bind(event.outcome)
    .bind(event.detail_json)
    .bind(&now)
    .execute(exec)
    .await?;
    Ok(res.last_insert_rowid())
}

pub async fn list_audit_events(
    pool: &SqlitePool,
    resource_type: Option<&str>,
    limit: i64,
) -> Result<Vec<AuditEvent>, CoreError> {
    let rows = sqlx::query_as::<_, (i64, String, String, Option<String>, Option<String>, Option<String>, String, String, String)>(
        r#"
        SELECT id, event_type, actor, actor_ip, resource_type, resource_id, outcome, detail_json, created_at
        FROM audit_events
        WHERE (? IS NULL OR resource_type = ?)
        ORDER BY id DESC
        LIMIT ?
        "#,
    )
    .bind(resource_type)
    .bind(resource_type)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| AuditEvent {
            id: r.0,
            event_type: r.1,
            actor: r.2,
            actor_ip: r.3,
            resource_type: r.4,
            resource_id: r.5,
            outcome: r.6,
            detail_json: r.7,
            created_at: r.8,
        })
        .collect())
}
