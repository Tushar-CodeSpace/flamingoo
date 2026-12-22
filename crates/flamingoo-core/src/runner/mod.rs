//! Job executor trait and implementations (`LocalShell`, `DockerContainer`).

pub mod docker;
pub mod shell;

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::error::CoreError;
use crate::queue::LeasedJob;
use crate::state::{JobRunState, StepRunState};
use crate::workspace::LogEntry;

pub use docker::DockerContainerRunner;
pub use shell::{kill_process_group, read_proc_start_ticks, LocalShellRunner};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerKind {
    LocalShell,
    DockerContainer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RuntimeHandle {
    Process {
        pid: i32,
        pgid: i32,
        start_ticks: u64,
    },
    Container {
        container_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepOutcome {
    pub step_id: String,
    pub state: StepRunState,
    pub exit_code: Option<i32>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub log_start_seq: u64,
    pub log_end_seq: u64,
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobExecutionReport {
    pub final_state: JobRunState,
    pub exit_code: Option<i32>,
    pub failure_reason: Option<String>,
    pub steps: Vec<StepOutcome>,
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
}

/// Execution context for a leased job.
/// Deliberately omits `#[derive(Debug)]` so decrypted secrets cannot leak via `{:?}`.
#[derive(Clone)]
pub struct RunnerContext {
    pub instance_id: String,
    pub leased_job: LeasedJob,
    pub workspace_dir: PathBuf,
    pub artifact_download_dir: PathBuf,
    pub decrypted_secrets: BTreeMap<String, Zeroizing<String>>,
    pub log_tx: mpsc::Sender<LogEntry>,
    pub cancel: CancellationToken,
    pub grace_period_secs: u64,
    pub max_job_log_bytes: u64,
    pub handle_reporter: mpsc::Sender<RuntimeHandle>,
}

#[async_trait]
pub trait Runner: Send + Sync {
    fn kind(&self) -> RunnerKind;
    fn capabilities(&self) -> &[String];
    async fn execute(&self, ctx: RunnerContext) -> Result<JobExecutionReport, CoreError>;
    async fn force_cleanup(&self, handle: &RuntimeHandle, grace_secs: u64)
        -> Result<(), CoreError>;
}
