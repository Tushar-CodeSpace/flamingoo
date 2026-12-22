//! Runs CRUD, manual trigger, cancel, rerun, and control-plane SSE events stream.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use serde_json::{json, Value};

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::{JobRunId, PipelineId, RunId, StepRunId, TriggerId};
use flamingoo_core::pipeline::expr::{render_template, ExprContext, ExprStatus};
use flamingoo_core::pipeline::{DagPlan, PipelineSpec};
use flamingoo_core::storage::now_iso;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};
use flamingoo_core::storage::repo_runs::{
    count_active_in_concurrency_group, promote_next_waiting_run,
};
use flamingoo_core::storage::Database;

use crate::api::pipelines::resolve_pipeline_id;
use crate::api::{ApiError, AppState};
use crate::auth::AuthPrincipal;
use crate::events::{ControlEvent, EventHub};

#[derive(Debug, Deserialize, Default)]
pub struct TriggerRunReq {
    #[serde(default)]
    pub ref_name: String,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    pub priority: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct ListRunsQuery {
    pub pipeline_id: Option<String>,
    pub state: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

#[derive(Debug, Deserialize, Default)]
pub struct CancelReq {
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct RerunReq {
    pub priority: Option<i64>,
}

fn default_limit() -> i64 {
    50
}

#[allow(clippy::too_many_arguments)]
pub async fn create_run_record(
    db: &Database,
    pipeline_id: PipelineId,
    trigger_id: Option<TriggerId>,
    trigger_type: &str,
    idempotency_key: Option<String>,
    ref_name: String,
    inputs: BTreeMap<String, String>,
    priority: i64,
    triggered_by: &str,
    events: &EventHub,
) -> Result<(RunId, bool), CoreError> {
    let mut tx = db.writer().begin().await?;

    if let Some(ref key) = idempotency_key {
        let existing: Option<String> =
            sqlx::query_scalar("SELECT id FROM runs WHERE idempotency_key = ?")
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(eid) = existing {
            return Ok((eid.parse()?, true));
        }
    }

    let prow: Option<(i64, i64, i64, Option<String>, i64, i64)> = sqlx::query_as(
        r#"
        SELECT enabled, current_version, next_run_number, concurrency_group,
               cancel_in_progress, max_parallel
        FROM pipelines WHERE id = ?
        "#,
    )
    .bind(pipeline_id.as_string())
    .fetch_optional(&mut *tx)
    .await?;

    let Some((enabled, version, run_number, conc_group_tmpl, cancel_in_progress, max_parallel)) =
        prow
    else {
        return Err(CoreError::NotFound(format!("pipeline {pipeline_id}")));
    };
    if enabled == 0 {
        return Err(CoreError::Conflict("pipeline is disabled".to_string()));
    }

    let pv_row: (String, String) = sqlx::query_as(
        "SELECT definition_json, dag_plan_json FROM pipeline_versions WHERE pipeline_id = ? AND version = ?",
    )
    .bind(pipeline_id.as_string())
    .bind(version)
    .fetch_one(&mut *tx)
    .await?;
    let spec: PipelineSpec = serde_json::from_str(&pv_row.0)?;
    let dag: DagPlan = serde_json::from_str(&pv_row.1)?;

    let expr_ctx = ExprContext {
        status: ExprStatus::Success,
        env: spec.env.clone(),
        inputs: inputs.clone(),
        steps: BTreeMap::new(),
        needs: BTreeMap::new(),
        trigger_type: trigger_type.to_string(),
        trigger_ref_name: ref_name.clone(),
    };
    let conc_key = conc_group_tmpl
        .as_deref()
        .map(|tmpl| render_template(tmpl, &expr_ctx, true));

    let now = now_iso();
    let mut wait_reason: Option<&str> = None;

    if let Some(ref key) = conc_key {
        if cancel_in_progress != 0 {
            sqlx::query(
                r#"
                UPDATE runs SET state = 'cancelled', cancel_reason = 'superseded',
                    finished_at = ?, updated_at = ?
                WHERE concurrency_key = ? AND state = 'queued'
                "#,
            )
            .bind(&now)
            .bind(&now)
            .bind(key)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                UPDATE job_runs SET state = 'cancelled', failure_reason = 'superseded',
                    finished_at = ?, updated_at = ?
                WHERE run_id IN (SELECT id FROM runs WHERE concurrency_key = ? AND state IN ('running','cancelling','cancelled'))
                  AND state IN ('blocked', 'queued')
                "#,
            )
            .bind(&now)
            .bind(&now)
            .bind(key)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                UPDATE runs SET state = 'cancelling', cancel_reason = 'superseded', updated_at = ?
                WHERE concurrency_key = ? AND state = 'running'
                "#,
            )
            .bind(&now)
            .bind(key)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                UPDATE job_runs SET state = 'cancelling', failure_reason = 'superseded', updated_at = ?
                WHERE run_id IN (SELECT id FROM runs WHERE concurrency_key = ? AND state = 'cancelling')
                  AND state IN ('assigned', 'running')
                "#,
            )
            .bind(&now)
            .bind(key)
            .execute(&mut *tx)
            .await?;
        } else {
            let active = count_active_in_concurrency_group(&mut tx, key).await?;
            if active >= max_parallel {
                wait_reason = Some("concurrency_group");
            }
        }
    }

