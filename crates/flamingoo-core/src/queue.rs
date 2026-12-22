//! Persistent SQLite build queue trait and implementation (`SqliteJobQueue`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::CoreError;
use crate::ids::{JobRunId, PipelineId, RunId, RunnerId};
use crate::pipeline::schema::JobSpec;
use crate::pipeline::PipelineSpec;
use crate::security::{generate_token, SecretVault};
use crate::state::JobRunState;
use crate::storage::db::format_iso;
use crate::storage::repo_audit::{append_audit, NewAuditEvent};
use crate::storage::repo_secrets::decrypt_allowlisted_secrets;
use crate::storage::{now_iso, Database};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeasedJob {
    pub job_run_id: JobRunId,
    pub run_id: RunId,
    pub pipeline_id: PipelineId,
    pub job_key: String,
    pub lease_token: String,
    pub lease_expires_at: DateTime<Utc>,
    pub spec: JobSpec,
    pub run_env: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, String>,
    pub trigger_type: String,
    pub ref_name: String,
    pub required_labels: Vec<String>,
    #[serde(default)]
    pub needs_outputs: BTreeMap<String, BTreeMap<String, String>>,
}

/// Wire payload returned exclusively to the authenticated runner owning the lease.
/// Deliberately omits `#[derive(Debug)]` so decrypted secrets cannot leak via `{:?}`.
pub struct LeasedJobPayload {
    pub job: LeasedJob,
    pub secrets: BTreeMap<String, Zeroizing<String>>,
}

#[async_trait]
pub trait JobQueue: Send + Sync {
    /// Atomically selects and leases up to `requested_slots` queued jobs matching
    /// the runner's **server-stored** `labels_json` (superset) while respecting
    /// global concurrency caps and `max_concurrency - derived_active_jobs`.
    /// Ordered by `priority DESC, queued_at ASC, id ASC`.
    async fn lease_next(
        &self,
        runner_id: RunnerId,
        requested_slots: u32,
        global_active_cap: u32,
        lease_ttl_secs: u64,
    ) -> Result<Vec<LeasedJobPayload>, CoreError>;

    /// Extends active leases held by `runner_id` and returns any job IDs
    /// whose desired state is now `cancelling`.
    async fn renew_leases(
        &self,
        runner_id: RunnerId,
        active_job_ids: &[JobRunId],
        lease_ttl_secs: u64,
    ) -> Result<Vec<JobRunId>, CoreError>;

    /// Reclaims expired leases on stale runners and transitions them to `failed`.
    async fn reclaim_expired_leases(&self, now: DateTime<Utc>) -> Result<Vec<JobRunId>, CoreError>;

    /// Marks a job `cancelling` (if assigned/running) or `cancelled` (if queued/blocked).
    async fn request_cancel(
        &self,
        job_run_id: JobRunId,
        reason: &str,
    ) -> Result<JobRunState, CoreError>;
}

pub struct SqliteJobQueue {
    db: Database,
    vault: Arc<SecretVault>,
}

impl SqliteJobQueue {
    pub fn new(db: Database, vault: Arc<SecretVault>) -> Self {
        Self { db, vault }
    }
}

fn labels_match(runner_labels: &[String], required_labels: &[String]) -> bool {
    let available: BTreeSet<&str> = runner_labels.iter().map(String::as_str).collect();
    required_labels
        .iter()
        .all(|req| available.contains(req.as_str()))
}

