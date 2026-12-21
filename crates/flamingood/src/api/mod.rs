//! REST + SSE Axum router composition and central `CoreError -> IntoResponse` mapping.

pub mod artifacts;
pub mod auth;
pub mod logs;
pub mod pipelines;
pub mod runners;
pub mod runs;
pub mod secrets;
pub mod system;
pub mod webhooks;

use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::json;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::trace::TraceLayer;

use flamingoo_core::error::CoreError;
use flamingoo_core::security::SecretVault;
use flamingoo_core::storage::Database;

use crate::auth::AuthService;
use crate::config::AppConfig;
use crate::dispatcher::DispatcherHandle;
use crate::events::EventHub;
use crate::static_assets::attach_static_ui;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub vault: Arc<SecretVault>,
    pub auth: AuthService,
    pub dispatcher: DispatcherHandle,
    pub events: EventHub,
    pub config: AppConfig,
}

#[derive(Debug)]
pub struct ApiError(pub CoreError);

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        Self(err)
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        Self(CoreError::from(err))
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        Self(CoreError::from(err))
    }
}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        Self(CoreError::from(err))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, details) = match &self.0 {
            CoreError::Validation { field, .. } => (
                StatusCode::BAD_REQUEST,
                "VALIDATION_ERROR",
                json!({ "field": field }),
            ),
            CoreError::CycleDetected { cycle } => (
                StatusCode::BAD_REQUEST,
                "CYCLE_DETECTED",
                json!({ "cycle": cycle }),
            ),
            CoreError::InvalidTransition { entity, from, to } => (
                StatusCode::CONFLICT,
                "INVALID_TRANSITION",
                json!({ "entity": entity, "from": from, "to": to }),
            ),
            CoreError::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND", json!({})),
            CoreError::Conflict(_) => (StatusCode::CONFLICT, "CONFLICT", json!({})),
            CoreError::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "UNAUTHORIZED", json!({})),
            CoreError::Storage(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "STORAGE_ERROR",
                json!({}),
            ),
            CoreError::Crypto(_) => (StatusCode::INTERNAL_SERVER_ERROR, "CRYPTO_ERROR", json!({})),
            CoreError::Executor(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "EXECUTOR_ERROR",
                json!({}),
            ),
            CoreError::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "IO_ERROR", json!({})),
        };
        let body = json!({
            "error": {
                "code": code,
                "message": self.0.to_string(),
                "details": details,
            }
        });
        (status, Json(body)).into_response()
    }
}

pub fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/healthz", get(system::healthz))
        .route("/readyz", get(system::readyz))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        .route("/pipelines/validate", post(pipelines::validate))
        .route("/pipelines", get(pipelines::list).post(pipelines::create))
        .route(
            "/pipelines/{id_or_slug}",
            get(pipelines::get_one)
                .put(pipelines::update)
                .patch(pipelines::patch_enabled)
                .delete(pipelines::remove),
        )
        .route(
            "/pipelines/{id_or_slug}/triggers",
            get(pipelines::list_triggers),
        )
        .route("/triggers/{trigger_id}", put(pipelines::update_trigger))
        .route("/pipelines/{id_or_slug}/runs", post(runs::trigger_manual))
        .route("/webhooks/{id_or_slug}", post(webhooks::ingress))
        .route("/runs", get(runs::list))
        .route("/runs/{run_id}", get(runs::get_one))
        .route("/runs/{run_id}/cancel", post(runs::cancel))
        .route("/runs/{run_id}/rerun", post(runs::rerun))
        .route("/events/stream", get(runs::events_stream))
        .route(
            "/job-runs/{job_run_id}/logs",
            get(logs::get_logs).post(logs::ingest_logs),
        )
        .route("/job-runs/{job_run_id}/logs/stream", get(logs::stream_logs))
        .route("/job-runs/{job_run_id}/artifacts", post(artifacts::upload))
        .route(
            "/job-runs/{job_run_id}/complete",
            post(runners::complete_job),
        )
        .route("/artifacts", get(artifacts::list))
        .route("/artifacts/{artifact_id}", get(artifacts::get_one))
        .route(
            "/artifacts/{artifact_id}/download",
            get(artifacts::download),
        )
        .route("/runners", get(runners::list).post(runners::register))
        .route("/runners/self", get(runners::self_info))
        .route("/runners/{runner_id}", delete(runners::remove))
        .route("/runners/{runner_id}/drain", post(runners::drain))
        .route("/runners/{runner_id}/undrain", post(runners::undrain))
        .route("/runners/{runner_id}/disable", post(runners::disable))
        .route("/runners/{runner_id}/poll", post(runners::poll))
        .route("/runners/{runner_id}/heartbeat", post(runners::heartbeat))
        .route("/secrets", get(secrets::list).put(secrets::upsert))
        .route("/secrets/{secret_id}", delete(secrets::remove))
        .route(
            "/api-tokens",
            get(system::list_tokens).post(system::create_token),
        )
        .route("/api-tokens/{id}", delete(system::revoke_token))
        .route("/audit-events", get(system::list_audit))
        .route("/system/prune", post(system::prune));

    let max_body = state.config.limits.max_artifact_bytes as usize + 1024 * 1024;
    let ui_dir = state.config.ui_dist_dir.clone();
    let router = Router::new()
        .nest("/api/v1", api)
        .layer(RequestBodyLimitLayer::new(max_body))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    attach_static_ui(router, &ui_dir)
}