    let run_id = RunId::new();
    let inputs_json = serde_json::to_string(&inputs)?;
    let clamped_priority = priority.clamp(0, 100);

    sqlx::query(
        "UPDATE pipelines SET next_run_number = next_run_number + 1, updated_at = ? WHERE id = ?",
    )
    .bind(&now)
    .bind(pipeline_id.as_string())
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        r#"
        INSERT INTO runs
            (id, pipeline_id, pipeline_version, run_number, trigger_id, trigger_type,
             idempotency_key, ref_name, inputs_json, concurrency_key, priority, state,
             wait_reason, triggered_by, queued_at, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?, ?, ?, ?)
        "#,
    )
    .bind(run_id.as_string())
    .bind(pipeline_id.as_string())
    .bind(version)
    .bind(run_number)
    .bind(trigger_id.map(|t| t.as_string()))
    .bind(trigger_type)
    .bind(idempotency_key.as_deref())
    .bind(&ref_name)
    .bind(&inputs_json)
    .bind(conc_key.as_deref())
    .bind(clamped_priority)
    .bind(wait_reason)
    .bind(triggered_by)
    .bind(&now)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    for job_key in &dag.topo_order {
        let Some(job_spec) = spec.jobs.get(job_key) else {
            continue;
        };
        let is_root = job_spec.needs.is_empty();
        // While a run waits on `concurrency_group`, ALL job_runs remain `blocked`.
        let initial_state = if wait_reason.is_none() && is_root {
            "queued"
        } else {
            "blocked"
        };
        let job_run_id = JobRunId::new();
        let req_labels_json = serde_json::to_string(&job_spec.effective_runs_on())?;
        let needs_json = serde_json::to_string(&job_spec.needs)?;
        let display_name = job_spec.name.as_deref().unwrap_or(job_key);

        sqlx::query(
            r#"
            INSERT INTO job_runs
                (id, run_id, pipeline_id, job_key, display_name, executor_kind,
                 required_labels_json, needs_json, priority, state, attempt,
                 queued_at, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?)
            "#,
        )
        .bind(job_run_id.as_string())
        .bind(run_id.as_string())
        .bind(pipeline_id.as_string())
        .bind(job_key)
        .bind(display_name)
        .bind(job_spec.effective_executor().as_str())
        .bind(req_labels_json)
        .bind(needs_json)
        .bind(clamped_priority)
        .bind(initial_state)
        .bind((initial_state == "queued").then_some(now.as_str()))
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        for (idx, step) in job_spec.steps.iter().enumerate() {
            let sid = StepRunId::new();
            sqlx::query(
                r#"
                INSERT INTO step_runs (id, job_run_id, step_index, step_id, name, state)
                VALUES (?, ?, ?, ?, ?, 'pending')
                "#,
            )
            .bind(sid.as_string())
            .bind(job_run_id.as_string())
            .bind(idx as i64)
            .bind(&step.id)
            .bind(&step.name)
            .execute(&mut *tx)
            .await?;
        }
    }

    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "run.created",
            actor: triggered_by,
            actor_ip: None,
            resource_type: Some("run"),
            resource_id: Some(&run_id.as_string()),
            outcome: "succeeded",
            detail_json: &json!({
                "pipeline_id": pipeline_id.as_string(),
                "trigger_type": trigger_type,
                "wait_reason": wait_reason,
            })
            .to_string(),
        },
    )
    .await?;
    tx.commit().await?;

    events.publish_control(ControlEvent {
        event_type: "run.created".to_string(),
        resource_id: run_id.as_string(),
        state: Some("queued".to_string()),
        detail: json!({ "pipeline_id": pipeline_id.as_string(), "wait_reason": wait_reason }),
    });

    Ok((run_id, false))
}

