//! Real-time notification hub for SSE control-plane events and per-job log tailing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Notify};

use flamingoo_core::ids::JobRunId;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlEvent {
    pub event_type: String,
    pub resource_id: String,
    pub state: Option<String>,
    pub detail: serde_json::Value,
}

#[derive(Clone)]
pub struct EventHub {
    control_tx: broadcast::Sender<ControlEvent>,
    job_notifiers: Arc<Mutex<HashMap<JobRunId, Arc<Notify>>>>,
    log_watermarks: Arc<Mutex<HashMap<JobRunId, u64>>>,
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHub {
    pub fn new() -> Self {
        let (control_tx, _) = broadcast::channel(512);
        Self {
            control_tx,
            job_notifiers: Arc::new(Mutex::new(HashMap::new())),
            log_watermarks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn subscribe_control(&self) -> broadcast::Receiver<ControlEvent> {
        self.control_tx.subscribe()
    }

    pub fn publish_control(&self, event: ControlEvent) {
        let _ = self.control_tx.send(event);
    }

    /// Returns the per-job `Notify` handle used by file-tailing SSE streams.
    pub fn job_notifier(&self, job_run_id: JobRunId) -> Arc<Notify> {
        let mut guard = self.job_notifiers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(job_run_id)
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    /// Records the latest accepted log sequence in memory and wakes waiting SSE tailers.
    pub fn notify_log_appended(&self, job_run_id: JobRunId, last_seq: u64) {
        {
            let mut wm = self
                .log_watermarks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = wm.entry(job_run_id).or_insert(0);
            if last_seq > *entry {
                *entry = last_seq;
            }
        }
        let notifier = self.job_notifier(job_run_id);
        notifier.notify_waiters();
    }

    pub fn get_log_watermark(&self, job_run_id: JobRunId) -> Option<u64> {
        self.log_watermarks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&job_run_id)
            .copied()
    }

    /// Snapshots and clears completed job entries after flushing watermarks to SQLite.
    pub fn remove_job(&self, job_run_id: JobRunId) -> Option<u64> {
        let notifier = self
            .job_notifiers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&job_run_id);
        if let Some(n) = notifier {
            n.notify_waiters();
        }
        self.log_watermarks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&job_run_id)
    }

    pub fn active_watermarks(&self) -> Vec<(JobRunId, u64)> {
        self.log_watermarks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (*k, *v))
            .collect()
    }
}
