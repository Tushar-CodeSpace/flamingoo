//! UTC cron scheduler loop with idempotency keys and missed-tick skip protection.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Duration;

use chrono::Utc;
use tokio_util::sync::CancellationToken;

use flamingoo_core::ids::{PipelineId, TriggerId};
use flamingoo_core::storage::db::format_iso;
use flamingoo_core::storage::Database;

use crate::api::runs::create_run_record;
use crate::dispatcher::DispatcherHandle;
use crate::events::EventHub;

pub fn spawn_scheduler(
    db: Database,
    dispatcher: DispatcherHandle,
    events: EventHub,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(15));
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    if let Err(err) = tick_due_cron_triggers(&db, &dispatcher, &events).await {
                        tracing::warn!(error = %err, "cron scheduler tick failed");
                    }
                }
            }
        }
    });
}

async fn tick_due_cron_triggers(
    db: &Database,
    dispatcher: &DispatcherHandle,
    events: &EventHub,
) -> Result<(), flamingoo_core::CoreError> {
    let now = Utc::now();
    let now_str = format_iso(now);

    let due: Vec<(String, String, String, Option<String>, Option<String>)> = sqlx::query_as(
        r#"
        SELECT t.id, t.pipeline_id, t.cron_expr, t.ref_name, t.next_run_at
        FROM triggers t
        JOIN pipelines p ON p.id = t.pipeline_id
        WHERE t.kind = 'cron' AND t.enabled = 1 AND p.enabled = 1
          AND t.cron_expr IS NOT NULL
          AND (t.next_run_at IS NULL OR t.next_run_at <= ?)
        "#,
    )
    .bind(&now_str)
    .fetch_all(db.reader())
    .await?;

    let mut queued_any = false;
    for (tid_str, pid_str, expr, ref_opt, next_opt) in due {
        let Ok(schedule) = cron::Schedule::from_str(&expr) else {
            continue;
        };
        let next_tick = schedule.upcoming(Utc).next().map(format_iso);
        let should_fire = next_opt.is_some();

        sqlx::query(
            "UPDATE triggers SET next_run_at = ?, last_fired_at = CASE WHEN ? THEN ? ELSE last_fired_at END, updated_at = ? WHERE id = ?",
        )
        .bind(&next_tick)
        .bind(i64::from(should_fire))
        .bind(&now_str)
        .bind(&now_str)
        .bind(&tid_str)
        .execute(db.writer())
        .await?;

        if !should_fire {
            continue;
        }
        let pid: PipelineId = pid_str.parse()?;
        let tid: TriggerId = tid_str.parse()?;
        let idempotency = format!("cron:{tid}:{}", now.timestamp() / 60);
        match create_run_record(
            db,
            pid,
            Some(tid),
            "cron",
            Some(idempotency),
            ref_opt.unwrap_or_default(),
            BTreeMap::new(),
            50,
            "cron",
            events,
        )
        .await
        {
            Ok(_) => queued_any = true,
            Err(err) => tracing::warn!(trigger_id = %tid, error = %err, "cron trigger skipped"),
        }
    }

    if queued_any {
        dispatcher.refresh_and_wake().await;
    }
    Ok(())
}
