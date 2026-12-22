//! Canonical `flamingoo` workflow YAML schema.
//!
//! Every struct carries `#[serde(deny_unknown_fields)]` and must stay strictly
//! synchronized with `REQUIREMENTS.md` Section 5.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const MAX_YAML_BYTES: usize = 256 * 1024;
pub const MAX_DAG_JOBS: usize = 128;
pub const MAX_DAG_EDGES: usize = 512;
pub const DEFAULT_JOB_TIMEOUT_SECS: u64 = 3600;
pub const DEFAULT_STEP_TIMEOUT_SECS: u64 = 1800;
pub const DEFAULT_IMAGE_PULL_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_ARTIFACT_RETENTION_DAYS: u32 = 14;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineSpec {
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub on: TriggerConfig,
    #[serde(default)]
    pub concurrency: Option<ConcurrencySpec>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub jobs: BTreeMap<String, JobSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerConfig {
    #[serde(default)]
    pub manual: Option<ManualTriggerSpec>,
    #[serde(default)]
    pub schedule: Vec<ScheduleSpec>,
    #[serde(default)]
    pub webhook: Option<WebhookSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualTriggerSpec {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub inputs: BTreeMap<String, InputSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleSpec {
    pub cron: String,
    #[serde(default)]
    pub ref_name: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookSpec {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub branches: Vec<String>,
    #[serde(default = "default_pr_actions")]
    pub pull_request_actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConcurrencySpec {
    pub group: String,
    #[serde(default)]
    pub cancel_in_progress: bool,
    #[serde(default = "default_one")]
    pub max_parallel: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorKind {
    Shell,
    Docker,
}

impl ExecutorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Docker => "docker",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub runs_on: Vec<String>,
    #[serde(default)]
    pub executor: Option<ExecutorKind>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default = "default_image_pull_timeout")]
    pub image_pull_timeout_seconds: u64,
    #[serde(default)]
    pub needs: Vec<String>,
    /// Job outputs exposed to downstream jobs via `${{ needs.<job_id>.outputs.<key> }}`.
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    #[serde(rename = "if", default)]
    pub condition: Option<String>,
    #[serde(default = "default_job_timeout")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub artifacts: Option<ArtifactsSpec>,
    pub steps: Vec<StepSpec>,
}

impl JobSpec {
    /// Resolves effective runner labels applying documented `image`/`runs_on` defaults.
    pub fn effective_runs_on(&self) -> Vec<String> {
        if !self.runs_on.is_empty() {
            return self.runs_on.clone();
        }
        if self.image.is_some() || self.executor == Some(ExecutorKind::Docker) {
            vec![
                "self-hosted".to_string(),
                "linux".to_string(),
                "docker".to_string(),
            ]
        } else {
            vec![
                "self-hosted".to_string(),
                "linux".to_string(),
                "shell".to_string(),
            ]
        }
    }

    /// Resolves effective executor kind once validated.
    pub fn effective_executor(&self) -> ExecutorKind {
        if let Some(kind) = self.executor {
            return kind;
        }
        if self.image.is_some() || self.runs_on.iter().any(|l| l == "docker") {
            ExecutorKind::Docker
        } else {
            ExecutorKind::Shell
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactsSpec {
    #[serde(default)]
    pub download: Vec<ArtifactDownloadSpec>,
    #[serde(default)]
    pub upload: Vec<ArtifactUploadSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactDownloadSpec {
    pub name: String,
    pub from_job: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IfNoFilesFound {
    #[default]
    Warn,
    Error,
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactUploadSpec {
    pub name: String,
    pub paths: Vec<String>,
    #[serde(default = "default_artifact_retention")]
    pub retention_days: u32,
    #[serde(default)]
    pub if_no_files_found: IfNoFilesFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub run: Option<String>,
    /// Optional GitHub Actions-style module (`owner/repo@ref` or `./local/action`).
    #[serde(default)]
    pub uses: Option<String>,
    /// Input map passed to `uses:` actions as `INPUT_<UPPER_NAME>` environment variables.
    #[serde(default)]
    pub with: BTreeMap<String, String>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(rename = "if", default)]
    pub condition: Option<String>,
    #[serde(default = "default_step_timeout")]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub continue_on_error: bool,
}

fn default_true() -> bool {
    true
}

fn default_one() -> u32 {
    1
}

fn default_job_timeout() -> u64 {
    DEFAULT_JOB_TIMEOUT_SECS
}

fn default_step_timeout() -> Option<u64> {
    Some(DEFAULT_STEP_TIMEOUT_SECS)
}

fn default_image_pull_timeout() -> u64 {
    DEFAULT_IMAGE_PULL_TIMEOUT_SECS
}

fn default_artifact_retention() -> u32 {
    DEFAULT_ARTIFACT_RETENTION_DAYS
}

fn default_pr_actions() -> Vec<String> {
    vec![
        "opened".to_string(),
        "synchronize".to_string(),
        "reopened".to_string(),
    ]
}
