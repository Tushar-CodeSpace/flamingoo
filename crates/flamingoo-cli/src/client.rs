//! Lightweight async HTTP/1.1 JSON client built directly on `hyper` (no `web-sys` dependency).

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use hyper::{Method, Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpStream;

use flamingoo_core::error::CoreError;

/// Default per-request timeout covering the controller's 25s long-poll window.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

fn format_host_header(host: &str, port: Option<u16>) -> String {
    match port {
        Some(p) if p != 80 => format!("{host}:{p}"),
        _ => host.to_string(),
    }
}

#[derive(Clone)]
pub struct ApiClient {
    base_url: String,
    token: Option<String>,
    timeout: Duration,
}

impl ApiClient {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Self {
        let base = base_url.into().trim_end_matches('/').to_string();
        Self {
            base_url: base,
            token,
            timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    pub async fn get_json(&self, path: &str) -> Result<Value, CoreError> {
        self.request_json(Method::GET, path, None).await
    }

    pub async fn post_json(&self, path: &str, body: Option<Value>) -> Result<Value, CoreError> {
        self.request_json(Method::POST, path, body).await
    }

    pub async fn put_json(&self, path: &str, body: Value) -> Result<Value, CoreError> {
        self.request_json(Method::PUT, path, Some(body)).await
    }

    pub async fn delete(&self, path: &str) -> Result<(), CoreError> {
        let _ = self.request_json(Method::DELETE, path, None).await?;
        Ok(())
    }

    pub async fn request_json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, CoreError> {
        let full_url = format!("{}{}", self.base_url, path);
        let uri: Uri = full_url
            .parse()
            .map_err(|err| CoreError::validation(format!("invalid url '{full_url}': {err}")))?;
        let scheme = uri.scheme_str().unwrap_or("http");
        if scheme != "http" {
            return Err(CoreError::validation(
                "flamingoo-cli supports http:// endpoints directly; terminate TLS at a local reverse proxy or tunnel",
            ));
        }
        let host = uri
            .host()
            .ok_or_else(|| CoreError::validation("server URL missing host"))?;
        let port = uri.port_u16().unwrap_or(80);
        let addr = format!("{host}:{port}");
        let host_header = format_host_header(host, uri.port_u16());

        let timeout = self.timeout;
        let stream = tokio::time::timeout(timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| CoreError::Executor(format!("connect to {addr} timed out")))?
            .map_err(|err| CoreError::Executor(format!("connect to {addr} failed: {err}")))?;
        let io = TokioIo::new(stream);
        let (mut sender, conn) =
            tokio::time::timeout(timeout, hyper::client::conn::http1::handshake(io))
                .await
                .map_err(|_| CoreError::Executor("http handshake timed out".to_string()))?
                .map_err(|err| CoreError::Executor(format!("http handshake failed: {err}")))?;
        tokio::spawn(async move {
            if let Err(err) = conn.await {
                tracing::debug!(error = %err, "http client connection closed with error");
            }
        });

        let payload_bytes = match body {
            Some(v) => Bytes::from(v.to_string()),
            None => Bytes::new(),
        };
        let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
        let mut req_builder = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header(HOST, host_header);
        if !payload_bytes.is_empty() {
            req_builder = req_builder.header(CONTENT_TYPE, "application/json");
        }
        if let Some(tok) = &self.token {
            req_builder = req_builder.header(AUTHORIZATION, format!("Bearer {tok}"));
        }
        let req = req_builder
            .body(Full::new(payload_bytes))
            .map_err(|err| CoreError::Executor(format!("request build failed: {err}")))?;

        let (status, bytes) = tokio::time::timeout(timeout, async {
            let resp = sender
                .send_request(req)
                .await
                .map_err(|err| CoreError::Executor(format!("http request failed: {err}")))?;
            let status = resp.status();
            let bytes = resp
                .into_body()
                .collect()
                .await
                .map_err(|err| CoreError::Executor(format!("response read failed: {err}")))?
                .to_bytes();
            Ok::<_, CoreError>((status, bytes))
        })
        .await
        .map_err(|_| CoreError::Executor("http request timed out".to_string()))??;

        if status == StatusCode::NO_CONTENT || bytes.is_empty() {
            if status.is_success() {
                return Ok(Value::Null);
            }
            return Err(CoreError::Executor(format!("HTTP {status}")));
        }

        let val: Value = serde_json::from_slice(&bytes).map_err(|err| {
            CoreError::Executor(format!("invalid JSON response ({status}): {err}"))
        })?;
        if !status.is_success() {
            let msg = val
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            return Err(CoreError::Executor(format!("HTTP {status}: {msg}")));
        }
        Ok(val)
    }
}

#[cfg(test)]
mod tests {
    use super::format_host_header;

    #[test]
    fn formats_host_header_with_non_default_port() {
        assert_eq!(
            format_host_header("127.0.0.1", Some(8080)),
            "127.0.0.1:8080"
        );
        assert_eq!(
            format_host_header("example.local", Some(80)),
            "example.local"
        );
        assert_eq!(format_host_header("example.local", None), "example.local");
    }
}
