//! Constant-time HMAC-SHA256 webhook signature checks and bearer token helpers.

use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::error::CoreError;

type HmacSha256 = Hmac<Sha256>;

/// Constant-time equality comparison for byte slices.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// Verifies a GitHub/Flamingoo `sha256=<64 hex>` signature over `raw_body`.
pub fn verify_webhook_signature(secret: &str, raw_body: &[u8], header_value: &str) -> bool {
    let Some(hex_sig) = header_value.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_sig) else {
        return false;
    };
    if provided.len() != 32 {
        return false;
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(raw_body);
    let expected = mac.finalize().into_bytes();
    constant_time_eq(&expected, &provided)
}

/// Generates a prefixed CSPRNG bearer token (e.g., `flg_` for API, `flr_` for runners).
pub fn generate_token(prefix: &str) -> Result<Zeroizing<String>, CoreError> {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    Ok(Zeroizing::new(format!("{prefix}{}", hex::encode(bytes))))
}

/// Computes the lowercase hex SHA-256 hash stored in `api_tokens` / `runners`.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &str, body: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn webhook_hmac_verification() {
        let body = br#"{"ref":"refs/heads/main"}"#;
        let sig = sign("my-webhook-secret", body);
        assert!(verify_webhook_signature("my-webhook-secret", body, &sig));
        assert!(!verify_webhook_signature("wrong-secret", body, &sig));
        assert!(!verify_webhook_signature("my-webhook-secret", b"{}", &sig));
        assert!(!verify_webhook_signature("my-webhook-secret", body, "bad"));
        assert!(!verify_webhook_signature(
            "my-webhook-secret",
            body,
            "sha256=deadbeef"
        ));
    }
}
