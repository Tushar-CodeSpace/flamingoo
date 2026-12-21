//! Single in-process `Dispatcher` actor owning the queued-job index (rebuilt from SQLite
//! on boot, updated strictly after SQLite commits), DAG transition evaluation, and lease reaping.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_util::sync::CancellationToken;

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::{JobRunId, RunId, RunnerId};
use flamingoo_core::pipeline::expr::{ExprContext, ExprStatus};
use flamingoo_core::pipeline::{DagPlan, DagPlanner, KahnDagPlanner, PipelineSpec};
use flamingoo_core::queue::{JobQueue, LeasedJobPayload, SqliteJobQueue};
use flamingoo_core::security::SecretVault;
use flamingoo_core::state::{compute_run_terminal_state, JobRunState};
use flamingoo_core::storage::repo_runs::promote_next_waiting_run;
use flamingoo_core::storage::{now_iso, Database};

#[derive(Debug, Clone)]
struct QueuedEntry {
    job_run_id: JobRunId,
    required_labels: BTreeSet<String>,
}

enum DispatchCmd {
    Lease {
        runner_id: RunnerId,
        requested_slots: u32,
        reply: oneshot::Sender<Result<Vec<LeasedJobPayload>, CoreError>>,
    },
    RefreshIndex,
}

#[derive(Clone)]
pub struct DispatcherHandle {
    tx: mpsc::Sender<DispatchCmd>,
    wake: Arc<Notify>,
}

impl DispatcherHandle {
    pub fn spawn(
        db: Database,
        vault: Arc<SecretVault>,
        global_active_cap: u32,
        lease_ttl_secs: u64,
        cancel: CancellationToken,
    ) -> Self {
        let (tx, rx) = mpsc::channel(128);
        let wake = Arc::new(Notify::new());
        let wake_bg = Arc::clone(&wake);
        let queue = SqliteJobQueue::new(db.clone(), vault);

        tokio::spawn(async move {
            run_dispatcher_loop(
                db,
                queue,
                rx,
                wake_bg,
                global_active_cap,
                lease_ttl_secs,
                cancel,
            )
            .await;
        });

        Self { tx, wake }
    }

    pub async fn lease_next(
        &self,
        runner_id: RunnerId,
        requested_slots: u32,
    ) -> Result<Vec<LeasedJobPayload>, CoreError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(DispatchCmd::Lease {
                runner_id,
                requested_slots,
                reply: reply_tx,
            })
            .await
            .map_err(|_| CoreError::Conflict("dispatcher stopped".to_string()))?;
        reply_rx
            .await
            .map_err(|_| CoreError::Conflict("dispatcher reply dropped".to_string()))?
    }

    pub async fn refresh_and_wake(&self) {
        let _ = self.tx.send(DispatchCmd::RefreshIndex).await;
        self.wake.notify_waiters();
    }

    pub fn wake_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }
}

async fn run_dispatcher_loop(
    db: Database,
    queue: SqliteJobQueue,
    mut rx: mpsc::Receiver<DispatchCmd>,
    wake: Arc<Notify>,
    global_active_cap: u32,
    lease_ttl_secs: u64,
    cancel: CancellationToken,
) {
    let mut index = rebuild_index(&db).await.unwrap_or_default();
    let mut reaper = tokio::time::interval(Duration::from_secs(10));

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = reaper.tick() => {
                if let Ok(reclaimed) = queue.reclaim_expired_leases(Utc::now()).await {
                    if !reclaimed.is_empty() {
                        for jid in reclaimed {
                            if let Ok(Some(run_id)) = lookup_run_id(&db, jid).await {
                                let _ = advance_run_after_job_change(&db, run_id).await;
                            }
                        }
                        if let Ok(fresh) = rebuild_index(&db).await {
                            index = fresh;
                            wake.notify_waiters();
                        }
                    }
                }
            }
            Some(cmd) = rx.recv() => {
                match cmd {
                    DispatchCmd::RefreshIndex => {
                        if let Ok(fresh) = rebuild_index(&db).await {
                            index = fresh;
                            wake.notify_waiters();
                        }
                    }
                    DispatchCmd::Lease { runner_id, requested_slots, reply } => {
                        // Fast skip if index has zero queued jobs matching runner labels.
                        let runner_labels = load_runner_labels(&db, runner_id).await.unwrap_or_default();
                        let has_candidate = index.iter().any(|entry| {
                            entry.required_labels.iter().all(|l| runner_labels.contains(l))
                        });
                        if !has_candidate {
                            let _ = reply.send(Ok(Vec::new()));
                            continue;
                        }
                        let res = queue
                            .lease_next(runner_id, requested_slots, global_active_cap, lease_ttl_secs)
                            .await;
                        if let Ok(ref leased) = res {
                            if !leased.is_empty() {
                                // Update in-memory index strictly after SQLite commit succeeded.
                                let claimed_ids: BTreeSet<JobRunId> =
                                    leased.iter().map(|p| p.job.job_run_id).collect();
                                index.retain(|e| !claimed_ids.contains(&e.job_run_id));
                            }
                        } else if let Ok(fresh) = rebuild_index(&db).await {
                            index = fresh;
                        }
                        let _ = reply.send(res);
                    }
                }
            }
        }
    }
}

async fn rebuild_index(db: &Database) -> Result<Vec<QueuedEntry>, CoreError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT id, required_labels_json
        FROM job_runs
        WHERE state = 'queued'
        ORDER BY priority DESC, queued_at ASC, id ASC
        "#,
    )
    .fetch_all(db.reader())
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for (id_str, labels_json) in rows {
        if let (Ok(job_run_id), Ok(labels)) = (
            id_str.parse::<JobRunId>(),
            serde_json::from_str::<Vec<String>>(&labels_json),
        ) {
            out.push(QueuedEntry {
                job_run_id,
                required_labels: labels.into_iter().collect(),
            });
        }
    }
    Ok(out)
}

