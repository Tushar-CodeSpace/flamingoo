//! Log endpoints: paginated JSON read, file-tail + `Notify` SSE stream, and idempotent runner ingest.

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
use flamingoo_core::ids::JobRunId;
use flamingoo_core::security::constant_time_eq;
use flamingoo_core::state::JobRunState;
use flamingoo_core::workspace::{LogEntry, LogReader, LogWriter};

use crate::api::{ApiError, AppState};

#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    #[serde(default = "default_one")]
    pub from_seq: u64,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

#[derive(Debug, Deserialize)]
pub struct IngestLogsReq {
    pub lease_token: String,
    pub events: Vec<LogEntry>,
}

fn default_one() -> u64 {
    1
}

fn default_limit() -> usize {
    500
}

pub async fn get_logs(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(job_run_id): Path<String>,
    Query(q): Query<LogsQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let jid: JobRunId = job_run_id.parse()?;
    let row: Option<(Option<String>, String)> =
        sqlx::query_as("SELECT log_file_path, state FROM job_runs WHERE id = ?")
            .bind(jid.as_string())
            .fetch_optional(state.db.reader())
            .await?;
    let Some((rel_opt, st_str)) = row else {
        return Err(ApiError(CoreError::NotFound(format!("job_run {jid}"))));
    };
    let eof = st_str.parse::<JobRunState>().is_ok_and(|s| s.is_terminal());

    let Some(rel) = rel_opt else {
        return Ok(Json(json!({ "items": [], "last_seq": 0, "eof": eof })));
    };
    let path = state.config.log_dir.join(&rel);
    let limit = q.limit.clamp(1, 2000);
    let from_seq = q.from_seq;
    let items = tokio::task::spawn_blocking(move || LogReader::read_from(&path, from_seq, limit))
        .await
        .map_err(|err| CoreError::Io(std::io::Error::other(err)))??;
    let last_seq = items.last().map(|e| e.seq).unwrap_or(0);
    Ok(Json(
        json!({ "items": items, "last_seq": last_seq, "eof": eof }),
    ))
}

pub async fn stream_logs(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(job_run_id): Path<String>,
    Query(q): Query<LogsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let jid: JobRunId = job_run_id.parse()?;

    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .map(|s| s.saturating_add(1));
    let start_seq = last_event_id.unwrap_or(q.from_seq.max(1));

    let notifier = state.events.job_notifier(jid);
    let init = (state, jid, start_seq, notifier, false);

    let s = stream::unfold(
        init,
        |(state, jid, mut next_seq, notifier, done)| async move {
            if done {
                return None;
            }
            loop {
                let row: Option<(Option<String>, String, Option<i64>)> = sqlx::query_as(
                    "SELECT log_file_path, state, exit_code FROM job_runs WHERE id = ?",
                )
                .bind(jid.as_string())
                .fetch_optional(state.db.reader())
                .await
                .ok()
                .flatten();

                let Some((rel_opt, st_str, exit_code)) = row else {
                    let ev = Event::default()
                    .event("eof")
                    .data(json!({ "job_run_id": jid.as_string(), "last_seq": next_seq.saturating_sub(1) }).to_string());
                    return Some((Ok(ev), (state, jid, next_seq, notifier, true)));
                };

                if let Some(rel) = rel_opt {
                    let path = state.config.log_dir.join(&rel);
                    if let Ok(Ok(batch)) = tokio::task::spawn_blocking(move || {
                        LogReader::read_from(&path, next_seq, 200)
                    })
                    .await
                    {
                        if let Some(first) = batch.into_iter().next() {
                            next_seq = first.seq + 1;
                            let data =
                                serde_json::to_string(&first).unwrap_or_else(|_| "{}".to_string());
                            let ev = Event::default()
                                .id(first.seq.to_string())
                                .event("log")
                                .data(data);
                            return Some((Ok(ev), (state, jid, next_seq, notifier, false)));
                        }
                    }
                }

                let is_terminal = st_str.parse::<JobRunState>().is_ok_and(|s| s.is_terminal());
                if is_terminal {
                    let status_ev = Event::default().event("status").data(
                        json!({
                            "job_run_id": jid.as_string(),
                            "state": st_str,
                            "exit_code": exit_code,
                        })
                        .to_string(),
                    );
                    let _ = status_ev;
                    let eof_ev = Event::default().event("eof").data(
                        json!({
                            "job_run_id": jid.as_string(),
                            "last_seq": next_seq.saturating_sub(1),
                            "state": st_str,
                            "exit_code": exit_code,
                        })
                        .to_string(),
                    );
                    return Some((Ok(eof_ev), (state, jid, next_seq, notifier, true)));
                }

                tokio::select! {
                    _ = notifier.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                }
            }
        },
    );

    Ok(Sse::new(s).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}

pub async fn ingest_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_run_id): Path<String>,
    Json(req): Json<IngestLogsReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let runner_id = state.auth.authenticate_runner(&headers).await?;
    let jid: JobRunId = job_run_id.parse()?;
    if req.events.len() > 500 {
        return Err(ApiError(CoreError::validation(
            "log batch exceeds 500 events",
        )));
    }

    let row: Option<(String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT run_id, runner_id, lease_token, log_file_path FROM job_runs WHERE id = ?",
    )
    .bind(jid.as_string())
    .fetch_optional(state.db.reader())
    .await?;
    let Some((run_id, owner_opt, lease_opt, rel_opt)) = row else {
        return Err(ApiError(CoreError::NotFound(format!("job_run {jid}"))));
    };
    if owner_opt.as_deref() != Some(runner_id.as_string().as_str()) {
        return Err(ApiError(CoreError::Unauthorized(
            "runner does not own job".to_string(),
        )));
    }
    let stored_lease = lease_opt.unwrap_or_default();
    if !constant_time_eq(stored_lease.as_bytes(), req.lease_token.as_bytes()) {
        return Err(ApiError(CoreError::Unauthorized(
            "invalid lease token".to_string(),
        )));
    }

    let rel = rel_opt.unwrap_or_else(|| format!("{run_id}/{jid}.log.ndjson"));
    let full = state.config.log_dir.join(&rel);
    let max_line = state.config.limits.max_log_line_bytes;
    let max_job = state.config.limits.max_job_log_bytes;
    let events = req.events;

    let accepted_last_seq = tokio::task::spawn_blocking(move || -> Result<u64, CoreError> {
        let mut writer = LogWriter::open(full, max_line, max_job)?;
        for ev in events {
            let _ = writer.append(ev)?;
        }
        writer.flush()?;
        Ok(writer.last_accepted_seq())
    })
    .await
    .map_err(|err| CoreError::Io(std::io::Error::other(err)))??;

    sqlx::query("UPDATE job_runs SET log_file_path = COALESCE(log_file_path, ?) WHERE id = ?")
        .bind(&rel)
        .bind(jid.as_string())
        .execute(state.db.writer())
        .await?;

    state.events.notify_log_appended(jid, accepted_last_seq);
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "accepted_last_seq": accepted_last_seq })),
    ))
}
