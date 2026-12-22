//! Runner registry repository with derived `active_jobs` (no denormalized counter).

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::error::CoreError;
use crate::ids::RunnerId;
use crate::state::RunnerStatus;
use crate::storage::now_iso;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerRecord {
    pub id: String,
    pub name: String,
    pub is_embedded: bool,
    pub executor_kinds: Vec<String>,
    pub labels: Vec<String>,
    pub status: RunnerStatus,
    pub max_concurrency: u32,
    /// Derived via `idx_job_runs_runner_active`; never stored on `runners`.
    pub active_jobs: u32,
    pub version: String,
    pub last_heartbeat_at: Option<String>,
}

type RunnerRow = (
    String,
    String,
    i64,
    String,
    String,
    String,
    i64,
    String,
    Option<String>,
);

#[derive(Debug, Clone)]
pub struct NewRunner<'a> {
    pub id: RunnerId,
    pub name: &'a str,
    pub is_embedded: bool,
    pub executor_kinds: &'a [String],
    pub labels: &'a [String],
    pub max_concurrency: u32,
    pub token_hash: Option<&'a str>,
    pub version: &'a str,
}

pub async fn register_runner(pool: &SqlitePool, runner: NewRunner<'_>) -> Result<(), CoreError> {
    let now = now_iso();
    let exec_json = serde_json::to_string(runner.executor_kinds)?;
    let labels_json = serde_json::to_string(runner.labels)?;
    sqlx::query(
        r#"
        INSERT INTO runners
            (id, name, is_embedded, executor_kinds_json, labels_json, status,
             max_concurrency, token_hash, version, last_heartbeat_at, registered_at, updated_at)
        VALUES (?, ?, ?, ?, ?, 'online', ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(runner.id.as_string())
    .bind(runner.name)
    .bind(i64::from(runner.is_embedded))
    .bind(exec_json)
    .bind(labels_json)
    .bind(i64::from(runner.max_concurrency))
    .bind(runner.token_hash)
    .bind(runner.version)
    .bind(&now)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Counts active jobs currently assigned to `runner_id` using covering index `idx_job_runs_runner_active`.
pub async fn count_derived_active_jobs(
    pool: &SqlitePool,
    runner_id: RunnerId,
) -> Result<u32, CoreError> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM job_runs WHERE runner_id = ? AND state IN ('assigned','running','cancelling')",
    )
    .bind(runner_id.as_string())
    .fetch_one(pool)
    .await?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Looks up a runner by bearer token hash via unique partial index `idx_runners_token_hash`.
pub async fn find_runner_by_token_hash(
    pool: &SqlitePool,
    token_hash: &str,
) -> Result<Option<RunnerRecord>, CoreError> {
    let row: Option<RunnerRow> = sqlx::query_as(
        r#"
            SELECT id, name, is_embedded, executor_kinds_json, labels_json, status,
                   max_concurrency, version, last_heartbeat_at
            FROM runners
            WHERE token_hash = ?
            "#,
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await?;

    let Some(r) = row else {
        return Ok(None);
    };
    let rid: RunnerId = r.0.parse()?;
    let active_jobs = count_derived_active_jobs(pool, rid).await?;
    Ok(Some(RunnerRecord {
        id: r.0,
        name: r.1,
        is_embedded: r.2 != 0,
        executor_kinds: serde_json::from_str(&r.3)?,
        labels: serde_json::from_str(&r.4)?,
        status: r.5.parse()?,
        max_concurrency: u32::try_from(r.6).unwrap_or(1),
        active_jobs,
        version: r.7,
        last_heartbeat_at: r.8,
    }))
}
