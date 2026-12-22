//! Exclusive `flock` process lock and deterministic startup crash reconciliation.

use std::fs::{File, OpenOptions};
use std::path::Path;

use chrono::{Duration, Utc};
use nix::fcntl::{Flock, FlockArg};

use flamingoo_core::error::CoreError;
use flamingoo_core::runner::{kill_process_group, read_proc_start_ticks, DockerContainerRunner};
use flamingoo_core::state::{compute_run_terminal_state, JobRunState};
use flamingoo_core::storage::db::format_iso;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};
use flamingoo_core::storage::repo_runs::promote_next_waiting_run;
use flamingoo_core::storage::{now_iso, Database};

/// Held for the lifetime of `flamingood` to enforce single-process ownership of `<data_dir>`.
pub struct InstanceLock {
    _lock: Flock<File>,
}

impl InstanceLock {
    pub fn acquire(path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        let lock = Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, errno)| {
            CoreError::Conflict(format!(
                "another flamingood instance already holds lock {}: {errno}",
                path.display()
            ))
        })?;
        Ok(Self { _lock: lock })
    }
}

#[derive(Debug, Default, Clone)]
pub struct RecoveryReport {
    pub embedded_killed: usize,
    pub embedded_finalized: usize,
    pub remote_grace_extended: usize,
    pub runs_finalized: usize,
    pub runs_promoted: usize,
}

