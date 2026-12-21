//! Artifact listing, metadata, streaming multipart upload (with on-upload tar validation),
//! and lease-scoped download authorization.

use axum::body::Body;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::{ArtifactId, JobRunId, RunId};
use flamingoo_core::security::constant_time_eq;
use flamingoo_core::storage::db::format_iso;
use flamingoo_core::storage::repo_artifacts::{insert_artifact, is_runner_authorized_for_artifact};
use flamingoo_core::workspace::validate_artifact_tar;

use crate::api::{ApiError, AppState};
use crate::auth::extract_bearer;

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub run_id: Option<String>,
    pub name: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

fn default_limit() -> i64 {
    50
}

pub async fn list(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let rows: Vec<(String, String, String, String, String, i64, i64, String, String)> =
        sqlx::query_as(
            r#"
            SELECT id, run_id, job_run_id, name, sha256, size_bytes, file_count, expires_at, created_at
            FROM artifacts
            WHERE deleted_at IS NULL
              AND (? IS NULL OR run_id = ?)
              AND (? IS NULL OR name = ?)
            ORDER BY created_at DESC
            LIMIT ?
            "#,
        )
        .bind(q.run_id.as_deref())
        .bind(q.run_id.as_deref())
        .bind(q.name.as_deref())
        .bind(q.name.as_deref())
        .bind(q.limit.clamp(1, 200))
        .fetch_all(state.db.reader())
        .await?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0,
                "run_id": r.1,
                "job_run_id": r.2,
                "name": r.3,
                "sha256": r.4,
                "size_bytes": r.5,
                "file_count": r.6,
                "expires_at": r.7,
                "created_at": r.8,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn get_one(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(artifact_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let _ = state.auth.authenticate_user(&method, &headers).await?;
    let row: Option<(String, String, String, String, String, i64, i64, String, String)> =
        sqlx::query_as(
            r#"
            SELECT id, run_id, job_run_id, name, sha256, size_bytes, file_count, expires_at, created_at
            FROM artifacts WHERE id = ? AND deleted_at IS NULL
            "#,
        )
        .bind(&artifact_id)
        .fetch_optional(state.db.reader())
        .await?;
    let Some(r) = row else {
        return Err(ApiError(CoreError::NotFound(format!(
            "artifact {artifact_id}"
        ))));
    };
    Ok(Json(json!({
        "id": r.0,
        "run_id": r.1,
        "job_run_id": r.2,
        "name": r.3,
        "sha256": r.4,
        "size_bytes": r.5,
        "file_count": r.6,
        "expires_at": r.7,
        "created_at": r.8,
    })))
}

pub async fn download(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(artifact_id): Path<String>,
) -> Result<Response, ApiError> {
    let aid: ArtifactId = artifact_id.parse()?;
    let is_runner = extract_bearer(&headers).is_some_and(|b| b.starts_with("flr_"));
    if is_runner {
        let runner_id = state.auth.authenticate_runner(&headers).await?;
        if !is_runner_authorized_for_artifact(state.db.reader(), runner_id, aid).await? {
            return Err(ApiError(CoreError::Unauthorized(
                "runner has no active lease declaring this artifact".to_string(),
            )));
        }
    } else {
        let _ = state.auth.authenticate_user(&method, &headers).await?;
    }

    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT name, storage_rel_path, sha256 FROM artifacts WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(aid.as_string())
    .fetch_optional(state.db.reader())
    .await?;
    let Some((name, rel_path, sha256)) = row else {
        return Err(ApiError(CoreError::NotFound(format!("artifact {aid}"))));
    };

    let full = state.config.artifacts_dir().join(&rel_path);
    let file = tokio::fs::File::open(&full)
        .await
        .map_err(|_| CoreError::NotFound(format!("artifact file missing: {aid}")))?;
    let stream = ReaderStream::new(file);
    let mut resp = (StatusCode::OK, Body::from_stream(stream)).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{name}.tar.gz\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{sha256}\"")) {
        resp.headers_mut().insert(header::ETAG, etag);
    }
    Ok(resp)
}

pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_run_id): Path<String>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let runner_id = state.auth.authenticate_runner(&headers).await?;
    let jid: JobRunId = job_run_id.parse()?;

    let lease_header = headers
        .get("x-lease-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let artifact_name = headers
        .get("x-artifact-name")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| CoreError::validation("missing X-Artifact-Name header"))?
        .to_string();
    let retention_days: i64 = headers
        .get("x-retention-days")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(i64::from(state.config.retention.artifact_default_days))
        .clamp(1, 365);

    let row: Option<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT run_id, runner_id, lease_token FROM job_runs WHERE id = ?")
            .bind(jid.as_string())
            .fetch_optional(state.db.reader())
            .await?;
    let Some((run_id_str, owner_opt, lease_opt)) = row else {
        return Err(ApiError(CoreError::NotFound(format!("job_run {jid}"))));
    };
    if owner_opt.as_deref() != Some(runner_id.as_string().as_str())
        || !constant_time_eq(
            lease_opt.unwrap_or_default().as_bytes(),
            lease_header.as_bytes(),
        )
    {
        return Err(ApiError(CoreError::Unauthorized(
            "invalid job lease".to_string(),
        )));
    }

    let aid = ArtifactId::new();
    let rid: RunId = run_id_str.parse()?;
    let rel_path = format!("{rid}/{aid}.tar.gz");
    let final_path = state.config.artifacts_dir().join(&rel_path);
    let tmp_path = final_path.with_extension("tar.gz.part");
    if let Some(parent) = final_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let max_bytes = state.config.limits.max_artifact_bytes;
    let mut size_bytes = 0u64;
    let mut hasher = Sha256::new();
    let mut wrote_any = false;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|err| CoreError::validation(format!("multipart error: {err}")))?
    {
        if field.name() != Some("file") && wrote_any {
            continue;
        }
        let mut out = tokio::fs::File::create(&tmp_path).await?;
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|err| CoreError::validation(format!("upload chunk error: {err}")))?
        {
            size_bytes = size_bytes.saturating_add(chunk.len() as u64);
            if size_bytes > max_bytes {
                drop(out);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(ApiError(CoreError::validation(
                    "artifact exceeds max size limit",
                )));
            }
            hasher.update(&chunk);
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        wrote_any = true;
        break;
    }

    if !wrote_any {
        return Err(ApiError(CoreError::validation(
            "missing multipart artifact file",
        )));
    }

    // Validate tar safety on upload before committing file or DB metadata.
    let file_count = match validate_artifact_tar(
        tmp_path.clone(),
        state.config.limits.max_extracted_bytes,
    )
    .await
    {
        Ok(cnt) => cnt,
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(ApiError(err));
        }
    };

    tokio::fs::rename(&tmp_path, &final_path).await?;
    let sha256 = hex::encode(hasher.finalize());
    let expires_at = format_iso(Utc::now() + Duration::days(retention_days));

    insert_artifact(
        state.db.writer(),
        aid,
        rid,
        jid,
        &artifact_name,
        &rel_path,
        &sha256,
        size_bytes,
        file_count,
        &expires_at,
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": aid.as_string(),
            "run_id": rid.as_string(),
            "job_run_id": jid.as_string(),
            "name": artifact_name,
            "sha256": sha256,
            "size_bytes": size_bytes,
            "file_count": file_count,
            "expires_at": expires_at,
        })),
    ))
}
