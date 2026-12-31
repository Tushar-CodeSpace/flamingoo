//! Runner registration, status management, self-discovery, long-poll leasing,
//! heartbeat renewal, and job completion endpoints.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::{JobRunId, RunId, RunnerId};
use flamingoo_core::queue::{JobQueue, SqliteJobQueue};
use flamingoo_core::runner::JobExecutionReport;
use flamingoo_core::security::{constant_time_eq, generate_token, hash_token};
use flamingoo_core::storage::now_iso;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};
use flamingoo_core::storage::repo_runners::{
    count_derived_active_jobs, find_runner_by_token_hash, register_runner, NewRunner,
};

use crate::api::{ApiError, AppState};
use crate::auth::{extract_bearer, AuthPrincipal};
use crate::dispatcher::advance_run_after_job_change;

#[derive(Debug, Deserialize)]
pub struct RegisterRunnerReq {
    pub name: String,
    pub labels: Vec<String>,
    #[serde(default = "default_slots")]
    pub max_concurrency: u32,
    #[serde(default = "default_executors")]
    pub executor_kinds: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct PollReq {
    #[serde(default = "default_one")]
    pub available_slots: u32,
    pub host_info: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct HeartbeatReq {
    #[serde(default)]
    pub active_job_ids: Vec<String>,
    pub host_info: Option<Value>,
}

const MAX_HEARTBEAT_ACTIVE_JOB_IDS: usize = 1024;

#[derive(Debug, Deserialize)]
pub struct CompleteReq {
    pub lease_token: String,
    pub report: JobExecutionReport,
}

fn default_slots() -> u32 {
    2
}
fn default_one() -> u32 {
    1
}
fn default_executors() -> Vec<String> {
    vec!["shell".to_string()]
}

pub async fn list(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let rows: Vec<(
        String,
        String,
        i64,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
    )> = sqlx::query_as(
        r#"
            SELECT id, name, is_embedded, executor_kinds_json, labels_json, status,
                   max_concurrency, version, last_heartbeat_at
            FROM runners ORDER BY name ASC
            "#,
    )
    .fetch_all(state.db.reader())
    .await?;

    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let rid: RunnerId = r.0.parse()?;
        let active = count_derived_active_jobs(state.db.reader(), rid).await?;
        items.push(json!({
            "id": r.0,
            "name": r.1,
            "is_embedded": r.2 != 0,
            "executor_kinds": serde_json::from_str::<Value>(&r.3).unwrap_or(json!([])),
            "labels": serde_json::from_str::<Value>(&r.4).unwrap_or(json!([])),
            "status": r.5,
            "max_concurrency": r.6,
            "active_jobs": active,
            "version": r.7,
            "last_heartbeat_at": r.8,
        }));
    }
    Ok(Json(json!({ "items": items })))
}

pub async fn register(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Json(req): Json<RegisterRunnerReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let id = RunnerId::new();
    let token = generate_token("flr_")?;
    let token_hash = hash_token(token.as_str());
    register_runner(
        state.db.writer(),
        NewRunner {
            id,
            name: &req.name,
            is_embedded: false,
            executor_kinds: &req.executor_kinds,
            labels: &req.labels,
            max_concurrency: req.max_concurrency.max(1),
            token_hash: Some(&token_hash),
            version: env!("CARGO_PKG_VERSION"),
        },
    )
    .await
    .map_err(|err| CoreError::Conflict(format!("failed to register runner: {err}")))?;

    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "runner.registered",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("runner"),
            resource_id: Some(&id.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "name": req.name, "labels": req.labels }).to_string(),
        },
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "runner": {
                "id": id.as_string(),
                "name": req.name,
                "labels": req.labels,
                "max_concurrency": req.max_concurrency.max(1),
                "executor_kinds": req.executor_kinds,
                "status": "online",
            },
            "enrollment_token": token.as_str(),
        })),
    ))
}

pub async fn self_info(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let bearer = extract_bearer(&headers)
        .ok_or_else(|| CoreError::Unauthorized("missing runner token".to_string()))?;
    let hash = hash_token(bearer);
    let Some(runner) = find_runner_by_token_hash(state.db.reader(), &hash).await? else {
        return Err(ApiError(CoreError::Unauthorized(
            "unknown runner token".to_string(),
        )));
    };
    Ok(Json(serde_json::to_value(runner)?))
}