#[async_trait]
impl JobQueue for SqliteJobQueue {
    async fn lease_next(
        &self,
        runner_id: RunnerId,
        requested_slots: u32,
        global_active_cap: u32,
        lease_ttl_secs: u64,
    ) -> Result<Vec<LeasedJobPayload>, CoreError> {
        if requested_slots == 0 {
            return Ok(Vec::new());
        }

        let mut tx = self.db.writer().begin().await?;
        let runner_row: Option<(String, String, i64)> =
            sqlx::query_as("SELECT status, labels_json, max_concurrency FROM runners WHERE id = ?")
                .bind(runner_id.as_string())
                .fetch_optional(&mut *tx)
                .await?;

        let Some((status, labels_json, max_concurrency)) = runner_row else {
            return Err(CoreError::NotFound(format!("runner {runner_id}")));
        };
        if status != "online" && status != "busy" {
            return Ok(Vec::new());
        }

        let runner_labels: Vec<String> = serde_json::from_str(&labels_json)?;
        let derived_active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM job_runs WHERE runner_id = ? AND state IN ('assigned','running','cancelling')",
        )
        .bind(runner_id.as_string())
        .fetch_one(&mut *tx)
        .await?;

        let runner_free = (max_concurrency - derived_active).max(0) as u32;
        let global_active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM job_runs WHERE state IN ('assigned','running','cancelling')",
        )
        .fetch_one(&mut *tx)
        .await?;
        let global_free = (i64::from(global_active_cap) - global_active).max(0) as u32;

        let limit = requested_slots.min(runner_free).min(global_free);
        if limit == 0 {
            return Ok(Vec::new());
        }

        let candidates: Vec<(String, String, String, String, String)> = sqlx::query_as(
            r#"
            SELECT id, run_id, pipeline_id, job_key, required_labels_json
            FROM job_runs
            WHERE state = 'queued'
            ORDER BY priority DESC, queued_at ASC, id ASC
            "#,
        )
        .fetch_all(&mut *tx)
        .await?;

        let now = Utc::now();
        let now_str = format_iso(now);
        let expires = now + Duration::seconds(lease_ttl_secs as i64);
        let expires_str = format_iso(expires);

        let mut claimed: Vec<(LeasedJob, Vec<String>)> = Vec::new();
        for (job_id_str, run_id_str, pid_str, job_key, req_labels_json) in candidates {
            if claimed.len() >= limit as usize {
                break;
            }
            let required_labels: Vec<String> = serde_json::from_str(&req_labels_json)?;
            if !labels_match(&runner_labels, &required_labels) {
                continue;
            }

            let lease_token = generate_token("lse_")?;
            let updated = sqlx::query(
                r#"
                UPDATE job_runs
                SET state = 'assigned',
                    runner_id = ?,
                    lease_token = ?,
                    lease_expires_at = ?,
                    updated_at = ?
                WHERE id = ? AND state = 'queued'
                "#,
            )
            .bind(runner_id.as_string())
            .bind(lease_token.as_str())
            .bind(&expires_str)
            .bind(&now_str)
            .bind(&job_id_str)
            .execute(&mut *tx)
            .await?;

            if updated.rows_affected() != 1 {
                continue;
            }

            // Advance parent run from `queued` -> `running` on first assigned job.
            sqlx::query(
                r#"
                UPDATE runs
                SET state = 'running', started_at = COALESCE(started_at, ?), updated_at = ?
                WHERE id = ? AND state = 'queued' AND wait_reason IS NULL
                "#,
            )
            .bind(&now_str)
            .bind(&now_str)
            .bind(&run_id_str)
            .execute(&mut *tx)
            .await?;

            let run_meta: (String, String, String, String) = sqlx::query_as(
                r#"
                SELECT pv.definition_json, r.inputs_json, r.trigger_type, r.ref_name
                FROM runs r
                JOIN pipeline_versions pv
                  ON pv.pipeline_id = r.pipeline_id AND pv.version = r.pipeline_version
                WHERE r.id = ?
                "#,
            )
            .bind(&run_id_str)
            .fetch_one(&mut *tx)
            .await?;

            let pipeline_spec: PipelineSpec = serde_json::from_str(&run_meta.0)?;
            let job_spec = pipeline_spec.jobs.get(&job_key).cloned().ok_or_else(|| {
                CoreError::Storage(format!("job '{job_key}' missing from version snapshot"))
            })?;
            let inputs: BTreeMap<String, String> = serde_json::from_str(&run_meta.1)?;
            let secret_names = job_spec.secrets.clone();

            let mut needs_outputs: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
            if !job_spec.needs.is_empty() {
                let upstream_rows: Vec<(String, String)> =
                    sqlx::query_as("SELECT job_key, outputs_json FROM job_runs WHERE run_id = ?")
                        .bind(&run_id_str)
                        .fetch_all(&mut *tx)
                        .await?;
                let needed: BTreeSet<&str> = job_spec.needs.iter().map(String::as_str).collect();
                for (up_key, outputs_json) in upstream_rows {
                    if needed.contains(up_key.as_str()) {
                        let parsed: BTreeMap<String, String> =
                            serde_json::from_str(&outputs_json).unwrap_or_default();
                        needs_outputs.insert(up_key, parsed);
                    }
                }
            }

            claimed.push((
                LeasedJob {
                    job_run_id: job_id_str.parse()?,
                    run_id: run_id_str.parse()?,
                    pipeline_id: pid_str.parse()?,
                    job_key,
                    lease_token: lease_token.as_str().to_string(),
                    lease_expires_at: expires,
                    spec: job_spec,
                    run_env: pipeline_spec.env,
                    inputs,
                    trigger_type: run_meta.2,
                    ref_name: run_meta.3,
                    required_labels,
                    needs_outputs,
                },
                secret_names,
            ));
        }

        tx.commit().await?;

        // Decrypt allowlisted secrets outside the write transaction.
        let mut payloads = Vec::with_capacity(claimed.len());
        for (job, secret_names) in claimed {
            let secrets = decrypt_allowlisted_secrets(
                self.db.reader(),
                &self.vault,
                job.pipeline_id,
                &secret_names,
            )
            .await?;
            payloads.push(LeasedJobPayload { job, secrets });
        }

        Ok(payloads)
    }

    async fn renew_leases(
        &self,
        runner_id: RunnerId,
        active_job_ids: &[JobRunId],
        lease_ttl_secs: u64,
    ) -> Result<Vec<JobRunId>, CoreError> {
        let now = Utc::now();
        let now_str = format_iso(now);
        let expires_str = format_iso(now + Duration::seconds(lease_ttl_secs as i64));

        let mut tx = self.db.writer().begin().await?;
        sqlx::query(
            r#"
            UPDATE runners
            SET last_heartbeat_at = ?,
                status = CASE status WHEN 'offline' THEN 'online' ELSE status END,
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&now_str)
        .bind(&now_str)
        .bind(runner_id.as_string())
        .execute(&mut *tx)
        .await?;

        let mut cancel_ids = Vec::new();
        for job_id in active_job_ids {
            sqlx::query(
                r#"
                UPDATE job_runs
                SET lease_expires_at = ?, updated_at = ?
                WHERE id = ? AND runner_id = ? AND state IN ('assigned','running','cancelling')
                "#,
            )
            .bind(&expires_str)
            .bind(&now_str)
            .bind(job_id.as_string())
            .bind(runner_id.as_string())
            .execute(&mut *tx)
            .await?;

            let state: Option<String> =
                sqlx::query_scalar("SELECT state FROM job_runs WHERE id = ? AND runner_id = ?")
                    .bind(job_id.as_string())
                    .bind(runner_id.as_string())
                    .fetch_optional(&mut *tx)
                    .await?;
            if state.as_deref() == Some("cancelling") {
                cancel_ids.push(*job_id);
            }
        }
        tx.commit().await?;
        Ok(cancel_ids)
    }

    async fn reclaim_expired_leases(&self, now: DateTime<Utc>) -> Result<Vec<JobRunId>, CoreError> {
        let now_str = format_iso(now);
        let mut tx = self.db.writer().begin().await?;
        let expired: Vec<(String, Option<String>)> = sqlx::query_as(
            r#"
            SELECT id, runner_id FROM job_runs
            WHERE state IN ('assigned','running','cancelling')
              AND lease_expires_at IS NOT NULL
              AND lease_expires_at <= ?
            "#,
        )
        .bind(&now_str)
        .fetch_all(&mut *tx)
        .await?;

        let mut reclaimed = Vec::with_capacity(expired.len());
        for (job_id_str, runner_id_opt) in expired {
            let res = sqlx::query(
                r#"
                UPDATE job_runs
                SET state = CASE state WHEN 'cancelling' THEN 'cancelled' ELSE 'failed' END,
                    failure_reason = CASE state WHEN 'cancelling' THEN failure_reason ELSE 'runner_lease_expired' END,
                    finished_at = ?,
                    updated_at = ?
                WHERE id = ? AND state IN ('assigned','running','cancelling')
                "#,
            )
            .bind(&now_str)
            .bind(&now_str)
            .bind(&job_id_str)
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() == 1 {
                if let Some(rid) = runner_id_opt {
                    sqlx::query(
                        "UPDATE runners SET status = 'offline', updated_at = ? WHERE id = ? AND status IN ('online','busy')",
                    )
                    .bind(&now_str)
                    .bind(&rid)
                    .execute(&mut *tx)
                    .await?;
                }
                append_audit(
                    &mut *tx,
                    NewAuditEvent {
                        event_type: "job.lease_expired",
                        actor: "system",
                        actor_ip: None,
                        resource_type: Some("job_run"),
                        resource_id: Some(&job_id_str),
                        outcome: "succeeded",
                        detail_json: r#"{"reason":"runner_lease_expired"}"#,
                    },
                )
                .await?;
                reclaimed.push(job_id_str.parse()?);
            }
        }
        tx.commit().await?;
        Ok(reclaimed)
    }

    async fn request_cancel(
        &self,
        job_run_id: JobRunId,
        reason: &str,
    ) -> Result<JobRunState, CoreError> {
        let now = now_iso();
        let mut tx = self.db.writer().begin().await?;
        let current_opt: Option<String> =
            sqlx::query_scalar("SELECT state FROM job_runs WHERE id = ?")
                .bind(job_run_id.as_string())
                .fetch_optional(&mut *tx)
                .await?;
        let Some(current_str) = current_opt else {
            return Err(CoreError::NotFound(format!("job_run {job_run_id}")));
        };
        let current: JobRunState = current_str.parse()?;
        let next = match current {
            JobRunState::Blocked | JobRunState::Queued => JobRunState::Cancelled,
            JobRunState::Assigned | JobRunState::Running => JobRunState::Cancelling,
            JobRunState::Cancelling => JobRunState::Cancelling,
            terminal if terminal.is_terminal() => {
                return Err(CoreError::InvalidTransition {
                    entity: "job_run",
                    from: terminal.as_str().to_string(),
                    to: "cancelled".to_string(),
                });
            }
            other => {
                return Err(CoreError::InvalidTransition {
                    entity: "job_run",
                    from: other.as_str().to_string(),
                    to: "cancelled".to_string(),
                });
            }
        };

        if current != next {
            let updated = sqlx::query(
                r#"
                UPDATE job_runs
                SET state = ?,
                    failure_reason = ?,
                    finished_at = CASE WHEN ? = 'cancelled' THEN ? ELSE finished_at END,
                    updated_at = ?
                WHERE id = ? AND state = ?
                "#,
            )
            .bind(next.as_str())
            .bind(reason)
            .bind(next.as_str())
            .bind(&now)
            .bind(&now)
            .bind(job_run_id.as_string())
            .bind(current.as_str())
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(CoreError::Conflict(
                    "job state changed concurrently".to_string(),
                ));
            }
            append_audit(
                &mut *tx,
                NewAuditEvent {
                    event_type: "job.cancel_requested",
                    actor: "system",
                    actor_ip: None,
                    resource_type: Some("job_run"),
                    resource_id: Some(&job_run_id.as_string()),
                    outcome: "succeeded",
                    detail_json:
                        &serde_json::json!({ "reason": reason, "next_state": next.as_str() })
                            .to_string(),
                },
            )
            .await?;
        }

        tx.commit().await?;
        Ok(next)
    }
}
