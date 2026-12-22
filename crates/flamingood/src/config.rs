//! TOML + environment configuration loader for `flamingood`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use flamingoo_core::CoreError;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub instance_id: String,
    pub bind_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
    pub ui_dist_dir: PathBuf,
    pub master_key_file: Option<PathBuf>,
    pub allow_embedded_shell: bool,
    pub scheduler: SchedulerConfig,
    pub retention: RetentionConfig,
    pub limits: LimitsConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SchedulerConfig {
    pub global_active_cap: u32,
    pub lease_ttl_secs: u64,
    pub heartbeat_offline_secs: u64,
    pub remote_lease_startup_grace_secs: u64,
    pub poll_timeout_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RetentionConfig {
    pub artifact_default_days: u32,
    pub log_default_days: u32,
    pub failed_workspace_hours: u64,
    pub max_storage_bytes: u64,
    pub janitor_interval_secs: u64,
    pub docker_image_prune_max_age_days: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct LimitsConfig {
    pub max_yaml_bytes: usize,
    pub max_webhook_bytes: usize,
    pub max_log_line_bytes: usize,
    pub max_job_log_bytes: u64,
    pub max_artifact_bytes: u64,
    pub max_extracted_bytes: u64,
    pub default_image_pull_timeout_secs: u64,
    pub cancel_grace_secs: u64,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            instance_id: "flamingoo-local".to_string(),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 8080)),
            data_dir: PathBuf::from("./data"),
            log_dir: PathBuf::from("./data/logs"),
            ui_dist_dir: PathBuf::from("./ui/dist"),
            master_key_file: None,
            allow_embedded_shell: false,
            scheduler: SchedulerConfig::default(),
            retention: RetentionConfig::default(),
            limits: LimitsConfig::default(),
        }
    }
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            global_active_cap: 4,
            lease_ttl_secs: 45,
            heartbeat_offline_secs: 30,
            remote_lease_startup_grace_secs: 60,
            poll_timeout_secs: 25,
        }
    }
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            artifact_default_days: 14,
            log_default_days: 30,
            failed_workspace_hours: 24,
            max_storage_bytes: 20 * 1024 * 1024 * 1024,
            janitor_interval_secs: 900,
            docker_image_prune_max_age_days: 14,
        }
    }
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_yaml_bytes: 256 * 1024,
            max_webhook_bytes: 5 * 1024 * 1024,
            max_log_line_bytes: 64 * 1024,
            max_job_log_bytes: 50 * 1024 * 1024,
            max_artifact_bytes: 250 * 1024 * 1024,
            max_extracted_bytes: 1024 * 1024 * 1024,
            default_image_pull_timeout_secs: 300,
            cancel_grace_secs: 5,
        }
    }
}

impl AppConfig {
    /// Loads TOML configuration if `path` exists; otherwise returns validated defaults.
    pub fn load(path: &Path) -> Result<Self, CoreError> {
        let mut cfg = if path.exists() {
            let raw = std::fs::read_to_string(path).map_err(|err| {
                CoreError::Io(std::io::Error::new(
                    err.kind(),
                    format!("failed to read config '{}': {err}", path.display()),
                ))
            })?;
            toml::from_str::<Self>(&raw)
                .map_err(|err| CoreError::validation(format!("invalid config TOML: {err}")))?
        } else {
            Self::default()
        };

        if let Ok(bind) = std::env::var("FLAMINGOO_BIND_ADDR") {
            cfg.bind_addr = bind.parse().map_err(|err| {
                CoreError::validation(format!("invalid FLAMINGOO_BIND_ADDR: {err}"))
            })?;
        }
        if let Ok(data_dir) = std::env::var("FLAMINGOO_DATA_DIR") {
            cfg.data_dir = PathBuf::from(data_dir);
            cfg.log_dir = cfg.data_dir.join("logs");
        }
        if let Ok(key_file) = std::env::var("FLAMINGOO_MASTER_KEY_FILE") {
            cfg.master_key_file = Some(PathBuf::from(key_file));
        }

        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.scheduler.global_active_cap == 0 {
            return Err(CoreError::validation(
                "scheduler.global_active_cap must be >= 1",
            ));
        }
        if self.scheduler.lease_ttl_secs < 10 {
            return Err(CoreError::validation(
                "scheduler.lease_ttl_secs must be >= 10",
            ));
        }
        if self.limits.max_log_line_bytes == 0 || self.limits.max_job_log_bytes == 0 {
            return Err(CoreError::validation("log limits must be >= 1"));
        }
        Ok(())
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("flamingoo.db")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.data_dir.join("flamingood.lock")
    }

    pub fn workspaces_dir(&self) -> PathBuf {
        self.data_dir.join("workspaces")
    }

    pub fn artifacts_dir(&self) -> PathBuf {
        self.data_dir.join("artifacts")
    }
}