async fn set_runner_status(
    state: AppState,
    method: Method,
    headers: HeaderMap,
    runner_id: String,
    next_status: &str,
    event_type: &str,
) -> Result<Json<Value>, ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let rid: RunnerId = runner_id.parse()?;
    let now = now_iso();
    let res = sqlx::query("UPDATE runners SET status = ?, updated_at = ? WHERE id = ?")
        .bind(next_status)
        .bind(&now)
        .bind(rid.as_string())
        .execute(state.db.writer())
        .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError(CoreError::NotFound(format!("runner {rid}"))));
    }
    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type,
            actor: &actor,
            actor_ip: None,
            resource_type: Some("runner"),
            resource_id: Some(&rid.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "status": next_status }).to_string(),
        },
    )
    .await;
    Ok(Json(
        json!({ "id": rid.as_string(), "status": next_status }),
    ))
}

pub async fn drain(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(runner_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_runner_status(
        state,
        method,
        headers,
        runner_id,
        "draining",
        "runner.drained",
    )
    .await
}

pub async fn undrain(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(runner_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_runner_status(
        state,
        method,
        headers,
        runner_id,
        "online",
        "runner.undrained",
    )
    .await
}

pub async fn disable(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(runner_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    set_runner_status(
        state,
        method,
        headers,
        runner_id,
        "disabled",
        "runner.disabled",
    )
    .await
}

pub async fn remove(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(runner_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let rid: RunnerId = runner_id.parse()?;
    let active = count_derived_active_jobs(state.db.reader(), rid).await?;
    if active > 0 {
        return Err(ApiError(CoreError::Conflict(
            "runner has active jobs".to_string(),
        )));
    }
    let res = sqlx::query("DELETE FROM runners WHERE id = ?")
        .bind(rid.as_string())
        .execute(state.db.writer())
        .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError(CoreError::NotFound(format!("runner {rid}"))));
    }
    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "runner.deleted",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("runner"),
            resource_id: Some(&rid.as_string()),
            outcome: "succeeded",
            detail_json: "{}",
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn poll(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(runner_id): Path<String>,
    Json(req): Json<PollReq>,
) -> Result<Json<Value>, ApiError> {
    let authed_runner = state.auth.authenticate_runner(&headers).await?;
    let path_runner: RunnerId = runner_id.parse()?;
    if authed_runner != path_runner {
        return Err(ApiError(CoreError::Unauthorized(
            "runner id mismatch".to_string(),
        )));
    }

    if let Some(info) = req.host_info {
        let info_str = serde_json::to_string(&info)?;
        let _ = sqlx::query(
            "UPDATE runners SET host_info_json = ?, last_heartbeat_at = ? WHERE id = ?",
        )
        .bind(info_str)
        .bind(now_iso())
        .bind(authed_runner.as_string())
        .execute(state.db.writer())
        .await;
    }

    let deadline = tokio::time::Instant::now()
        + Duration::from_secs(state.config.scheduler.poll_timeout_secs.min(25));
    let wake = state.dispatcher.wake_handle();

    loop {
        let payloads = state
            .dispatcher
            .lease_next(authed_runner, req.available_slots.max(1))
            .await?;
        if !payloads.is_empty() {
            let jobs: Vec<Value> = payloads
                .into_iter()
                .map(|p| {
                    let secrets: serde_json::Map<String, Value> = p
                        .secrets
                        .into_iter()
                        .map(|(k, v)| (k, Value::String(v.as_str().to_string())))
                        .collect();
                    json!({
                        "job": p.job,
                        "secrets": secrets,
                    })
                })
                .collect();
            return Ok(Json(json!({ "jobs": jobs })));
        }

        if tokio::time::Instant::now() >= deadline {
            return Ok(Json(json!({ "jobs": [] })));
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        tokio::select! {
            _ = wake.notified() => {}
            _ = tokio::time::sleep(remaining.min(Duration::from_secs(2))) => {}
        }
    }
}

pub async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(runner_id): Path<String>,
    Json(req): Json<HeartbeatReq>,
) -> Result<Json<Value>, ApiError> {
    let authed_runner = state.auth.authenticate_runner(&headers).await?;
    let path_runner: RunnerId = runner_id.parse()?;
    if authed_runner != path_runner {
        return Err(ApiError(CoreError::Unauthorized(
            "runner id mismatch".to_string(),
        )));
    }
    if req.active_job_ids.len() > MAX_HEARTBEAT_ACTIVE_JOB_IDS {
        return Err(ApiError(CoreError::validation(
            "heartbeat contains too many active job ids",
        )));
    }

    let mut active_ids = Vec::with_capacity(req.active_job_ids.len());
    for s in req.active_job_ids {
        active_ids.push(s.parse::<JobRunId>()?);
    }

    let queue = SqliteJobQueue::new(state.db.clone(), state.vault.clone());
    let cancel_ids = queue
        .renew_leases(
            authed_runner,
            &active_ids,
            state.config.scheduler.lease_ttl_secs,
        )
        .await?;

    let status: String = sqlx::query_scalar("SELECT status FROM runners WHERE id = ?")
        .bind(authed_runner.as_string())
        .fetch_one(state.db.reader())
        .await?;

    Ok(Json(json!({
        "cancel_job_ids": cancel_ids.into_iter().map(|id| id.as_string()).collect::<Vec<_>>(),
        "status": status,
    })))
}

pub async fn complete_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_run_id): Path<String>,
    Json(req): Json<CompleteReq>,
) -> Result<Json<Value>, ApiError> {
    let authed_runner = state.auth.authenticate_runner(&headers).await?;
    let jid: JobRunId = job_run_id.parse()?;

    let row: Option<(String, Option<String>, Option<String>, String)> =
        sqlx::query_as("SELECT run_id, runner_id, lease_token, state FROM job_runs WHERE id = ?")
            .bind(jid.as_string())
            .fetch_optional(state.db.reader())
            .await?;
    let Some((run_id_str, owner_opt, lease_opt, _cur_state)) = row else {
        return Err(ApiError(CoreError::NotFound(format!("job_run {jid}"))));
    };
    if owner_opt.as_deref() != Some(authed_runner.as_string().as_str())
        || !constant_time_eq(
            lease_opt.unwrap_or_default().as_bytes(),
            req.lease_token.as_bytes(),
        )
    {
        return Err(ApiError(CoreError::Unauthorized(
            "invalid job lease".to_string(),
        )));
    }

    let now = now_iso();
    let log_expires = flamingoo_core::storage::db::format_iso(
        chrono::Utc::now()
            + chrono::Duration::days(i64::from(state.config.retention.log_default_days)),
    );
    let last_seq = state.events.remove_job(jid).unwrap_or(0);

    let outputs_json =
        serde_json::to_string(&req.report.outputs).unwrap_or_else(|_| "{}".to_string());
    let mut tx = state.db.writer().begin().await?;
    sqlx::query(
        r#"
        UPDATE job_runs
        SET state = ?, exit_code = ?, failure_reason = ?, outputs_json = ?,
            log_last_seq = MAX(log_last_seq, ?),
            log_expires_at = ?, finished_at = ?, updated_at = ?
        WHERE id = ? AND state IN ('assigned','running','cancelling')
        "#,
    )
    .bind(req.report.final_state.as_str())
    .bind(req.report.exit_code.map(i64::from))
    .bind(req.report.failure_reason.as_deref())
    .bind(&outputs_json)
    .bind(last_seq as i64)
    .bind(&log_expires)
    .bind(&now)
    .bind(&now)
    .bind(jid.as_string())
    .execute(&mut *tx)
    .await?;

    for step in &req.report.steps {
        sqlx::query(
            r#"
            UPDATE step_runs
            SET state = ?, exit_code = ?, log_start_seq = ?, log_end_seq = ?,
                started_at = ?, finished_at = ?
            WHERE job_run_id = ? AND step_id = ?
            "#,
        )
        .bind(step.state.as_str())
        .bind(step.exit_code.map(i64::from))
        .bind(step.log_start_seq as i64)
        .bind(step.log_end_seq as i64)
        .bind(flamingoo_core::storage::db::format_iso(step.started_at))
        .bind(flamingoo_core::storage::db::format_iso(step.finished_at))
        .bind(jid.as_string())
        .bind(&step.step_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let rid: RunId = run_id_str.parse()?;
    let run_state = advance_run_after_job_change(&state.db, rid).await?;
    state.dispatcher.refresh_and_wake().await;

    Ok(Json(json!({ "accepted": true, "run_state": run_state })))
}