pub async fn trigger_manual(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(id_or_slug): Path<String>,
    Json(req): Json<TriggerRunReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let pid = resolve_pipeline_id(&state, &id_or_slug).await?;
    let (run_id, _) = create_run_record(
        &state.db,
        pid,
        None,
        "manual",
        None,
        req.ref_name,
        req.inputs,
        req.priority.unwrap_or(50),
        &actor,
        &state.events,
    )
    .await?;
    state.dispatcher.refresh_and_wake().await;
    Ok((
        StatusCode::CREATED,
        Json(load_run_detail(&state, run_id).await?),
    ))
}

pub async fn list(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<ListRunsQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let rows: Vec<(
        String,
        String,
        i64,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        r#"
            SELECT r.id, r.pipeline_id, r.run_number, r.trigger_type, r.ref_name,
                   r.state, r.wait_reason, r.triggered_by, r.queued_at, r.started_at, r.finished_at
            FROM runs r
            WHERE (? IS NULL OR r.pipeline_id = ?)
              AND (? IS NULL OR r.state = ?)
            ORDER BY r.created_at DESC
            LIMIT ?
            "#,
    )
    .bind(q.pipeline_id.as_deref())
    .bind(q.pipeline_id.as_deref())
    .bind(q.state.as_deref())
    .bind(q.state.as_deref())
    .bind(q.limit.clamp(1, 200))
    .fetch_all(state.db.reader())
    .await?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0,
                "pipeline_id": r.1,
                "run_number": r.2,
                "trigger_type": r.3,
                "ref_name": r.4,
                "state": r.5,
                "wait_reason": r.6,
                "triggered_by": r.7,
                "queued_at": r.8,
                "started_at": r.9,
                "finished_at": r.10,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items, "next_cursor": Value::Null })))
}

async fn load_run_detail(state: &AppState, run_id: RunId) -> Result<Value, CoreError> {
    let row: Option<(
        String,
        String,
        i64,
        i64,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
    )> = sqlx::query_as(
        r#"
            SELECT id, pipeline_id, pipeline_version, run_number, trigger_type, ref_name,
                   state, wait_reason, triggered_by, queued_at, started_at, finished_at, priority
            FROM runs WHERE id = ?
            "#,
    )
    .bind(run_id.as_string())
    .fetch_optional(state.db.reader())
    .await?;
    let Some(r) = row else {
        return Err(CoreError::NotFound(format!("run {run_id}")));
    };

    let dag_json: String = sqlx::query_scalar(
        "SELECT dag_plan_json FROM pipeline_versions WHERE pipeline_id = ? AND version = ?",
    )
    .bind(&r.1)
    .bind(r.2)
    .fetch_one(state.db.reader())
    .await?;
    let dag_plan: Value = serde_json::from_str(&dag_json)?;

    let jobs: Vec<(
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    )> = sqlx::query_as(
        r#"
            SELECT id, job_key, display_name, executor_kind, state, runner_id,
                   exit_code, failure_reason, started_at, finished_at, outputs_json
            FROM job_runs WHERE run_id = ? ORDER BY created_at ASC
            "#,
    )
    .bind(run_id.as_string())
    .fetch_all(state.db.reader())
    .await?;

    let mut job_items = Vec::with_capacity(jobs.len());
    for j in jobs {
        let steps: Vec<(String, i64, String, String, String, Option<i64>, Option<String>, Option<String>)> =
            sqlx::query_as(
                "SELECT id, step_index, step_id, name, state, exit_code, started_at, finished_at FROM step_runs WHERE job_run_id = ? ORDER BY step_index ASC",
            )
            .bind(&j.0)
            .fetch_all(state.db.reader())
            .await?;
        let step_items: Vec<Value> = steps
            .into_iter()
            .map(|s| {
                json!({
                    "id": s.0,
                    "step_index": s.1,
                    "step_id": s.2,
                    "name": s.3,
                    "state": s.4,
                    "exit_code": s.5,
                    "started_at": s.6,
                    "finished_at": s.7,
                })
            })
            .collect();
        let outputs: Value = serde_json::from_str(&j.10).unwrap_or_else(|_| json!({}));
        job_items.push(json!({
            "id": j.0,
            "job_key": j.1,
            "display_name": j.2,
            "executor_kind": j.3,
            "state": j.4,
            "runner_id": j.5,
            "exit_code": j.6,
            "failure_reason": j.7,
            "started_at": j.8,
            "finished_at": j.9,
            "outputs": outputs,
            "steps": step_items,
        }));
    }

    Ok(json!({
        "id": r.0,
        "pipeline_id": r.1,
        "pipeline_version": r.2,
        "run_number": r.3,
        "trigger_type": r.4,
        "ref_name": r.5,
        "state": r.6,
        "wait_reason": r.7,
        "triggered_by": r.8,
        "queued_at": r.9,
        "started_at": r.10,
        "finished_at": r.11,
        "priority": r.12,
        "dag_plan": dag_plan,
        "job_runs": job_items,
    }))
}

