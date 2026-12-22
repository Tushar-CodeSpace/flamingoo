//! Auth endpoints: `/auth/login`, `/auth/logout`, `/auth/me`.

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use flamingoo_core::error::CoreError;
use flamingoo_core::security::verify_password;
use flamingoo_core::storage::repo_audit::{append_audit, NewAuditEvent};
use flamingoo_core::storage::repo_settings::get_setting;

use crate::api::{ApiError, AppState};
use crate::auth::{AuthPrincipal, SESSION_COOKIE_NAME};

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    let expected_user = get_setting(state.db.reader(), "admin_username")
        .await?
        .unwrap_or_else(|| "admin".to_string());
    let stored_hash = get_setting(state.db.reader(), "admin_password_hash").await?;

    let valid = if req.username == expected_user {
        if let Some(hash) = stored_hash {
            verify_password(Zeroizing::new(req.password), hash).await?
        } else {
            false
        }
    } else {
        false
    };

    if !valid {
        let _ = append_audit(
            state.db.writer(),
            NewAuditEvent {
                event_type: "auth.login_failed",
                actor: &req.username,
                actor_ip: None,
                resource_type: Some("auth"),
                resource_id: None,
                outcome: "denied",
                detail_json: "{}",
            },
        )
        .await;
        return Err(ApiError(CoreError::Unauthorized(
            "invalid credentials".to_string(),
        )));
    }

    let cookie_token = state.auth.sign_session(&req.username)?;
    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "auth.login_succeeded",
            actor: &req.username,
            actor_ip: None,
            resource_type: Some("auth"),
            resource_id: None,
            outcome: "succeeded",
            detail_json: "{}",
        },
    )
    .await;

    let cookie = format!("{SESSION_COOKIE_NAME}={cookie_token}; Path=/; HttpOnly; SameSite=Strict");
    let mut resp = (
        StatusCode::OK,
        Json(json!({ "username": req.username, "csrf_required": true })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

pub async fn logout(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let principal = state.auth.authenticate_user(&method, &headers).await?;
    let actor = match principal {
        AuthPrincipal::User { username, .. } => username,
        AuthPrincipal::Runner { .. } => "runner".to_string(),
    };
    state.auth.revoke_all_sessions().await?;
    let _ = append_audit(
        state.db.writer(),
        NewAuditEvent {
            event_type: "auth.logout",
            actor: &actor,
            actor_ip: None,
            resource_type: Some("auth"),
            resource_id: None,
            outcome: "succeeded",
            detail_json: "{}",
        },
    )
    .await;

    let clear = format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0");
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if let Ok(val) = HeaderValue::from_str(&clear) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

pub async fn me(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let principal = state.auth.authenticate_user(&method, &headers).await?;
    match principal {
        AuthPrincipal::User {
            username,
            auth_mode,
        } => Ok(Json(
            json!({ "username": username, "auth_mode": auth_mode }),
        )),
        AuthPrincipal::Runner { .. } => Err(ApiError(CoreError::Unauthorized(
            "user auth required".to_string(),
        ))),
    }
}
