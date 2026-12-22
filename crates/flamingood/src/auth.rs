//! Authentication primitives: stateless HMAC-SHA256 session cookies (cached `session_epoch`),
//! CSRF header checks, `flg_` API bearer tokens, and `flr_` runner bearer tokens.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::http::{header, HeaderMap, Method};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use flamingoo_core::error::CoreError;
use flamingoo_core::ids::RunnerId;
use flamingoo_core::security::{constant_time_eq, hash_token, MasterKey};
use flamingoo_core::storage::repo_runners::find_runner_by_token_hash;
use flamingoo_core::storage::repo_settings::{bump_session_epoch, get_setting, set_setting};
use flamingoo_core::storage::Database;

type HmacSha256 = Hmac<Sha256>;

pub const SESSION_COOKIE_NAME: &str = "flamingoo_session";
pub const CSRF_HEADER_NAME: &str = "x-flamingoo-csrf";
pub const SESSION_TTL_HOURS: i64 = 24;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionPayload {
    pub username: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub session_epoch: u64,
}

#[derive(Debug, Clone)]
pub enum AuthPrincipal {
    User {
        username: String,
        auth_mode: &'static str,
    },
    Runner {
        runner_id: RunnerId,
    },
}

#[derive(Clone)]
pub struct AuthService {
    session_key: Arc<Zeroizing<[u8; 32]>>,
    session_epoch: Arc<AtomicU64>,
    db: Database,
}

impl AuthService {
    pub async fn init(db: Database, master_key: &MasterKey) -> Result<Self, CoreError> {
        let session_key = Arc::new(master_key.derive_subkey("flamingoo-session-v1"));
        let epoch = match get_setting(db.reader(), "session_epoch").await? {
            Some(v) => v.parse::<u64>().unwrap_or(1),
            None => {
                set_setting(db.writer(), "session_epoch", "1").await?;
                1
            }
        };
        Ok(Self {
            session_key,
            session_epoch: Arc::new(AtomicU64::new(epoch)),
            db,
        })
    }

    pub fn current_epoch(&self) -> u64 {
        self.session_epoch.load(Ordering::Acquire)
    }

    /// Increments `session_epoch` in SQLite and in the cached `AtomicU64` (revoking old cookies).
    pub async fn revoke_all_sessions(&self) -> Result<u64, CoreError> {
        let next = bump_session_epoch(self.db.writer()).await?;
        self.session_epoch.store(next, Ordering::Release);
        Ok(next)
    }

    pub fn sign_session(&self, username: &str) -> Result<String, CoreError> {
        let now = Utc::now();
        let payload = SessionPayload {
            username: username.to_string(),
            issued_at: now.timestamp(),
            expires_at: (now + Duration::hours(SESSION_TTL_HOURS)).timestamp(),
            session_epoch: self.current_epoch(),
        };
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?);
        let sig = self.compute_mac(encoded.as_bytes())?;
        Ok(format!("{encoded}.{}", URL_SAFE_NO_PAD.encode(sig)))
    }

    pub fn verify_session(&self, token: &str) -> Result<SessionPayload, CoreError> {
        let Some((encoded, sig_b64)) = token.split_once('.') else {
            return Err(CoreError::Unauthorized(
                "malformed session cookie".to_string(),
            ));
        };
        let provided_sig = URL_SAFE_NO_PAD.decode(sig_b64).map_err(|_| {
            CoreError::Unauthorized("invalid session signature encoding".to_string())
        })?;
        let expected_sig = self.compute_mac(encoded.as_bytes())?;
        if !constant_time_eq(&expected_sig, &provided_sig) {
            return Err(CoreError::Unauthorized(
                "invalid session signature".to_string(),
            ));
        }
        let raw_payload = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| CoreError::Unauthorized("invalid session payload encoding".to_string()))?;
        let payload: SessionPayload = serde_json::from_slice(&raw_payload)
            .map_err(|_| CoreError::Unauthorized("invalid session payload".to_string()))?;
        if Utc::now().timestamp() > payload.expires_at {
            return Err(CoreError::Unauthorized("session expired".to_string()));
        }
        if payload.session_epoch != self.current_epoch() {
            return Err(CoreError::Unauthorized("session revoked".to_string()));
        }
        Ok(payload)
    }

    fn compute_mac(&self, data: &[u8]) -> Result<Vec<u8>, CoreError> {
        let mut mac = HmacSha256::new_from_slice(&**self.session_key)
            .map_err(|_| CoreError::Crypto("invalid hmac key".to_string()))?;
        mac.update(data);
        Ok(mac.finalize().into_bytes().to_vec())
    }

    /// Authenticates a user request (API bearer token `flg_` OR cookie + CSRF on mutations).
    pub async fn authenticate_user(
        &self,
        method: &Method,
        headers: &HeaderMap,
    ) -> Result<AuthPrincipal, CoreError> {
        if let Some(bearer) = extract_bearer(headers) {
            if bearer.starts_with("flg_") {
                let hash = hash_token(bearer);
                let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
                    "SELECT label, expires_at, revoked_at FROM api_tokens WHERE token_hash = ?",
                )
                .bind(&hash)
                .fetch_optional(self.db.reader())
                .await?;
                if let Some((label, expires_at, revoked_at)) = row {
                    if revoked_at.is_some() {
                        return Err(CoreError::Unauthorized("api token revoked".to_string()));
                    }
                    if let Some(exp) = expires_at {
                        if exp < flamingoo_core::storage::now_iso() {
                            return Err(CoreError::Unauthorized("api token expired".to_string()));
                        }
                    }
                    return Ok(AuthPrincipal::User {
                        username: format!("token:{label}"),
                        auth_mode: "bearer",
                    });
                }
            }
            return Err(CoreError::Unauthorized("invalid bearer token".to_string()));
        }

        if let Some(cookie_val) = extract_cookie(headers, SESSION_COOKIE_NAME) {
            let session = self.verify_session(cookie_val)?;
            let is_mutating = matches!(
                *method,
                Method::POST | Method::PUT | Method::PATCH | Method::DELETE
            );
            if is_mutating {
                let csrf = headers
                    .get(CSRF_HEADER_NAME)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if csrf != "1" {
                    return Err(CoreError::Unauthorized(
                        "missing required X-Flamingoo-CSRF: 1 header".to_string(),
                    ));
                }
            }
            return Ok(AuthPrincipal::User {
                username: session.username,
                auth_mode: "cookie",
            });
        }

        Err(CoreError::Unauthorized(
            "authentication required".to_string(),
        ))
    }

    /// Authenticates a runner request via `Authorization: Bearer flr_<token>`.
    pub async fn authenticate_runner(&self, headers: &HeaderMap) -> Result<RunnerId, CoreError> {
        let Some(bearer) = extract_bearer(headers) else {
            return Err(CoreError::Unauthorized(
                "missing runner bearer token".to_string(),
            ));
        };
        if !bearer.starts_with("flr_") {
            return Err(CoreError::Unauthorized(
                "invalid runner token prefix".to_string(),
            ));
        }
        let hash = hash_token(bearer);
        let Some(runner) = find_runner_by_token_hash(self.db.reader(), &hash).await? else {
            return Err(CoreError::Unauthorized("unknown runner token".to_string()));
        };
        if runner.status == flamingoo_core::state::RunnerStatus::Disabled {
            return Err(CoreError::Unauthorized("runner is disabled".to_string()));
        }
        runner.id.parse()
    }
}

pub fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").map(str::trim)
}

pub fn extract_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name {
                return Some(v.trim());
            }
        }
    }
    None
}