pub async fn get_one(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let rid: RunId = run_id.parse()?;
    Ok(Json(load_run_detail(&state, rid).await?))
}

pub async fn cancel(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Json(req): Json<CancelReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let rid: RunId = run_id.parse()?;
    let reason = req
        .reason
        .unwrap_or_else(|| "cancelled_by_user".to_string());
    let now = now_iso();

    let mut tx = state.db.writer().begin().await?;
    let cur: Option<(String, Option<String>, i64)> = sqlx::query_as(
        r#"
        SELECT r.state, r.concurrency_key, p.max_parallel
        FROM runs r JOIN pipelines p ON p.id = r.pipeline_id
        WHERE r.id = ?
        "#,
    )
    .bind(rid.as_string())
    .fetch_optional(&mut *tx)
    .await?;
    let Some((cur_state, conc_key, max_parallel)) = cur else {
        return Err(ApiError(CoreError::NotFound(format!("run {rid}"))));
    };

    let next_state = match cur_state.as_str() {
        "pending" | "queued" => "cancelled",
        "running" => "cancelling",
        "cancelling" => "cancelling",
        other => {
            return Err(ApiError(CoreError::InvalidTransition {
                entity: "run",
                from: other.to_string(),
                to: "cancelled".to_string(),
            }));
        }
    };

    sqlx::query(
        r#"
        UPDATE runs
        SET state = ?, cancel_reason = ?,
            finished_at = CASE WHEN ? = 'cancelled' THEN ? ELSE finished_at END,
            updated_at = ?
        WHERE id = ?
        "#,
    )
    .bind(next_state)
    .bind(&reason)
    .bind(next_state)
    .bind(&now)
    .bind(&now)
    .bind(rid.as_string())
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE job_runs SET state = 'cancelled', failure_reason = ?, finished_at = ?, updated_at = ? WHERE run_id = ? AND state IN ('blocked','queued')",
    )
    .bind(&reason)
    .bind(&now)
    .bind(&now)
    .bind(rid.as_string())
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE job_runs SET state = 'cancelling', failure_reason = ?, updated_at = ? WHERE run_id = ? AND state IN ('assigned','running')",
    )
    .bind(&reason)
    .bind(&now)
    .bind(rid.as_string())
    .execute(&mut *tx)
    .await?;

    if next_state == "cancelled" {
        if let Some(key) = conc_key {
            let _ = promote_next_waiting_run(&mut tx, &key, max_parallel).await?;
        }
    }

    append_audit(
        &mut *tx,
        NewAuditEvent {
            event_type: "run.cancel_requested",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("run"),
            resource_id: Some(&rid.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "reason": reason, "next_state": next_state }).to_string(),
        },
    )
    .await?;
    tx.commit().await?;

    state.dispatcher.refresh_and_wake().await;
    state.events.publish_control(ControlEvent {
        event_type: "run.state".to_string(),
        resource_id: rid.as_string(),
        state: Some(next_state.to_string()),
        detail: json!({ "reason": reason }),
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "run_id": rid.as_string(), "state": next_state })),
    ))
}

pub async fn rerun(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    Json(req): Json<RerunReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let rid: RunId = run_id.parse()?;
    let orig: Option<(String, String, String, i64)> = sqlx::query_as(
        "SELECT pipeline_id, ref_name, inputs_json, priority FROM runs WHERE id = ?",
    )
    .bind(rid.as_string())
    .fetch_optional(state.db.reader())
    .await?;
    let Some((pid_str, ref_name, inputs_json, orig_priority)) = orig else {
        return Err(ApiError(CoreError::NotFound(format!("run {rid}"))));
    };
    let pid: PipelineId = pid_str.parse()?;
    let inputs: BTreeMap<String, String> = serde_json::from_str(&inputs_json)?;
    let (new_id, _) = create_run_record(
        &state.db,
        pid,
        None,
        "manual",
        None,
        ref_name,
        inputs,
        req.priority.unwrap_or(orig_priority),
        &actor,
        &state.events,
    )
    .await?;
    state.dispatcher.refresh_and_wake().await;
    Ok((
        StatusCode::CREATED,
        Json(load_run_detail(&state, new_id).await?),
    ))
}

pub async fn events_stream(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let rx = state.events.subscribe_control();
    let s = stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                    return Some((Ok(Event::default().event(ev.event_type).data(data)), rx));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Ok(Sse::new(s).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}
