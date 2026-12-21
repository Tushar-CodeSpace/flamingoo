//! Ephemeral workspace lifecycle and path-traversal containment guards.

use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use crate::error::CoreError;
use crate::ids::{JobRunId, RunId};

/// Joins a relative path onto `root`, rejecting absolute paths and `..` traversal.
pub fn safe_join_contained(root: &Path, rel: &str) -> Result<PathBuf, CoreError> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(CoreError::validation(format!(
            "path '{rel}' must be relative"
        )));
    }
    let mut joined = root.to_path_buf();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => joined.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::validation(format!(
                    "path '{rel}' escapes workspace root"
                )));
            }
        }
    }
    if root.exists() && joined.exists() {
        let canon_root = std::fs::canonicalize(root)?;
        let canon_target = std::fs::canonicalize(&joined)?;
        if !canon_target.starts_with(&canon_root) {
            return Err(CoreError::validation(format!(
                "path '{rel}' resolves outside workspace root"
            )));
        }
    }
    Ok(joined)
}

#[derive(Debug, Clone)]
pub struct WorkspaceManager {
    root: PathBuf,
}

impl WorkspaceManager {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Creates a fresh mode-`0700` workspace directory for a job run.
    pub async fn create_job_workspace(
        &self,
        run_id: RunId,
        job_run_id: JobRunId,
    ) -> Result<PathBuf, CoreError> {
        let dir = self
            .root
            .join(run_id.as_string())
            .join(job_run_id.as_string());
        let dir_clone = dir.clone();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            std::fs::create_dir_all(&dir_clone)?;
            std::fs::set_permissions(&dir_clone, std::fs::Permissions::from_mode(0o700))?;
            let tmp = dir_clone.join(".tmp");
            std::fs::create_dir_all(&tmp)?;
            Ok(())
        })
        .await
        .map_err(|err| CoreError::Io(std::io::Error::other(err)))??;
        Ok(dir)
    }

    /// Removes a workspace directory if contained within `self.root`.
    pub async fn remove_workspace(&self, path: &Path) -> Result<(), CoreError> {
        let root = self.root.clone();
        let target = path.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            if !target.exists() {
                return Ok(());
            }
            let canon_root = std::fs::canonicalize(&root)?;
            let canon_target = std::fs::canonicalize(&target)?;
            if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
                return Err(CoreError::validation(
                    "refusing to delete directory outside workspace root",
                ));
            }
            std::fs::remove_dir_all(&canon_target)?;
            Ok(())
        })
        .await
        .map_err(|err| CoreError::Io(std::io::Error::other(err)))?
    }
}
