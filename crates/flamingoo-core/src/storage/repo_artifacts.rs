//! Artifact metadata repository and lease-scoped download authorization.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::error::CoreError;
use crate::ids::{ArtifactId, JobRunId, RunId, RunnerId};
use crate::pipeline::schema::JobSpec;
use crate::storage::now_iso;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub id: String,
    pub run_id: String,
    pub job_run_id: String,
    pub name: String,
    pub storage_rel_path: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub file_count: i64,
    pub expires_at: String,
    pub deleted_at: Option<String>,
    pub created_at: String,
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_artifact(
    pool: &SqlitePool,
    id: ArtifactId,
    run_id: RunId,
    job_run_id: JobRunId,
    name: &str,
    storage_rel_path: &str,
    sha256: &str,
    size_bytes: u64,
    file_count: u64,
    expires_at: &str,
) -> Result<(), CoreError> {
    let now = now_iso();
    sqlx::query(
        r#"
        INSERT INTO artifacts
            (id, run_id, job_run_id, name, storage_rel_path, sha256, size_bytes, file_count, expires_at, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(run_id.as_string())
    .bind(job_run_id.as_string())
    .bind(name)
    .bind(storage_rel_path)
    .bind(sha256)
    .bind(size_bytes as i64)
    .bind(file_count as i64)
    .bind(expires_at)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Checks whether `runner_id` currently holds an active lease in the same `run_id`
/// whose `JobSpec.artifacts.download` explicitly declares `(source_job_key, artifact_name)`.
pub async fn is_runner_authorized_for_artifact(
    pool: &SqlitePool,
    runner_id: RunnerId,
    artifact_id: ArtifactId,
) -> Result<bool, CoreError> {
    let art: Option<(String, String, String)> = sqlx::query_as(
        r#"
        SELECT a.run_id, a.name, jr.job_key
        FROM artifacts a
        JOIN job_runs jr ON jr.id = a.job_run_id
        WHERE a.id = ? AND a.deleted_at IS NULL
        "#,
    )
    .bind(artifact_id.as_string())
    .fetch_optional(pool)
    .await?;

    let Some((run_id, artifact_name, from_job_key)) = art else {
        return Ok(false);
    };

    let def_json: Option<String> = sqlx::query_scalar(
        r#"
        SELECT pv.definition_json
        FROM runs r
        JOIN pipeline_versions pv
          ON pv.pipeline_id = r.pipeline_id AND pv.version = r.pipeline_version
        WHERE r.id = ?
        "#,
    )
    .bind(&run_id)
    .fetch_optional(pool)
    .await?;
    let Some(def_json) = def_json else {
        return Ok(false);
    };
    let spec: crate::pipeline::PipelineSpec = serde_json::from_str(&def_json)?;

    let active_keys: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT job_key FROM job_runs
        WHERE run_id = ? AND runner_id = ? AND state IN ('assigned', 'running')
        "#,
    )
    .bind(&run_id)
    .bind(runner_id.as_string())
    .fetch_all(pool)
    .await?;

    Ok(active_keys.iter().any(|job_key| {
        spec.jobs.get(job_key).is_some_and(|job: &JobSpec| {
            job.artifacts.as_ref().is_some_and(|a| {
                a.download
                    .iter()
                    .any(|dl| dl.name == artifact_name && dl.from_job == from_job_key)
            })
        })
    }))
}
