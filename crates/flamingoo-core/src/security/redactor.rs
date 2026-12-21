//! Streaming Aho-Corasick secret redactor with sliding chunk-boundary overlap.

use aho_corasick::{AhoCorasick, MatchKind};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use zeroize::Zeroizing;

use crate::error::CoreError;

pub const MIN_SECRET_BYTES: usize = 6;
pub const WARN_SECRET_BYTES: usize = 8;
pub const MIN_MULTILINE_BYTES: usize = 16;
const REPLACEMENT: &[u8] = b"[REDACTED]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactorWarning {
    pub secret_name: String,
    pub message: String,
}

/// Validates a secret value against length policy before storing it.
pub fn validate_secret_length(
    name: &str,
    value: &str,
    allow_short_secret: bool,
) -> Result<Option<RedactorWarning>, CoreError> {
    let len = value.len();
    if len == 0 {
        return Err(CoreError::validation_field(
            "value",
            format!("secret '{name}' cannot be empty"),
        ));
    }
    if len < MIN_SECRET_BYTES && !allow_short_secret {
        return Err(CoreError::validation_field(
            "value",
            format!(
                "secret '{name}' is shorter than {MIN_SECRET_BYTES} bytes; pass allow_short_secret=true to override"
            ),
        ));
    }
    if len < WARN_SECRET_BYTES {
        return Ok(Some(RedactorWarning {
            secret_name: name.to_string(),
            message: format!(
                "secret '{name}' is shorter than {WARN_SECRET_BYTES} bytes and may cause noisy log redactions"
            ),
        }));
    }
    Ok(None)
}

/// Redacts raw, base64 (std/url, padded/unpadded), percent-encoded (upper/lower),
/// JSON-escaped, and multi-line PEM/SSH body-line secret variants across stream chunks.
pub struct SecretRedactor {
    automaton: Option<AhoCorasick>,
    max_pattern_len: usize,
    pending: Vec<u8>,
}

impl SecretRedactor {
    pub fn from_secrets<'a>(
        values: impl IntoIterator<Item = &'a Zeroizing<String>>,
    ) -> Result<Self, CoreError> {
        let mut patterns: Vec<Vec<u8>> = Vec::new();
        for secret in values {
            collect_variants(secret.as_str(), &mut patterns);
        }
        patterns.sort();
        patterns.dedup();
        let max_pattern_len = patterns.iter().map(Vec::len).max().unwrap_or(0);

        let automaton = if patterns.is_empty() {
            None
        } else {
            Some(
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(&patterns)
                    .map_err(|err| CoreError::Crypto(format!("failed to build redactor: {err}")))?,
            )
        };

        Ok(Self {
            automaton,
            max_pattern_len,
            pending: Vec::new(),
        })
    }

    /// Consumes a chunk of stdout/stderr bytes and returns redacted bytes safe to emit.
    /// Holds up to `max_pattern_len - 1` trailing bytes to catch secrets split across chunks.
    pub fn process_chunk(&mut self, chunk: &[u8]) -> Vec<u8> {
        let Some(ac) = &self.automaton else {
            return chunk.to_vec();
        };
        if chunk.is_empty() {
            return Vec::new();
        }
        self.pending.extend_from_slice(chunk);

        let keep = self.max_pattern_len.saturating_sub(1);
        if self.pending.len() <= keep {
            return Vec::new();
        }

        let mut redacted = Vec::with_capacity(self.pending.len());
        ac.redact_into(&self.pending, &mut redacted);

        // If the unredacted tail might hold a partial match prefix, keep the trailing window.
        let safe_emit = redacted.len().saturating_sub(keep);
        if self.pending.len() > keep {
            let tail_start = self.pending.len() - keep;
            // Re-run only if we haven't already matched inside the tail: conservative approach
            // is to emit up to the first safe byte when no match crosses the boundary.
            if let Some(m) = ac.find(&self.pending[tail_start..]) {
                let _ = m;
                let mut out = Vec::new();
                let prefix_len = self.pending.len() - keep;
                ac.redact_into(&self.pending[..prefix_len], &mut out);
                let tail = self.pending.split_off(prefix_len);
                self.pending = tail;
                return out;
            }
        }
        let remainder = redacted.split_off(safe_emit);
        self.pending = remainder;
        redacted
    }

    /// Flushes remaining buffered bytes at EOF.
    pub fn finish(&mut self) -> Vec<u8> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let buf = std::mem::take(&mut self.pending);
        match &self.automaton {
            Some(ac) => {
                let mut out = Vec::with_capacity(buf.len());
                ac.redact_into(&buf, &mut out);
                out
            }
            None => buf,
        }
    }

    /// Convenience helper for redacting a complete single string.
    pub fn redact_str(&self, text: &str) -> String {
        match &self.automaton {
            Some(ac) => {
                let mut out = Vec::with_capacity(text.len());
                ac.redact_into(text.as_bytes(), &mut out);
                String::from_utf8_lossy(&out).into_owned()
            }
            None => text.to_string(),
        }
    }
}

