//! Runs, job_runs, and step_runs persistence helpers (including atomic concurrency promotion).

use sqlx::{Sqlite, Transaction};

use crate::error::CoreError;
use crate::storage::now_iso;

/// Counts active slots in a concurrency group.
/// Includes `(state = 'queued' AND wait_reason IS NULL)` to close the promotion-to-lease race window.
pub async fn count_active_in_concurrency_group(
    tx: &mut Transaction<'_, Sqlite>,
    concurrency_key: &str,
) -> Result<i64, CoreError> {
    let count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM runs
        WHERE concurrency_key = ?
          AND (state IN ('running', 'cancelling') OR (state = 'queued' AND wait_reason IS NULL))
        "#,
    )
    .bind(concurrency_key)
    .fetch_one(&mut **tx)
    .await?;
    Ok(count)
}

/// Promotes the next FIFO waiting run in `concurrency_key` atomically inside the
/// run-finalizing SQLite transaction if a slot is available.
pub async fn promote_next_waiting_run(
    tx: &mut Transaction<'_, Sqlite>,
    concurrency_key: &str,
    max_parallel: i64,
) -> Result<Option<String>, CoreError> {
    let active = count_active_in_concurrency_group(tx, concurrency_key).await?;
    if active >= max_parallel {
        return Ok(None);
    }

    let next_run_id: Option<String> = sqlx::query_scalar(
        r#"
        SELECT id FROM runs
        WHERE concurrency_key = ? AND state = 'queued' AND wait_reason = 'concurrency_group'
        ORDER BY priority DESC, queued_at ASC, id ASC
        LIMIT 1
        "#,
    )
    .bind(concurrency_key)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(run_id) = next_run_id else {
        return Ok(None);
    };

    let now = now_iso();
    let updated = sqlx::query(
        r#"
        UPDATE runs
        SET wait_reason = NULL, updated_at = ?
        WHERE id = ? AND state = 'queued' AND wait_reason = 'concurrency_group'
        "#,
    )
    .bind(&now)
    .bind(&run_id)
    .execute(&mut **tx)
    .await?;

    if updated.rows_affected() != 1 {
        return Ok(None);
    }

    // Move root jobs (empty needs) from `blocked` -> `queued` atomically with run promotion.
    sqlx::query(
        r#"
        UPDATE job_runs
        SET state = 'queued', queued_at = ?, updated_at = ?
        WHERE run_id = ? AND state = 'blocked' AND needs_json = '[]'
        "#,
    )
    .bind(&now)
    .bind(&now)
    .bind(&run_id)
    .execute(&mut **tx)
    .await?;

    Ok(Some(run_id))
}
