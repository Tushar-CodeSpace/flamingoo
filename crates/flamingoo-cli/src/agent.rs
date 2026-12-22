//! Outbound long-polling worker agent (`flamingoo-cli agent`).
//!
//! Heartbeats execute on an independent background task decoupled from step execution
//! and artifact uploads so active leases never expire during long uploads.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use flamingoo_core::error::CoreError;
use flamingoo_core::queue::LeasedJob;
use flamingoo_core::runner::{LocalShellRunner, Runner, RunnerContext};
use flamingoo_core::workspace::WorkspaceManager;

use crate::client::ApiClient;

pub struct AgentConfig {
    pub server_url: String,
    pub token: Zeroizing<String>,
    pub runner_id: Option<String>,
    pub workspace_root: PathBuf,
    pub concurrency: usize,
}

pub async fn run_agent(cfg: AgentConfig) -> Result<(), CoreError> {
    let client = ApiClient::new(&cfg.server_url, Some(cfg.token.as_str().to_string()));
    let runner_id = match cfg.runner_id {
        Some(id) if !id.is_empty() => id,
        _ => {
            let me = client.get_json("/api/v1/runners/self").await?;
            me.get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Executor("missing runner id in /runners/self".to_string())
                })?
                .to_string()
        }
    };

    tracing::info!(runner_id = %runner_id, server = %cfg.server_url, "flamingoo agent starting");
    let cancel = CancellationToken::new();
    let active_jobs: Arc<Mutex<HashMap<String, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));

    // Independent background heartbeat task.
    let hb_client = client.clone();
    let hb_rid = runner_id.clone();
    let hb_active = Arc::clone(&active_jobs);
    let hb_cancel = cancel.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(10));
        loop {
            tokio::select! {
                _ = hb_cancel.cancelled() => break,
                _ = ticker.tick() => {
                    let ids: Vec<String> = hb_active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .keys()
                        .cloned()
                        .collect();
                    match hb_client
                        .post_json(
                            &format!("/api/v1/runners/{hb_rid}/heartbeat"),
                            Some(json!({ "active_job_ids": ids })),
                        )
                        .await
                    {
                        Ok(resp) => {
                            if let Some(cancel_list) = resp.get("cancel_job_ids").and_then(Value::as_array) {
                                let guard = hb_active.lock().unwrap_or_else(|e| e.into_inner());
                                for cid in cancel_list.iter().filter_map(Value::as_str) {
                                    if let Some(tok) = guard.get(cid) {
                                        tok.cancel();
                                    }
                                }
                            }
                        }
                        Err(err) => tracing::warn!(error = %err, "agent heartbeat failed"),
                    }
                }
            }
        }
    });

    let shell = LocalShellRunner::new(vec![
        "self-hosted".to_string(),
        "linux".to_string(),
        "shell".to_string(),
    ]);
    let ws_mgr = WorkspaceManager::new(cfg.workspace_root);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = shutdown_signal() => {
                tracing::info!("agent shutdown signal received");
                cancel.cancel();
                break;
            }
            res = async {
                let busy = active_jobs.lock().unwrap_or_else(|e| e.into_inner()).len();
                if busy >= cfg.concurrency {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    return Ok::<Value, CoreError>(json!({ "jobs": [] }));
                }
                let free = (cfg.concurrency - busy) as u32;
                client
                    .post_json(
                        &format!("/api/v1/runners/{runner_id}/poll"),
                        Some(json!({ "available_slots": free })),
                    )
                    .await
            } => {
                match res {
                    Ok(resp) => {
                        if let Some(arr) = resp.get("jobs").and_then(Value::as_array) {
                            for item in arr {
                                let Ok(job) = serde_json::from_value::<LeasedJob>(item["job"].clone()) else {
                                    continue;
                                };
                                let mut secrets = BTreeMap::new();
                                if let Some(sec_obj) = item.get("secrets").and_then(Value::as_object) {
                                    for (k, v) in sec_obj {
                                        if let Some(s) = v.as_str() {
                                            secrets.insert(k.clone(), Zeroizing::new(s.to_string()));
                                        }
                                    }
                                }

                                let job_cancel = cancel.child_token();
                                let jid_str = job.job_run_id.as_string();
                                active_jobs
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(jid_str.clone(), job_cancel.clone());

                                let client_j = client.clone();
                                let shell_j = shell.clone();
                                let ws_j = ws_mgr.clone();
                                let active_j = Arc::clone(&active_jobs);

                                tokio::spawn(async move {
                                    let lease_token = job.lease_token.clone();
                                    let ws_dir = match ws_j
                                        .create_job_workspace(job.run_id, job.job_run_id)
                                        .await
                                    {
                                        Ok(dir) => dir,
                                        Err(err) => {
                                            tracing::error!(
                                                job_run_id = %jid_str,
                                                error = %err,
                                                "failed to create job workspace"
                                            );
                                            active_j
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .remove(&jid_str);
                                            return;
                                        }
                                    };
                                    let (log_tx, mut log_rx) = mpsc::channel(256);
                                    let (handle_tx, _handle_rx) = mpsc::channel(4);

                                    let log_client = client_j.clone();
                                    let log_jid = jid_str.clone();
                                    let log_lease = lease_token.clone();
                                    let log_task = tokio::spawn(async move {
                                        let mut batch = Vec::with_capacity(100);
                                        while let Some(ev) = log_rx.recv().await {
                                            batch.push(ev);
                                            if batch.len() >= 100 {
                                                if let Err(err) = log_client
                                                    .post_json(
                                                        &format!("/api/v1/job-runs/{log_jid}/logs"),
                                                        Some(json!({ "lease_token": log_lease, "events": batch })),
                                                    )
                                                    .await
                                                {
                                                    tracing::warn!(
                                                        job_run_id = %log_jid,
                                                        error = %err,
                                                        "failed to upload log batch"
                                                    );
                                                }
                                                batch.clear();
                                            }
                                        }
                                        if !batch.is_empty() {
                                            if let Err(err) = log_client
                                                .post_json(
                                                    &format!("/api/v1/job-runs/{log_jid}/logs"),
                                                    Some(json!({ "lease_token": log_lease, "events": batch })),
                                                )
                                                .await
                                            {
                                                tracing::warn!(
                                                    job_run_id = %log_jid,
                                                    error = %err,
                                                    "failed to upload final log batch"
                                                );
                                            }
                                        }
                                    });

                                    let ctx = RunnerContext {
                                        instance_id: "agent".to_string(),
                                        leased_job: job,
                                        workspace_dir: ws_dir.clone(),
                                        artifact_download_dir: ws_dir.join(".artifacts"),
                                        decrypted_secrets: secrets,
                                        log_tx,
                                        cancel: job_cancel,
                                        grace_period_secs: 5,
                                        max_job_log_bytes: 50 * 1024 * 1024,
                                        handle_reporter: handle_tx,
                                    };
                                    let report = shell_j.execute(ctx).await;
                                    if let Err(err) = log_task.await {
                                        tracing::warn!(
                                            job_run_id = %jid_str,
                                            error = %err,
                                            "log uploader task join failed"
                                        );
                                    }

                                    match report {
                                        Ok(rep) => {
                                            if let Err(err) = client_j
                                                .post_json(
                                                    &format!("/api/v1/job-runs/{jid_str}/complete"),
                                                    Some(json!({ "lease_token": lease_token, "report": rep })),
                                                )
                                                .await
                                            {
                                                tracing::error!(
                                                    job_run_id = %jid_str,
                                                    error = %err,
                                                    "failed to report job completion"
                                                );
                                            }
                                        }
                                        Err(err) => {
                                            tracing::error!(
                                                job_run_id = %jid_str,
                                                error = %err,
                                                "job execution failed before completion report"
                                            );
                                        }
                                    }
                                    if let Err(err) = ws_j.remove_workspace(&ws_dir).await {
                                        tracing::warn!(
                                            job_run_id = %jid_str,
                                            path = %ws_dir.display(),
                                            error = %err,
                                            "failed to clean up job workspace"
                                        );
                                    }
                                    active_j
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .remove(&jid_str);
                                });
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "poll failed; backing off");
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                }
            }
        }
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %err, "failed to listen for ctrl-c");
        }
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
