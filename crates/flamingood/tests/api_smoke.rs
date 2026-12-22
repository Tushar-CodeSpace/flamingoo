//! End-to-end API smoke test covering auth, CSRF, secrets, pipelines, webhooks (HMAC + dedupe),
//! runner registration/self-discovery/poll/logs (idempotent)/complete, concurrency groups, and prune.

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use zeroize::Zeroizing;

use flamingoo_core::security::{hash_password, MasterKey, SecretVault};
use flamingoo_core::storage::repo_settings::set_setting;
use flamingoo_core::storage::Database;
use flamingood::api::{build_router, AppState};
use flamingood::auth::AuthService;
use flamingood::config::AppConfig;
use flamingood::dispatcher::DispatcherHandle;
use flamingood::events::EventHub;

async fn setup_app() -> (axum::Router, tempfile::TempDir, CancellationToken) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = AppConfig {
        instance_id: "smoke-test".to_string(),
        data_dir: dir.path().to_path_buf(),
        log_dir: dir.path().join("logs"),
        ui_dist_dir: dir.path().join("ui-dist-missing"),
        ..Default::default()
    };
    let db = Database::open(&cfg.db_path()).await.unwrap();
    let master = MasterKey::generate();
    let vault = Arc::new(SecretVault::new(&master, 1));
    let hash = hash_password(Zeroizing::new("admin-pass-123".to_string()))
        .await
        .unwrap();
    set_setting(db.writer(), "admin_username", "admin")
        .await
        .unwrap();
    set_setting(db.writer(), "admin_password_hash", &hash)
        .await
        .unwrap();

    let auth = AuthService::init(db.clone(), &master).await.unwrap();
    let events = EventHub::new();
    let cancel = CancellationToken::new();
    let dispatcher = DispatcherHandle::spawn(db.clone(), Arc::clone(&vault), 4, 45, cancel.clone());
    let state = AppState {
        db,
        vault,
        auth,
        dispatcher,
        events,
        config: cfg,
    };
    (build_router(state), dir, cancel)
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    headers: Vec<(&str, String)>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let req = if let Some(b) = body {
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, resp_headers, val)
}

