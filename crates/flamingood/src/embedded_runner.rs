//! Opt-in embedded local runner loop (`--allow-embedded-shell`).
//! Shares controller UID and has zero secret isolation; use `flamingoo-agent.service` in production.

use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use flamingoo_core::ids::RunnerId;
use flamingoo_core::runner::{LocalShellRunner, Runner, RunnerContext, RuntimeHandle};
use flamingoo_core::storage::now_iso;
use flamingoo_core::storage::repo_runners::{register_runner, NewRunner};
use flamingoo_core::storage::Database;
use flamingoo_core::workspace::{LogWriter, WorkspaceManager};

use crate::config::AppConfig;
use crate::dispatcher::{advance_run_after_job_change, DispatcherHandle};
use crate::events::EventHub;

pub fn spawn_embedded_runner(
    db: Database,
    dispatcher: DispatcherHandle,
    events: EventHub,
    config: AppConfig,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let runner_name = format!("{}-embedded", config.instance_id);
        let runner_id = match ensure_embedded_runner(&db, &runner_name).await {
            Ok(id) => id,
            Err(err) => {
                tracing::error!(error = %err, "failed to register embedded runner");
                return;
            }
        };

        let shell = LocalShellRunner::new(vec![
            "self-hosted".to_string(),
            "linux".to_string(),
            "shell".to_string(),
        ]);
        let ws_mgr = WorkspaceManager::new(config.workspaces_dir());
        let wake = dispatcher.wake_handle();

        loop {
            if cancel.is_cancelled() {
                break;
            }
            match dispatcher.lease_next(runner_id, 1).await {
                Ok(mut jobs) if !jobs.is_empty() => {
                    let payload = jobs.remove(0);
                    let db_c = db.clone();
                    let events_c = events.clone();
                    let dispatcher_c = dispatcher.clone();
                    let shell_c = shell.clone();
                    let ws_c = ws_mgr.clone();
                    let cfg_c = config.clone();
                    let cancel_c = cancel.clone();

                    tokio::spawn(async move {
                        let jid = payload.job.job_run_id;
                        let rid = payload.job.run_id;
                        let log_rel = format!("{rid}/{jid}.log.ndjson");
                        let log_path = cfg_c.log_dir.join(&log_rel);
                        let ws_dir = match ws_c.create_job_workspace(rid, jid).await {
                            Ok(p) => p,
                            Err(err) => {
                                tracing::error!(job_run_id = %jid, error = %err, "workspace create failed");
                                return;
                            }
                        };

                        let now = now_iso();
                        let _ = sqlx::query(
                            "UPDATE job_runs SET state = 'running', workspace_path = ?, log_file_path = ?, started_at = ?, updated_at = ? WHERE id = ? AND state = 'assigned'",
                        )
                        .bind(ws_dir.to_string_lossy().as_ref())
                        .bind(&log_rel)
                        .bind(&now)
                        .bind(&now)
                        .bind(jid.as_string())
                        .execute(db_c.writer())
                        .await;

                        let (log_tx, mut log_rx) =
                            mpsc::channel::<flamingoo_core::workspace::LogEntry>(256);
                        let (handle_tx, mut handle_rx) = mpsc::channel(4);
                        let db_h = db_c.clone();
                        let jid_h = jid;
                        tokio::spawn(async move {
                            while let Some(handle) = handle_rx.recv().await {
                                if let RuntimeHandle::Process {
                                    pid,
                                    pgid,
                                    start_ticks,
                                } = handle
                                {
                                    let _ = sqlx::query(
                                        "UPDATE job_runs SET runtime_pid = ?, runtime_pgid = ?, runtime_start_ticks = ? WHERE id = ?",
                                    )
                                    .bind(i64::from(pid))
                                    .bind(i64::from(pgid))
                                    .bind(start_ticks as i64)
                                    .bind(jid_h.as_string())
                                    .execute(db_h.writer())
                                    .await;
                                }
                            }
                        });

                        let log_path_w = log_path.clone();
                        let events_w = events_c.clone();
                        let max_line = cfg_c.limits.max_log_line_bytes;
                        let max_job = cfg_c.limits.max_job_log_bytes;
                        let writer_task = tokio::task::spawn_blocking(move || {
                            let mut writer = LogWriter::open(log_path_w, max_line, max_job).ok();
                            while let Some(entry) = log_rx.blocking_recv() {
                                let seq = entry.seq;
                                if let Some(w) = writer.as_mut() {
                                    let _ = w.append(entry);
                                }
                                events_w.notify_log_appended(jid, seq);
                            }
                            if let Some(w) = writer.as_mut() {
                                let _ = w.flush();
                                w.last_accepted_seq()
                            } else {
                                0
                            }
                        });

                        let ctx = RunnerContext {
                            instance_id: cfg_c.instance_id.clone(),
                            leased_job: payload.job,
                            workspace_dir: ws_dir.clone(),
                            artifact_download_dir: ws_dir.join(".artifacts"),
                            decrypted_secrets: payload.secrets,
                            log_tx,
                            cancel: cancel_c.child_token(),
                            grace_period_secs: cfg_c.limits.cancel_grace_secs,
                            max_job_log_bytes: cfg_c.limits.max_job_log_bytes,
                            handle_reporter: handle_tx,
                        };

                        let report = shell_c.execute(ctx).await;
                        let last_seq = writer_task.await.unwrap_or(0);
                        let done_at = now_iso();
                        if let Ok(rep) = report {
                            let outputs_json = serde_json::to_string(&rep.outputs)
                                .unwrap_or_else(|_| "{}".to_string());
                            let _ = sqlx::query(
                                "UPDATE job_runs SET state = ?, exit_code = ?, failure_reason = ?, outputs_json = ?, log_last_seq = ?, finished_at = ?, updated_at = ? WHERE id = ?",
                            )
                            .bind(rep.final_state.as_str())
                            .bind(rep.exit_code.map(i64::from))
                            .bind(rep.failure_reason.as_deref())
                            .bind(&outputs_json)
                            .bind(last_seq as i64)
                            .bind(&done_at)
                            .bind(&done_at)
                            .bind(jid.as_string())
                            .execute(db_c.writer())
                            .await;
                        }
                        events_c.remove_job(jid);
                        let _ = advance_run_after_job_change(&db_c, rid).await;
                        dispatcher_c.refresh_and_wake().await;
                    });
                }
                _ => {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = wake.notified() => {}
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    }
                }
            }
        }
    });
}

async fn ensure_embedded_runner(
    db: &Database,
    name: &str,
) -> Result<RunnerId, flamingoo_core::CoreError> {
    let existing: Option<String> = sqlx::query_scalar("SELECT id FROM runners WHERE name = ?")
        .bind(name)
        .fetch_optional(db.reader())
        .await?;
    if let Some(id_str) = existing {
        return id_str.parse();
    }
    let id = RunnerId::new();
    let execs = vec!["shell".to_string()];
    let labels = vec![
        "self-hosted".to_string(),
        "linux".to_string(),
        "shell".to_string(),
    ];
    register_runner(
        db.writer(),
        NewRunner {
            id,
            name,
            is_embedded: true,
            executor_kinds: &execs,
            labels: &labels,
            max_concurrency: 2,
            token_hash: None,
            version: env!("CARGO_PKG_VERSION"),
        },
    )
    .await?;
    Ok(id)
}
