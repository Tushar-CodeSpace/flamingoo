//! System endpoints: `/healthz`, `/readyz`, `/api-tokens`, `/audit-events`, `/system/prune`.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::ApiTokenId;
use flamingoo_core::security::{generate_token, hash_token};
use flamingoo_core::storage::now_iso;
use flamingoo_core::storage::repo_audit::{append_audit, list_audit_events, NewAuditEvent};
use flamingoo_core::storage::repo_settings::insert_api_token;

use crate::api::{ApiError, AppState};
use crate::auth::AuthPrincipal;
use crate::janitor::run_prune;

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub resource_type: Option<String>,
    #[serde(default = "default_audit_limit")]
    pub limit: i64,
}

#[derive(Debug, Deserialize, Default)]
pub struct PruneReq {
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateTokenReq {
    pub label: String,
    pub expires_at: Option<String>,
}

fn default_audit_limit() -> i64 {
    100
}

pub async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") }))
}

pub async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    match state.db.ping().await {
        Ok(()) => (StatusCode::OK, Json(json!({ "ready": true }))),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ready": false })),
        ),
    }
}

pub async fn list_tokens(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let rows: Vec<(String, String, String, Option<String>, Option<String>, String)> =
        sqlx::query_as(
            "SELECT id, label, created_by, expires_at, revoked_at, created_at FROM api_tokens ORDER BY created_at DESC",
        )
        .fetch_all(state.db.reader())
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0,
                "label": r.1,
                "created_by": r.2,
                "expires_at": r.3,
                "revoked_at": r.4,
                "created_at": r.5,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create_token(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Json(req): Json<CreateTokenReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let id = ApiTokenId::new();
    let plaintext = generate_token("flg_")?;
    let hash = hash_token(plaintext.as_str());
    insert_api_token(
        state.db.writer(),
        id,
        &req.label,
        &hash,
        &actor,
        req.expires_at.as_deref(),
    )
    .await?;
    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "api_token.created",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("api_token"),
            resource_id: Some(&id.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "label": req.label }).to_string(),
        },
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "token_meta": {
                "id": id.as_string(),
                "label": req.label,
                "expires_at": req.expires_at,
            },
            "plaintext_token": plaintext.as_str(),
        })),
    ))
}

pub async fn revoke_token(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let now = now_iso();
    sqlx::query("UPDATE api_tokens SET revoked_at = ? WHERE id = ?")
        .bind(&now)
        .bind(&id)
        .execute(state.db.writer())
        .await?;
    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "api_token.revoked",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("api_token"),
            resource_id: Some(&id),
            outcome: "succeeded",
            detail_json: "{}",
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_audit(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let items = list_audit_events(state.db.reader(), q.resource_type.as_deref(), q.limit).await?;
    Ok(Json(json!({ "items": items, "next_cursor": Value::Null })))
}

pub async fn prune(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Json(req): Json<PruneReq>,
) -> Result<Json<Value>, ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let report = run_prune(&state.db, &state.config, req.dry_run, &actor).await?;
    Ok(Json(serde_json::to_value(report)?))
}
