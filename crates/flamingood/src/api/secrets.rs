//! Secrets metadata endpoints (never returns plaintext or ciphertext).

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::PipelineId;
use flamingoo_core::security::redactor::validate_secret_length;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};
use flamingoo_core::storage::repo_secrets::upsert_secret;

use crate::api::{ApiError, AppState};
use crate::auth::AuthPrincipal;

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub scope: Option<String>,
    pub pipeline_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpsertSecretReq {
    pub scope: String,
    pub pipeline_id: Option<String>,
    pub name: String,
    pub value: String,
    pub description: Option<String>,
    #[serde(default)]
    pub allow_short_secret: bool,
}

pub async fn list(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let rows: Vec<(String, String, Option<String>, String, i64, Option<String>, String, String, String)> =
        sqlx::query_as(
            r#"
            SELECT id, scope, pipeline_id, name, key_version, description, created_by, created_at, updated_at
            FROM secrets
            WHERE (? IS NULL OR scope = ?)
              AND (? IS NULL OR pipeline_id = ?)
            ORDER BY scope ASC, name ASC
            "#,
        )
        .bind(q.scope.as_deref())
        .bind(q.scope.as_deref())
        .bind(q.pipeline_id.as_deref())
        .bind(q.pipeline_id.as_deref())
        .fetch_all(state.db.reader())
        .await?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0,
                "scope": r.1,
                "pipeline_id": r.2,
                "name": r.3,
                "key_version": r.4,
                "description": r.5,
                "created_by": r.6,
                "created_at": r.7,
                "updated_at": r.8,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn upsert(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Json(req): Json<UpsertSecretReq>,
) -> Result<Json<Value>, ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    if req.scope != "global" && req.scope != "pipeline" {
        return Err(ApiError(CoreError::validation_field(
            "scope",
            "scope must be 'global' or 'pipeline'",
        )));
    }
    let warning = validate_secret_length(&req.name, &req.value, req.allow_short_secret)?;
    let pid: Option<PipelineId> = match (req.scope.as_str(), req.pipeline_id.as_deref()) {
        ("global", None) => None,
        ("pipeline", Some(p)) => Some(p.parse()?),
        _ => {
            return Err(ApiError(CoreError::validation(
                "pipeline_id must be set iff scope='pipeline'",
            )));
        }
    };

    let id = upsert_secret(
        state.db.writer(),
        &state.vault,
        &req.scope,
        pid,
        &req.name,
        &req.value,
        req.description.as_deref(),
        &actor,
    )
    .await?;

    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "secret.upserted",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("secret"),
            resource_id: Some(&id.as_string()),
            outcome: "succeeded",
            detail_json: &json!({ "scope": req.scope, "name": req.name }).to_string(),
        },
    )
    .await;

    Ok(Json(json!({
        "id": id.as_string(),
        "scope": req.scope,
        "pipeline_id": pid.map(|p| p.as_string()),
        "name": req.name,
        "warning": warning.map(|w| w.message),
    })))
}

pub async fn remove(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(secret_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let actor = match state.auth.authenticate_user(&method, &headers).await? {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => {
            return Err(ApiError(CoreError::Unauthorized(
                "user auth required".to_string(),
            )));
        }
    };
    let res = sqlx::query("DELETE FROM secrets WHERE id = ?")
        .bind(&secret_id)
        .execute(state.db.writer())
        .await?;
    if res.rows_affected() == 0 {
        return Err(ApiError(CoreError::NotFound(format!("secret {secret_id}"))));
    }
    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "secret.deleted",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("secret"),
            resource_id: Some(&secret_id),
            outcome: "succeeded",
            detail_json: "{}",
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}
