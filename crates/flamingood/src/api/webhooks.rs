//! HMAC-verified webhook ingress with event/PR-action/branch filtering and delivery dedupe.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use globset::Glob;
use serde_json::{json, Value};

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::{SecretId, TriggerId};
use flamingoo_core::security::verify_webhook_signature;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};

use crate::api::pipelines::resolve_pipeline_id;
use crate::api::runs::create_run_record;
use crate::api::{ApiError, AppState};

pub async fn ingress(
    State(state): State<AppState>,
    Path(id_or_slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if body.len() > state.config.limits.max_webhook_bytes {
        return Err(ApiError(CoreError::validation(
            "webhook body exceeds limit",
        )));
    }

    let pid = resolve_pipeline_id(&state, &id_or_slug).await?;
    let trigger: Option<(String, i64, Option<String>, Option<String>, Option<String>)> =
        sqlx::query_as(
            r#"
            SELECT id, enabled, webhook_events_json, branch_globs_json, secret_id
            FROM triggers WHERE pipeline_id = ? AND kind = 'webhook'
            "#,
        )
        .bind(pid.as_string())
        .fetch_optional(state.db.reader())
        .await?;

    let Some((tid_str, enabled, events_json, branches_json, secret_id_opt)) = trigger else {
        return Err(ApiError(CoreError::NotFound(
            "webhook trigger not configured".to_string(),
        )));
    };
    if enabled == 0 {
        return Err(ApiError(CoreError::Conflict(
            "webhook trigger is disabled".to_string(),
        )));
    }

    // Fail closed when `triggers.secret_id IS NULL`.
    let Some(secret_id_str) = secret_id_opt else {
        let _ = append_audit(
            state.db.writer(),
            NewAuditEvent {
                event_type: "webhook.rejected",
                actor: "webhook",
                actor_ip: None,
                resource_type: Some("trigger"),
                resource_id: Some(&tid_str),
                outcome: "denied",
                detail_json: r#"{"reason":"missing_secret"}"#,
            },
        )
        .await;
        return Err(ApiError(CoreError::Unauthorized(
            "webhook secret is not configured".to_string(),
        )));
    };

    let sig_header = headers
        .get("x-flamingoo-signature-256")
        .or_else(|| headers.get("x-hub-signature-256"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let sec_row: Option<(String, String, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT scope, name, ciphertext, nonce FROM secrets WHERE id = ?")
            .bind(&secret_id_str)
            .fetch_optional(state.db.reader())
            .await?;
    let Some((scope, name, ciphertext, nonce)) = sec_row else {
        return Err(ApiError(CoreError::Unauthorized(
            "webhook secret missing".to_string(),
        )));
    };
    let sid: SecretId = secret_id_str.parse()?;
    let secret = state
        .vault
        .decrypt(sid, &scope, &name, &ciphertext, &nonce)?;

    if !verify_webhook_signature(secret.as_str(), &body, sig_header) {
        let _ = append_audit(
            state.db.writer(),
            NewAuditEvent {
                event_type: "webhook.rejected",
                actor: "webhook",
                actor_ip: None,
                resource_type: Some("trigger"),
                resource_id: Some(&tid_str),
                outcome: "denied",
                detail_json: r#"{"reason":"invalid_signature"}"#,
            },
        )
        .await;
        return Err(ApiError(CoreError::Unauthorized(
            "invalid webhook signature".to_string(),
        )));
    }

    let event_name = headers
        .get("x-flamingoo-event")
        .or_else(|| headers.get("x-github-event"))
        .or_else(|| headers.get("x-gitea-event"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("push")
        .to_string();

    let allowed_events: Vec<String> = events_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    if !allowed_events.is_empty() && !allowed_events.contains(&event_name) {
        return Ok((
            StatusCode::OK,
            Json(json!({ "ignored": true, "reason": "event_filtered" })),
        ));
    }

    let payload: Value = serde_json::from_slice(&body)
        .map_err(|err| CoreError::validation(format!("invalid webhook JSON: {err}")))?;

    let ref_name = if event_name == "pull_request" {
        let action = payload.get("action").and_then(Value::as_str).unwrap_or("");
        if !matches!(action, "opened" | "synchronize" | "reopened") {
            return Ok((
                StatusCode::OK,
                Json(json!({ "ignored": true, "reason": "pr_action_filtered" })),
            ));
        }
        payload
            .pointer("/pull_request/base/ref")
            .and_then(Value::as_str)
            .map(|b| format!("refs/heads/{b}"))
            .unwrap_or_default()
    } else {
        payload
            .get("ref")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    let branch_globs: Vec<String> = branches_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    if !branch_globs.is_empty() {
        let matched = branch_globs.iter().any(|pattern| {
            let normalized = if pattern.starts_with("refs/") {
                pattern.clone()
            } else {
                format!("refs/heads/{pattern}")
            };
            Glob::new(&normalized)
                .ok()
                .map(|g| g.compile_matcher().is_match(&ref_name))
                .unwrap_or(false)
        });
        if !matched {
            return Ok((
                StatusCode::OK,
                Json(json!({ "ignored": true, "reason": "branch_filtered" })),
            ));
        }
    }

    let delivery_id = headers
        .get("x-flamingoo-delivery")
        .or_else(|| headers.get("x-github-delivery"))
        .and_then(|v| v.to_str().ok())
        .map(|d| format!("webhook:{tid_str}:{d}"));

    let tid: TriggerId = tid_str.parse()?;
    let (run_id, deduplicated) = create_run_record(
        &state.db,
        pid,
        Some(tid),
        "webhook",
        delivery_id,
        ref_name,
        BTreeMap::new(),
        50,
        &format!("webhook:{tid}"),
        &state.events,
    )
    .await?;

    if !deduplicated {
        state.dispatcher.refresh_and_wake().await;
    }

    let status = if deduplicated {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((
        status,
        Json(json!({ "run_id": run_id.as_string(), "deduplicated": deduplicated })),
    ))
}