async fn load_runner_labels(
    db: &Database,
    runner_id: RunnerId,
) -> Result<BTreeSet<String>, CoreError> {
    let json: Option<String> = sqlx::query_scalar("SELECT labels_json FROM runners WHERE id = ?")
        .bind(runner_id.as_string())
        .fetch_optional(db.reader())
        .await?;
    let Some(json) = json else {
        return Ok(BTreeSet::new());
    };
    let vec: Vec<String> = serde_json::from_str(&json)?;
    Ok(vec.into_iter().collect())
}

async fn lookup_run_id(db: &Database, job_run_id: JobRunId) -> Result<Option<RunId>, CoreError> {
    let row: Option<String> = sqlx::query_scalar("SELECT run_id FROM job_runs WHERE id = ?")
        .bind(job_run_id.as_string())
        .fetch_optional(db.reader())
        .await?;
    match row {
        Some(s) => Ok(Some(s.parse()?)),
        None => Ok(None),
    }
}

/// Evaluates downstream DAG transitions after a job reaches a terminal state and,
/// if all jobs are terminal, finalizes the run and atomically promotes the next
/// waiting run in the same `concurrency_key`.
pub async fn advance_run_after_job_change(
    db: &Database,
    run_id: RunId,
) -> Result<Option<String>, CoreError> {
    let mut tx = db.writer().begin().await?;
    let run_row: Option<(
        String,
        String,
        i64,
        String,
        String,
        String,
        Option<String>,
        i64,
    )> = sqlx::query_as(
        r#"
            SELECT r.state, r.pipeline_id, r.pipeline_version, r.trigger_type,
                   r.ref_name, r.inputs_json, r.concurrency_key, p.max_parallel
            FROM runs r
            JOIN pipelines p ON p.id = r.pipeline_id
            WHERE r.id = ?
            "#,
    )
    .bind(run_id.as_string())
    .fetch_optional(&mut *tx)
    .await?;

    let Some((
        run_state,
        pid,
        version,
        trigger_type,
        ref_name,
        inputs_json,
        conc_key,
        max_parallel,
    )) = run_row
    else {
        return Ok(None);
    };

    if matches!(
        run_state.as_str(),
        "succeeded" | "failed" | "cancelled" | "timed_out"
    ) {
        return Ok(Some(run_state));
    }

    let pv_row: (String, String) = sqlx::query_as(
        "SELECT definition_json, dag_plan_json FROM pipeline_versions WHERE pipeline_id = ? AND version = ?",
    )
    .bind(&pid)
    .bind(version)
    .fetch_one(&mut *tx)
    .await?;

    let spec: PipelineSpec = serde_json::from_str(&pv_row.0)?;
    let plan: DagPlan = serde_json::from_str(&pv_row.1)?;
    let inputs: BTreeMap<String, String> = serde_json::from_str(&inputs_json)?;

    let job_rows: Vec<(String, String)> =
        sqlx::query_as("SELECT job_key, state FROM job_runs WHERE run_id = ?")
            .bind(run_id.as_string())
            .fetch_all(&mut *tx)
            .await?;

    let mut states = BTreeMap::new();
    for (k, s) in job_rows {
        if let Ok(st) = s.parse::<JobRunState>() {
            states.insert(k, st);
        }
    }

    let now = now_iso();
    if run_state != "cancelling" {
        let ctx = ExprContext {
            status: ExprStatus::Success,
            env: spec.env.clone(),
            inputs,
            steps: BTreeMap::new(),
            needs: BTreeMap::new(),
            trigger_type,
            trigger_ref_name: ref_name,
        };
        let tr = KahnDagPlanner.evaluate_transitions(&plan, &spec, &states, &ctx);
        for job_key in tr.to_queue {
            sqlx::query(
                r#"
                UPDATE job_runs
                SET state = 'queued', queued_at = ?, updated_at = ?
                WHERE run_id = ? AND job_key = ? AND state = 'blocked'
                "#,
            )
            .bind(&now)
            .bind(&now)
            .bind(run_id.as_string())
            .bind(&job_key)
            .execute(&mut *tx)
            .await?;
            states.insert(job_key, JobRunState::Queued);
        }
        for job_key in tr.to_skip {
            sqlx::query(
                r#"
                UPDATE job_runs
                SET state = 'skipped', finished_at = ?, updated_at = ?
                WHERE run_id = ? AND job_key = ? AND state = 'blocked'
                "#,
            )
            .bind(&now)
            .bind(&now)
            .bind(run_id.as_string())
            .bind(&job_key)
            .execute(&mut *tx)
            .await?;
            states.insert(job_key, JobRunState::Skipped);
        }
    }

    let all_states: Vec<JobRunState> = states.values().copied().collect();
    let final_state = if !all_states.is_empty() && all_states.iter().all(JobRunState::is_terminal) {
        let terminal = compute_run_terminal_state(run_state == "cancelling", &all_states);
        sqlx::query(
            r#"
            UPDATE runs
            SET state = ?, finished_at = ?, updated_at = ?
            WHERE id = ? AND state IN ('queued', 'running', 'cancelling')
            "#,
        )
        .bind(terminal.as_str())
        .bind(&now)
        .bind(&now)
        .bind(run_id.as_string())
        .execute(&mut *tx)
        .await?;

        if let Some(key) = conc_key {
            let _ = promote_next_waiting_run(&mut tx, &key, max_parallel).await?;
        }
        terminal.as_str().to_string()
    } else {
        run_state
    };

    tx.commit().await?;
    Ok(Some(final_state))
}
