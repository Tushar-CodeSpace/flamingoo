//! Periodic janitor pruning expired artifacts, expired logs, stale workspaces,
//! and oldest non-active artifacts/logs when exceeding `max_storage_bytes`.

use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use flamingoo_core::error::CoreError;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};
use flamingoo_core::storage::{now_iso, Database};
use flamingoo_core::workspace::logs::idx_path_for;

use crate::config::AppConfig;

#[derive(Debug, Default, Clone, Serialize)]
pub struct PruneReport {
    pub deleted_workspaces: u64,
    pub deleted_artifacts: u64,
    pub deleted_logs: u64,
    pub freed_bytes: u64,
}

pub fn spawn_janitor(db: Database, config: AppConfig, cancel: CancellationToken) {
    tokio::spawn(async move {
        let interval = Duration::from_secs(config.retention.janitor_interval_secs.max(60));
        let mut ticker = tokio::time::interval(interval);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    if let Ok(rep) = run_prune(&db, &config, false, "system").await {
                        if rep.freed_bytes > 0 {
                            tracing::info!(
                                deleted_artifacts = rep.deleted_artifacts,
                                deleted_logs = rep.deleted_logs,
                                deleted_workspaces = rep.deleted_workspaces,
                                freed_bytes = rep.freed_bytes,
                                "janitor prune completed"
                            );
                        }
                    }
                }
            }
        }
    });
}

pub async fn run_prune(
    db: &Database,
    config: &AppConfig,
    dry_run: bool,
    actor: &str,
) -> Result<PruneReport, CoreError> {
    let now = now_iso();
    let mut report = PruneReport::default();

    // 1. Expired artifacts.
    let expired_arts: Vec<(String, String, i64)> = sqlx::query_as(
        r#"
        SELECT id, storage_rel_path, size_bytes
        FROM artifacts
        WHERE deleted_at IS NULL AND expires_at <= ?
        "#,
    )
    .bind(&now)
    .fetch_all(db.reader())
    .await?;

    for (id, rel_path, size_bytes) in expired_arts {
        let full = config.artifacts_dir().join(&rel_path);
        report.deleted_artifacts += 1;
        report.freed_bytes = report.freed_bytes.saturating_add(size_bytes.max(0) as u64);
        if !dry_run {
            if full.exists() {
                let _ = tokio::fs::remove_file(&full).await;
            }
            sqlx::query("UPDATE artifacts SET deleted_at = ? WHERE id = ?")
                .bind(&now)
                .bind(&id)
                .execute(db.writer())
                .await?;
        }
    }

    // 2. Expired logs belonging to terminal jobs only.
    let expired_logs: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT id, log_file_path
        FROM job_runs
        WHERE log_deleted_at IS NULL
          AND log_file_path IS NOT NULL
          AND log_expires_at IS NOT NULL
          AND log_expires_at <= ?
          AND state IN ('succeeded','failed','cancelled','skipped','timed_out')
        "#,
    )
    .bind(&now)
    .fetch_all(db.reader())
    .await?;

    for (id, rel_path) in expired_logs {
        let full = config.log_dir.join(&rel_path);
        let idx = idx_path_for(&full);
        let sz = file_size(&full).await + file_size(&idx).await;
        report.deleted_logs += 1;
        report.freed_bytes = report.freed_bytes.saturating_add(sz);
        if !dry_run {
            let _ = tokio::fs::remove_file(&full).await;
            let _ = tokio::fs::remove_file(&idx).await;
            sqlx::query("UPDATE job_runs SET log_deleted_at = ?, updated_at = ? WHERE id = ?")
                .bind(&now)
                .bind(&now)
                .bind(&id)
                .execute(db.writer())
                .await?;
        }
    }

    // 3. Enforce max_storage_bytes cap across oldest non-deleted artifacts.
    let total_art_bytes: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM artifacts WHERE deleted_at IS NULL",
    )
    .fetch_one(db.reader())
    .await?;
    if total_art_bytes.max(0) as u64 > config.retention.max_storage_bytes {
        let mut excess = (total_art_bytes.max(0) as u64) - config.retention.max_storage_bytes;
        let oldest: Vec<(String, String, i64)> = sqlx::query_as(
            r#"
            SELECT a.id, a.storage_rel_path, a.size_bytes
            FROM artifacts a
            JOIN job_runs jr ON jr.id = a.job_run_id
            WHERE a.deleted_at IS NULL
              AND jr.state IN ('succeeded','failed','cancelled','skipped','timed_out')
            ORDER BY a.created_at ASC
            LIMIT 200
            "#,
        )
        .fetch_all(db.reader())
        .await?;

        for (id, rel_path, size_bytes) in oldest {
            if excess == 0 {
                break;
            }
            let sz = size_bytes.max(0) as u64;
            report.deleted_artifacts += 1;
            report.freed_bytes = report.freed_bytes.saturating_add(sz);
            excess = excess.saturating_sub(sz);
            if !dry_run {
                let _ = tokio::fs::remove_file(config.artifacts_dir().join(&rel_path)).await;
                sqlx::query("UPDATE artifacts SET deleted_at = ? WHERE id = ?")
                    .bind(&now)
                    .bind(&id)
                    .execute(db.writer())
                    .await?;
            }
        }
    }

    // 4. Clean finished job workspaces.
    let stale_ws: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT id, workspace_path
        FROM job_runs
        WHERE workspace_path IS NOT NULL
          AND state IN ('succeeded','cancelled','skipped')
        LIMIT 200
        "#,
    )
    .fetch_all(db.reader())
    .await?;

    for (id, ws_path) in stale_ws {
        let p = PathBuf::from(&ws_path);
        if p.exists() {
            report.deleted_workspaces += 1;
            if !dry_run {
                let _ = tokio::fs::remove_dir_all(&p).await;
                sqlx::query(
                    "UPDATE job_runs SET workspace_path = NULL, updated_at = ? WHERE id = ?",
                )
                .bind(&now)
                .bind(&id)
                .execute(db.writer())
                .await?;
            }
        }
    }

    if !dry_run {
        let detail = serde_json::to_string(&report)?;
        append_audit(
            db.writer(),
            NewAuditEvent {
                event_type: "system.prune",
                actor,
                actor_ip: None,
                resource_type: Some("system"),
                resource_id: Some(&config.instance_id),
                outcome: "succeeded",
                detail_json: &detail,
            },
        )
        .await?;
    }

    Ok(report)
}

async fn file_size(path: &std::path::Path) -> u64 {
    tokio::fs::metadata(path)
        .await
        .map(|m| m.len())
        .unwrap_or(0)
}