fn collect_variants(raw: &str, out: &mut Vec<Vec<u8>>) {
    if raw.len() < MIN_SECRET_BYTES {
        return;
    }
    push_single_variants(raw, out);

    // Multi-line PEM/SSH secrets: also redact individual body lines >= 16 bytes.
    if raw.contains('\n') {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.len() >= MIN_MULTILINE_BYTES && !trimmed.starts_with("-----") {
                push_single_variants(trimmed, out);
            }
        }
    }
}

fn push_single_variants(s: &str, out: &mut Vec<Vec<u8>>) {
    let bytes = s.as_bytes();
    out.push(bytes.to_vec());
    out.push(STANDARD.encode(bytes).into_bytes());
    out.push(STANDARD_NO_PAD.encode(bytes).into_bytes());
    out.push(URL_SAFE.encode(bytes).into_bytes());
    out.push(URL_SAFE_NO_PAD.encode(bytes).into_bytes());

    let url_upper = percent_encode(bytes, true);
    let url_lower = percent_encode(bytes, false);
    if url_upper != bytes {
        out.push(url_upper);
    }
    if url_lower != bytes {
        out.push(url_lower);
    }

    if let Ok(json_escaped) = serde_json::to_string(s) {
        if json_escaped.len() >= 2 {
            let inner = &json_escaped[1..json_escaped.len() - 1];
            if inner.as_bytes() != bytes {
                out.push(inner.as_bytes().to_vec());
            }
        }
    }
}

fn percent_encode(bytes: &[u8], upper: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b);
        } else {
            let hex_digits = if upper {
                format!("%{b:02X}")
            } else {
                format!("%{b:02x}")
            };
            out.extend_from_slice(hex_digits.as_bytes());
        }
    }
    out
}

trait ReplaceBytes {
    fn redact_into(&self, input: &[u8], out: &mut Vec<u8>);
}

impl ReplaceBytes for AhoCorasick {
    fn redact_into(&self, input: &[u8], out: &mut Vec<u8>) {
        self.replace_all_with_bytes(input, out, |_mat, _bytes, dst| {
            dst.extend_from_slice(REPLACEMENT);
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_split_chunks_and_encodings() {
        let secret = Zeroizing::new("super+secret/value=123".to_string());
        let b64_unpadded = URL_SAFE_NO_PAD.encode(secret.as_bytes());
        let url_lower = String::from_utf8(percent_encode(secret.as_bytes(), false)).unwrap();
        let line = format!(
            "raw={} b64={b64_unpadded} url={url_lower}\n",
            secret.as_str()
        );

        // Feed 1-byte chunks to stress sliding overlap boundary handling.
        let mut redactor = SecretRedactor::from_secrets([&secret]).unwrap();
        let mut out = Vec::new();
        for b in line.as_bytes() {
            out.extend_from_slice(&redactor.process_chunk(&[*b]));
        }
        out.extend_from_slice(&redactor.finish());
        let result = String::from_utf8(out).unwrap();
        assert!(!result.contains(secret.as_str()));
        assert!(!result.contains(&b64_unpadded));
        assert!(!result.contains(&url_lower));
        assert!(result.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_multiline_pem_body_lines() {
        let pem = Zeroizing::new(
            "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\n-----END PRIVATE KEY-----\n"
                .to_string(),
        );
        let redactor = SecretRedactor::from_secrets([&pem]).unwrap();
        let cleaned = redactor.redact_str("leaked MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw here");
        assert!(!cleaned.contains("MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw"));
        assert!(cleaned.contains("[REDACTED]"));
    }

    #[test]
    fn enforces_secret_length_policy() {
        assert!(validate_secret_length("SHORT", "abc", false).is_err());
        assert!(validate_secret_length("SHORT", "abc", true)
            .unwrap()
            .is_some());
        assert!(validate_secret_length("WARN", "123456", false)
            .unwrap()
            .is_some());
        assert!(validate_secret_length("GOOD", "12345678", false)
            .unwrap()
            .is_none());
    }
}
