//! Pipeline CRUD, validation, versioning, and trigger management endpoints.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::{PipelineId, TriggerId};
use flamingoo_core::pipeline::{
    normalize_cron_expr, DagPlanner, KahnDagPlanner, PipelineParser, SerdeYamlParser,
};
use flamingoo_core::storage::now_iso;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};

use crate::api::{ApiError, AppState};
use crate::auth::AuthPrincipal;

#[derive(Debug, Deserialize)]
pub struct ValidateReq {
    pub yaml_source: String,
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreatePipelineReq {
    pub slug: String,
    pub yaml_source: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePipelineReq {
    pub yaml_source: String,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct PatchEnabledReq {
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct DeleteQuery {
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateTriggerReq {
    pub enabled: Option<bool>,
    pub secret_id: Option<String>,
    pub webhook_events: Option<Vec<String>>,
    pub branch_globs: Option<Vec<String>>,
    pub cron_expr: Option<String>,
    pub ref_name: Option<String>,
}

fn default_true() -> bool {
    true
}

fn user_name(p: AuthPrincipal) -> String {
    match p {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { runner_id } => format!("runner:{runner_id}"),
    }
}

pub async fn validate(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Json(req): Json<ValidateReq>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let parsed = SerdeYamlParser.parse(&req.yaml_source)?;
    let dag = KahnDagPlanner.plan(&parsed.spec)?;
    Ok(Json(json!({
        "valid": true,
        "content_hash": parsed.content_hash,
        "dag_plan": dag,
        "warnings": parsed.warnings,
    })))
}

pub async fn list(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let enabled_filter = q.enabled.map(i64::from);
    let rows: Vec<(
        String,
        String,
        String,
        Option<String>,
        i64,
        i64,
        String,
        String,
    )> = sqlx::query_as(
        r#"
            SELECT id, slug, name, description, enabled, current_version, created_at, updated_at
            FROM pipelines
            WHERE (? IS NULL OR enabled = ?)
            ORDER BY slug ASC
            "#,
    )
    .bind(enabled_filter)
    .bind(enabled_filter)
    .fetch_all(state.db.reader())
    .await?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0,
                "slug": r.1,
                "name": r.2,
                "description": r.3,
                "enabled": r.4 != 0,
                "current_version": r.5,
                "created_at": r.6,
                "updated_at": r.7,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn resolve_pipeline_id(
    state: &AppState,
    id_or_slug: &str,
) -> Result<PipelineId, CoreError> {
    let found: Option<String> =
        sqlx::query_scalar("SELECT id FROM pipelines WHERE id = ? OR slug = ?")
            .bind(id_or_slug)
            .bind(id_or_slug)
            .fetch_optional(state.db.reader())
            .await?;
    match found {
        Some(s) => s.parse(),
        None => Err(CoreError::NotFound(format!("pipeline '{id_or_slug}'"))),
    }
}

pub async fn create(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Json(req): Json<CreatePipelineReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = user_name(state.auth.authenticate_user(&method, &headers).await?);
    let parsed = SerdeYamlParser.parse(&req.yaml_source)?;
    let dag = KahnDagPlanner.plan(&parsed.spec)?;
    let id = PipelineId::new();
    let now = now_iso();
    let dag_json = serde_json::to_string(&dag)?;
    let (group, cancel_in_progress, max_parallel) = match &parsed.spec.concurrency {
        Some(c) => (
            Some(c.group.clone()),
            c.cancel_in_progress,
            i64::from(c.max_parallel),
        ),
        None => (None, false, 1),
    };

    let mut tx = state.db.writer().begin().await?;
    sqlx::query(
        r#"
        INSERT INTO pipelines
            (id, slug, name, description, enabled, current_version, next_run_number,
             concurrency_group, cancel_in_progress, max_parallel, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, 1, 1, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(&req.slug)
    .bind(&parsed.spec.name)
    .bind(parsed.spec.description.as_deref())
    .bind(i64::from(req.enabled))
    .bind(group.as_deref())
    .bind(i64::from(cancel_in_progress))
    .bind(max_parallel)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await
    .map_err(|err| CoreError::Conflict(format!("failed to create pipeline: {err}")))?;

    sqlx::query(
        r#"
        INSERT INTO pipeline_versions
            (pipeline_id, version, yaml_source, definition_json, dag_plan_json, content_hash, created_at)
        VALUES (?, 1, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(&req.yaml_source)
    .bind(&parsed.canonical_json)
    .bind(&dag_json)
    .bind(&parsed.content_hash)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    // Sync declared triggers.
    sync_triggers(&mut tx, id, &parsed.spec, &now).await?;
    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "pipeline.created",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("pipeline"),
            resource_id: Some(&id.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "slug": req.slug, "version": 1 }).to_string(),
        },
    )
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(get_detail_json(&state, id).await?),
    ))
}

async fn sync_triggers(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    pipeline_id: PipelineId,
    spec: &flamingoo_core::pipeline::PipelineSpec,
    now: &str,
) -> Result<(), CoreError> {
    if let Some(manual) = &spec.on.manual {
        let tid = TriggerId::new();
        sqlx::query(
            r#"
            INSERT INTO triggers (id, pipeline_id, kind, enabled, created_at, updated_at)
            VALUES (?, ?, 'manual', ?, ?, ?)
            "#,
        )
        .bind(tid.as_string())
        .bind(pipeline_id.as_string())
        .bind(i64::from(manual.enabled))
        .bind(now)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    for sched in &spec.on.schedule {
        let tid = TriggerId::new();
        let norm = normalize_cron_expr(&sched.cron)?;
        sqlx::query(
            r#"
            INSERT INTO triggers (id, pipeline_id, kind, enabled, cron_expr, ref_name, created_at, updated_at)
            VALUES (?, ?, 'cron', ?, ?, ?, ?, ?)
            "#,
        )
        .bind(tid.as_string())
        .bind(pipeline_id.as_string())
        .bind(i64::from(sched.enabled))
        .bind(&norm)
        .bind(sched.ref_name.as_deref())
        .bind(now)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    if let Some(wh) = &spec.on.webhook {
        let tid = TriggerId::new();
        let events_json = serde_json::to_string(&wh.events)?;
        let branches_json = serde_json::to_string(&wh.branches)?;
        sqlx::query(
            r#"
            INSERT INTO triggers
                (id, pipeline_id, kind, enabled, webhook_events_json, branch_globs_json, created_at, updated_at)
            VALUES (?, ?, 'webhook', ?, ?, ?, ?, ?)
            "#,
        )
        .bind(tid.as_string())
        .bind(pipeline_id.as_string())
        .bind(i64::from(wh.enabled))
        .bind(events_json)
        .bind(branches_json)
        .bind(now)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn get_detail_json(state: &AppState, id: PipelineId) -> Result<Value, CoreError> {
    let row: (
        String,
        String,
        String,
        Option<String>,
        i64,
        i64,
        Option<String>,
        i64,
        i64,
        String,
        String,
    ) = sqlx::query_as(
        r#"
            SELECT id, slug, name, description, enabled, current_version,
                   concurrency_group, cancel_in_progress, max_parallel, created_at, updated_at
            FROM pipelines WHERE id = ?
            "#,
    )
    .bind(id.as_string())
    .fetch_one(state.db.reader())
    .await?;
    let ver: (String, String, String) = sqlx::query_as(
        "SELECT yaml_source, dag_plan_json, content_hash FROM pipeline_versions WHERE pipeline_id = ? AND version = ?",
    )
    .bind(id.as_string())
    .bind(row.5)
    .fetch_one(state.db.reader())
    .await?;

    let dag: Value = serde_json::from_str(&ver.1)?;
    Ok(json!({
        "id": row.0,
        "slug": row.1,
        "name": row.2,
        "description": row.3,
        "enabled": row.4 != 0,
        "current_version": row.5,
        "concurrency_group": row.6,
        "cancel_in_progress": row.7 != 0,
        "max_parallel": row.8,
        "yaml_source": ver.0,
        "dag_plan": dag,
        "content_hash": ver.2,
        "created_at": row.9,
        "updated_at": row.10,
    }))
}

pub async fn get_one(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(id_or_slug): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let id = resolve_pipeline_id(&state, &id_or_slug).await?;
    Ok(Json(get_detail_json(&state, id).await?))
}

pub async fn update(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(id_or_slug): Path<String>,
    Json(req): Json<UpdatePipelineReq>,
) -> Result<Json<Value>, ApiError> {
    let actor = user_name(state.auth.authenticate_user(&method, &headers).await?);
    let id = resolve_pipeline_id(&state, &id_or_slug).await?;
    let parsed = SerdeYamlParser.parse(&req.yaml_source)?;
    let dag = KahnDagPlanner.plan(&parsed.spec)?;
    let dag_json = serde_json::to_string(&dag)?;
    let now = now_iso();
    let (group, cancel_in_progress, max_parallel) = match &parsed.spec.concurrency {
        Some(c) => (
            Some(c.group.clone()),
            c.cancel_in_progress,
            i64::from(c.max_parallel),
        ),
        None => (None, false, 1),
    };

    let mut tx = state.db.writer().begin().await?;
    let cur_ver: i64 = sqlx::query_scalar("SELECT current_version FROM pipelines WHERE id = ?")
        .bind(id.as_string())
        .fetch_one(&mut *tx)
        .await?;
    let next_ver = cur_ver + 1;

    sqlx::query(
        r#"
        INSERT INTO pipeline_versions
            (pipeline_id, version, yaml_source, definition_json, dag_plan_json, content_hash, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id.as_string())
    .bind(next_ver)
    .bind(&req.yaml_source)
    .bind(&parsed.canonical_json)
    .bind(&dag_json)
    .bind(&parsed.content_hash)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        r#"
        UPDATE pipelines
        SET name = ?, description = ?, current_version = ?,
            enabled = COALESCE(?, enabled),
            concurrency_group = ?, cancel_in_progress = ?, max_parallel = ?,
            updated_at = ?
        WHERE id = ?
        "#,
    )
    .bind(&parsed.spec.name)
    .bind(parsed.spec.description.as_deref())
    .bind(next_ver)
    .bind(req.enabled.map(i64::from))
    .bind(group.as_deref())
    .bind(i64::from(cancel_in_progress))
    .bind(max_parallel)
    .bind(&now)
    .bind(id.as_string())
    .execute(&mut *tx)
    .await?;

    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "pipeline.updated",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("pipeline"),
            resource_id: Some(&id.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "version": next_ver }).to_string(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(get_detail_json(&state, id).await?))
}

pub async fn patch_enabled(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(id_or_slug): Path<String>,
    Json(req): Json<PatchEnabledReq>,
) -> Result<Json<Value>, ApiError> {
    let actor = user_name(state.auth.authenticate_user(&method, &headers).await?);
    let id = resolve_pipeline_id(&state, &id_or_slug).await?;
    let now = now_iso();
    let mut tx = state.db.writer().begin().await?;
    sqlx::query("UPDATE pipelines SET enabled = ?, updated_at = ? WHERE id = ?")
        .bind(i64::from(req.enabled))
        .bind(&now)
        .bind(id.as_string())
        .execute(&mut *tx)
        .await?;
    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "pipeline.toggled",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("pipeline"),
            resource_id: Some(&id.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "enabled": req.enabled }).to_string(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(get_detail_json(&state, id).await?))
}

pub async fn remove(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(id_or_slug): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> Result<StatusCode, ApiError> {
    let actor = user_name(state.auth.authenticate_user(&method, &headers).await?);
    let id = resolve_pipeline_id(&state, &id_or_slug).await?;

    let mut tx = state.db.writer().begin().await?;
    if !q.force {
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runs WHERE pipeline_id = ? AND state IN ('pending','queued','running','cancelling')",
        )
        .bind(id.as_string())
        .fetch_one(&mut *tx)
        .await?;
        if active > 0 {
            return Err(ApiError(CoreError::Conflict(
                "pipeline has active runs; pass ?force=true to delete".to_string(),
            )));
        }
    }
    sqlx::query("DELETE FROM pipelines WHERE id = ?")
        .bind(id.as_string())
        .execute(&mut *tx)
        .await?;
    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "pipeline.deleted",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("pipeline"),
            resource_id: Some(&id.as_string()),
            outcome: "succeeded",
            detail_json: "{}",
        },
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_triggers(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(id_or_slug): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let pid = resolve_pipeline_id(&state, &id_or_slug).await?;
    let rows: Vec<(
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        r#"
            SELECT id, kind, enabled, cron_expr, ref_name, webhook_events_json,
                   branch_globs_json, secret_id, next_run_at
            FROM triggers WHERE pipeline_id = ? ORDER BY kind ASC
            "#,
    )
    .bind(pid.as_string())
    .fetch_all(state.db.reader())
    .await?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0,
                "kind": r.1,
                "enabled": r.2 != 0,
                "cron_expr": r.3,
                "ref_name": r.4,
                "webhook_events": r.5.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "branch_globs": r.6.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "secret_id": r.7,
                "next_run_at": r.8,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn update_trigger(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(trigger_id): Path<String>,
    Json(req): Json<UpdateTriggerReq>,
) -> Result<Json<Value>, ApiError> {
    let actor = user_name(state.auth.authenticate_user(&method, &headers).await?);
    let now = now_iso();
    let cron_norm = match &req.cron_expr {
        Some(expr) => Some(normalize_cron_expr(expr)?),
        None => None,
    };
    let events_json = req
        .webhook_events
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let branches_json = req
        .branch_globs
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    let mut tx = state.db.writer().begin().await?;
    let res = sqlx::query(
        r#"
        UPDATE triggers
        SET enabled = COALESCE(?, enabled),
            secret_id = COALESCE(?, secret_id),
            webhook_events_json = COALESCE(?, webhook_events_json),
            branch_globs_json = COALESCE(?, branch_globs_json),
            cron_expr = COALESCE(?, cron_expr),
            ref_name = COALESCE(?, ref_name),
            updated_at = ?
        WHERE id = ?
        "#,
    )
    .bind(req.enabled.map(i64::from))
    .bind(req.secret_id.as_deref())
    .bind(events_json.as_deref())
    .bind(branches_json.as_deref())
    .bind(cron_norm.as_deref())
    .bind(req.ref_name.as_deref())
    .bind(&now)
    .bind(&trigger_id)
    .execute(&mut *tx)
    .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError(CoreError::NotFound(format!(
            "trigger '{trigger_id}'"
        ))));
    }
    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "trigger.updated",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("trigger"),
            resource_id: Some(&trigger_id),
            outcome: "succeeded",
            detail_json: "{}",
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": trigger_id, "updated_at": now })))
}