/// Executes startup reconciliation before HTTP serving or scheduling begins.
pub async fn reconcile(
    db: &Database,
    instance_id: &str,
    grace_secs: u64,
    remote_lease_startup_grace_secs: u64,
) -> Result<RecoveryReport, CoreError> {
    let mut report = RecoveryReport::default();
    let now = Utc::now();
    let now_str = format_iso(now);
    let remote_grace_until =
        format_iso(now + Duration::seconds(remote_lease_startup_grace_secs as i64));

    let in_flight: Vec<(
        String,
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        i64,
    )> = sqlx::query_as(
        r#"
        SELECT jr.id, jr.run_id, jr.state, jr.runtime_pid, jr.runtime_pgid,
               jr.runtime_start_ticks, jr.runtime_container_id,
               COALESCE(rn.is_embedded, 0)
        FROM job_runs jr
        LEFT JOIN runners rn ON rn.id = jr.runner_id
        WHERE jr.state IN ('assigned', 'running', 'cancelling')
        "#,
    )
    .fetch_all(db.writer())
    .await?;

    // Clean up any leftover Docker containers tagged with this instance_id (best effort).
    if let Ok(docker) = DockerContainerRunner::connect_local(vec!["docker".to_string()]) {
        if let Ok(removed) = docker.cleanup_instance_containers(instance_id).await {
            report.embedded_killed += removed;
        }
    }

    let mut tx = db.writer().begin().await?;
    for (job_id, _run_id, state_str, pid_opt, pgid_opt, ticks_opt, _cid_opt, is_embedded) in
        in_flight
    {
        if is_embedded != 0 {
            if let (Some(pid), Some(pgid), Some(expected_ticks)) = (pid_opt, pgid_opt, ticks_opt) {
                let pid_i32 = pid as i32;
                let pgid_i32 = pgid as i32;
                let expected = expected_ticks as u64;
                if read_proc_start_ticks(pid_i32) == Some(expected) {
                    let _ = kill_process_group(pgid_i32, grace_secs).await;
                    report.embedded_killed += 1;
                }
            }

            let next_state = if state_str == "cancelling" {
                "cancelled"
            } else {
                "failed"
            };
            let reason = if next_state == "cancelled" {
                "cancelled"
            } else {
                "controller_restarted"
            };
            sqlx::query(
                r#"
                UPDATE job_runs
                SET state = ?, failure_reason = ?, finished_at = ?, updated_at = ?
                WHERE id = ? AND state IN ('assigned', 'running', 'cancelling')
                "#,
            )
            .bind(next_state)
            .bind(reason)
            .bind(&now_str)
            .bind(&now_str)
            .bind(&job_id)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                UPDATE step_runs
                SET state = ?, finished_at = ?
                WHERE job_run_id = ? AND state = 'running'
                "#,
            )
            .bind(next_state)
            .bind(&now_str)
            .bind(&job_id)
            .execute(&mut *tx)
            .await?;
            report.embedded_finalized += 1;
        } else {
            // Extend remote leases so healthy agents surviving an upgrade restart are not reaped.
            sqlx::query(
                r#"
                UPDATE job_runs
                SET lease_expires_at = CASE
                    WHEN lease_expires_at IS NULL OR lease_expires_at < ? THEN ?
                    ELSE lease_expires_at
                END,
                updated_at = ?
                WHERE id = ? AND state IN ('assigned', 'running', 'cancelling')
                "#,
            )
            .bind(&remote_grace_until)
            .bind(&remote_grace_until)
            .bind(&now_str)
            .bind(&job_id)
            .execute(&mut *tx)
            .await?;
            report.remote_grace_extended += 1;
        }
    }

    // Clear stale lease fields on queued jobs.
    sqlx::query(
        r#"
        UPDATE job_runs
        SET runner_id = NULL, lease_token = NULL, lease_expires_at = NULL, updated_at = ?
        WHERE state = 'queued' AND (runner_id IS NOT NULL OR lease_token IS NOT NULL)
        "#,
    )
    .bind(&now_str)
    .execute(&mut *tx)
    .await?;

    // Recompute non-terminal runs whose jobs are now all terminal.
    let active_runs: Vec<(String, String, Option<String>, i64)> = sqlx::query_as(
        r#"
        SELECT r.id, r.state, r.concurrency_key, p.max_parallel
        FROM runs r
        JOIN pipelines p ON p.id = r.pipeline_id
        WHERE r.state IN ('running', 'cancelling')
        "#,
    )
    .fetch_all(&mut *tx)
    .await?;

    for (run_id, run_state, conc_key, max_parallel) in active_runs {
        let job_states_raw: Vec<String> =
            sqlx::query_scalar("SELECT state FROM job_runs WHERE run_id = ?")
                .bind(&run_id)
                .fetch_all(&mut *tx)
                .await?;
        let job_states: Vec<JobRunState> = job_states_raw
            .into_iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        if !job_states.is_empty() && job_states.iter().all(JobRunState::is_terminal) {
            let final_run = compute_run_terminal_state(run_state == "cancelling", &job_states);
            sqlx::query(
                r#"
                UPDATE runs
                SET state = ?, finished_at = ?, updated_at = ?
                WHERE id = ? AND state IN ('running', 'cancelling')
                "#,
            )
            .bind(final_run.as_str())
            .bind(&now_str)
            .bind(&now_str)
            .bind(&run_id)
            .execute(&mut *tx)
            .await?;
            report.runs_finalized += 1;
            if let Some(key) = conc_key {
                if promote_next_waiting_run(&mut tx, &key, max_parallel)
                    .await?
                    .is_some()
                {
                    report.runs_promoted += 1;
                }
            }
        }
    }

    let detail = serde_json::json!({
        "embedded_killed": report.embedded_killed,
        "embedded_finalized": report.embedded_finalized,
        "remote_grace_extended": report.remote_grace_extended,
        "runs_finalized": report.runs_finalized,
        "runs_promoted": report.runs_promoted,
    })
    .to_string();
    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "system.startup_recovery",
            actor: "system",
            actor_ip: None,
            resource_type: Some("system"),
            resource_id: Some(instance_id),
            outcome: "succeeded",
            detail_json: &detail,
        },
    )
    .await?;
    tx.commit().await?;

    tracing::info!(
        embedded_killed = report.embedded_killed,
        embedded_finalized = report.embedded_finalized,
        remote_grace_extended = report.remote_grace_extended,
        runs_finalized = report.runs_finalized,
        runs_promoted = report.runs_promoted,
        "startup reconciliation complete at {}",
        now_iso()
    );
    Ok(report)
}
