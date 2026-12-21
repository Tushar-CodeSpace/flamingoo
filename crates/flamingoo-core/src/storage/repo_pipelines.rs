//! Pipelines, immutable `pipeline_versions`, and `triggers` repository.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::error::CoreError;
use crate::ids::PipelineId;
use crate::pipeline::{DagPlan, ParsedPipeline};
use crate::storage::now_iso;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineRecord {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub enabled: bool,
    pub current_version: i64,
    pub next_run_number: i64,
    pub concurrency_group: Option<String>,
    pub cancel_in_progress: bool,
    pub max_parallel: i64,
    pub created_at: String,
    pub updated_at: String,
}

pub async fn create_pipeline(
    pool: &SqlitePool,
    id: PipelineId,
    slug: &str,
    yaml_source: &str,
    parsed: &ParsedPipeline,
    dag: &DagPlan,
    enabled: bool,
) -> Result<PipelineRecord, CoreError> {
    let now = now_iso();
    let dag_json = serde_json::to_string(dag)?;
    let (group, cancel_in_progress, max_parallel) = match &parsed.spec.concurrency {
        Some(c) => (
            Some(c.group.as_str()),
            c.cancel_in_progress,
            i64::from(c.max_parallel),
        ),
        None => (None, false, 1),
    };

    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"
        INSERT INTO pipelines
            (id, slug, name, description, enabled, current_version, next_run_number,
             concurrency_group, cancel_in_progress, max_parallel, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, 1, 1, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(slug)
    .bind(&parsed.spec.name)
    .bind(parsed.spec.description.as_deref())
    .bind(i64::from(enabled))
    .bind(group)
    .bind(i64::from(cancel_in_progress))
    .bind(max_parallel)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        r#"
        INSERT INTO pipeline_versions
            (pipeline_id, version, yaml_source, definition_json, dag_plan_json, content_hash, created_at)
        VALUES (?, 1, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(yaml_source)
    .bind(&parsed.canonical_json)
    .bind(&dag_json)
    .bind(&parsed.content_hash)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(PipelineRecord {
        id: id.as_string(),
        slug: slug.to_string(),
        name: parsed.spec.name.clone(),
        description: parsed.spec.description.clone(),
        enabled,
        current_version: 1,
        next_run_number: 1,
        concurrency_group: group.map(str::to_string),
        cancel_in_progress,
        max_parallel,
        created_at: now.clone(),
        updated_at: now,
    })
}

pub async fn get_pipeline_version_json(
    pool: &SqlitePool,
    pipeline_id: PipelineId,
    version: i64,
) -> Result<(String, String), CoreError> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT definition_json, dag_plan_json FROM pipeline_versions WHERE pipeline_id = ? AND version = ?",
    )
    .bind(pipeline_id.as_string())
    .bind(version)
    .fetch_optional(pool)
    .await?;
    row.ok_or_else(|| CoreError::NotFound(format!("pipeline version {pipeline_id}@{version}")))
}