fn sign_hmac(secret: &str, payload: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(payload);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

#[tokio::test]
async fn full_api_lifecycle_smoke_test() {
    let (app, _dir, cancel) = setup_app().await;

    // 1. Health & readiness
    let (st, _, _) = send_json(&app, Method::GET, "/api/v1/healthz", vec![], None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = send_json(&app, Method::GET, "/api/v1/readyz", vec![], None).await;
    assert_eq!(st, StatusCode::OK);

    // 2. Unauthenticated mutation rejected
    let (st, _, _) = send_json(&app, Method::GET, "/api/v1/pipelines", vec![], None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 3. Login + CSRF check on cookie mutation
    let (st, hdrs, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        vec![],
        Some(json!({ "username": "admin", "password": "admin-pass-123" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cookie = hdrs
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // Missing CSRF header must be rejected
    let (st, _, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/secrets",
        vec![("cookie", cookie.clone())],
        Some(json!({ "scope": "global", "name": "WH_SECRET", "value": "wh-secret-123456" })),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // With CSRF header succeeds
    let auth_hdrs = vec![
        ("cookie", cookie.clone()),
        ("x-flamingoo-csrf", "1".to_string()),
    ];
    let (st, _, sec) = send_json(
        &app,
        Method::PUT,
        "/api/v1/secrets",
        auth_hdrs.clone(),
        Some(json!({ "scope": "global", "name": "WH_SECRET", "value": "wh-secret-123456" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let secret_id = sec["id"].as_str().unwrap().to_string();

    // 4. Create pipeline with webhook + concurrency group
    let yaml = r#"
schema_version: 1
name: smoke-ci
on:
  manual:
    enabled: true
  webhook:
    enabled: true
    events: [push, pull_request]
    branches: [main]
concurrency:
  group: "smoke-${{ trigger.ref_name }}"
  max_parallel: 1
jobs:
  build:
    runs_on: [self-hosted, linux, shell]
    secrets: [WH_SECRET]
    outputs:
      greeting: "${{ steps.s1.outputs.greeting }}"
    steps:
      - id: s1
        name: Build
        run: echo ok
  verify:
    needs: [build]
    runs_on: [self-hosted, linux, shell]
    steps:
      - id: s2
        name: Verify
        run: echo verify
"#;
    let (st, _, pipe) = send_json(
        &app,
        Method::POST,
        "/api/v1/pipelines",
        auth_hdrs.clone(),
        Some(json!({ "slug": "smoke-ci", "yaml_source": yaml, "enabled": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pid = pipe["id"].as_str().unwrap().to_string();

    // 5. Attach webhook secret and verify fail-closed + HMAC + dedupe + PR action filter
    let (_, _, triggers) = send_json(
        &app,
        Method::GET,
        "/api/v1/pipelines/smoke-ci/triggers",
        auth_hdrs.clone(),
        None,
    )
    .await;
    let wh_tid = triggers["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "webhook")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Before attaching secret, webhook fails closed (401)
    let raw_push = br#"{"ref":"refs/heads/main"}"#;
    let (st, _, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/webhooks/smoke-ci",
        vec![],
        Some(serde_json::from_slice(raw_push).unwrap()),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, _) = send_json(
        &app,
        Method::PUT,
        &format!("/api/v1/triggers/{wh_tid}"),
        auth_hdrs.clone(),
        Some(json!({ "secret_id": secret_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let body_bytes = serde_json::to_vec(&json!({"ref":"refs/heads/main"})).unwrap();
    let sig = sign_hmac("wh-secret-123456", &body_bytes);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/webhooks/smoke-ci")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", &sig)
        .header("x-github-event", "push")
        .header("x-github-delivery", "deliv-001")
        .body(Body::from(body_bytes.clone()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let wh_body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 65536).await.unwrap()).unwrap();
    let run_id = wh_body["run_id"].as_str().unwrap().to_string();

    // Duplicate delivery is deduplicated
    let req_dup = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/webhooks/smoke-ci")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", &sig)
        .header("x-github-event", "push")
        .header("x-github-delivery", "deliv-001")
        .body(Body::from(body_bytes))
        .unwrap();
    let resp_dup = app.clone().oneshot(req_dup).await.unwrap();
    assert_eq!(resp_dup.status(), StatusCode::OK);
    let dup_body: Value =
        serde_json::from_slice(&to_bytes(resp_dup.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(dup_body["deduplicated"], true);
    assert_eq!(dup_body["run_id"], run_id);

    // Closed PR is ignored
    let pr_bytes =
        serde_json::to_vec(&json!({"action":"closed","pull_request":{"base":{"ref":"main"}}}))
            .unwrap();
    let pr_sig = sign_hmac("wh-secret-123456", &pr_bytes);
    let req_pr = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/webhooks/smoke-ci")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", pr_sig)
        .header("x-github-event", "pull_request")
        .body(Body::from(pr_bytes))
        .unwrap();
    let resp_pr = app.clone().oneshot(req_pr).await.unwrap();
    assert_eq!(resp_pr.status(), StatusCode::OK);
    let pr_val: Value =
        serde_json::from_slice(&to_bytes(resp_pr.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(pr_val["ignored"], true);

    // 6. Register runner, self-discover via /runners/self, poll, ingest idempotent logs, complete
    let (st, _, reg) = send_json(
        &app,
        Method::POST,
        "/api/v1/runners",
        auth_hdrs.clone(),
        Some(json!({
            "name": "worker-1",
            "labels": ["self-hosted", "linux", "shell"],
            "max_concurrency": 2,
            "executor_kinds": ["shell"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let runner_tok = reg["enrollment_token"].as_str().unwrap().to_string();
    let runner_hdrs = vec![("authorization", format!("Bearer {runner_tok}"))];

    let (st, _, self_val) = send_json(
        &app,
        Method::GET,
        "/api/v1/runners/self",
        runner_hdrs.clone(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let runner_id = self_val["id"].as_str().unwrap().to_string();

    let (st, _, polled) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/runners/{runner_id}/poll"),
        runner_hdrs.clone(),
        Some(json!({ "available_slots": 2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let job = &polled["jobs"][0]["job"];
    let job_id = job["job_run_id"].as_str().unwrap().to_string();
    let lease_token = job["lease_token"].as_str().unwrap().to_string();
    assert_eq!(
        polled["jobs"][0]["secrets"]["WH_SECRET"],
        "wh-secret-123456"
    );

    // Ingest log batch twice -> idempotent watermark keeps seq=1 once
    let log_batch = json!({
        "lease_token": lease_token,
        "events": [
            { "seq": 1, "timestamp_ms": 1, "stream": "stdout", "step_id": "s1", "text": "hello" }
        ]
    });
    let (st, _, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/job-runs/{job_id}/logs"),
        runner_hdrs.clone(),
        Some(log_batch.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let (st, _, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/job-runs/{job_id}/logs"),
        runner_hdrs.clone(),
        Some(log_batch),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let (st, _, fetched_logs) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/job-runs/{job_id}/logs"),
        auth_hdrs.clone(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fetched_logs["items"].as_array().unwrap().len(), 1);

    // Complete build job with output -> verify job receives needs_outputs
    let (st, _, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/job-runs/{job_id}/complete"),
        runner_hdrs.clone(),
        Some(json!({
            "lease_token": lease_token,
            "report": {
                "final_state": "succeeded",
                "exit_code": 0,
                "failure_reason": null,
                "steps": [],
                "outputs": { "greeting": "hello world!" }
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Poll & complete verify job -> run succeeds
    let (st, _, polled2) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/runners/{runner_id}/poll"),
        runner_hdrs.clone(),
        Some(json!({ "available_slots": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let j2 = &polled2["jobs"][0]["job"];
    assert_eq!(j2["job_key"], "verify");
    assert_eq!(j2["needs_outputs"]["build"]["greeting"], "hello world!");
    let (st, _, done2) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/job-runs/{}/complete", j2["job_run_id"].as_str().unwrap()),
        runner_hdrs,
        Some(json!({
            "lease_token": j2["lease_token"].as_str().unwrap(),
            "report": { "final_state": "succeeded", "exit_code": 0, "failure_reason": null, "steps": [] }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(done2["run_state"], "succeeded");

    // Run detail API exposes persisted job outputs
    let (st, _, run_detail) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/runs/{run_id}"),
        auth_hdrs.clone(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let build_job = run_detail["job_runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["job_key"] == "build")
        .unwrap();
    assert_eq!(build_job["outputs"]["greeting"], "hello world!");

    // 7. Prune, audit events, and pipeline cascade delete
    let (st, _, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/system/prune",
        auth_hdrs.clone(),
        Some(json!({ "dry_run": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, audit) = send_json(
        &app,
        Method::GET,
        "/api/v1/audit-events",
        auth_hdrs.clone(),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!audit["items"].as_array().unwrap().is_empty());

    let (st, _, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/pipelines/{pid}"),
        auth_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    cancel.cancel();
}
