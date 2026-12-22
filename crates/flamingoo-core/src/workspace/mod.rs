//! Ephemeral workspace management, safe tar.gz artifacts, and indexed NDJSON logs.

pub mod artifacts;
pub mod logs;
pub mod manager;

pub use artifacts::{
    archive_workspace_paths, extract_artifact_tar, validate_artifact_tar, ArchiveMeta,
};
pub use logs::{LogEntry, LogReader, LogStream, LogWriter, MAX_JOB_LOG_BYTES, MAX_LOG_LINE_BYTES};
pub use manager::{safe_join_contained, WorkspaceManager};
