//! `XChaCha20-Poly1305` secret encryption at rest with AAD binding and `0600` key checks.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::error::CoreError;
use crate::ids::SecretId;

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 24;

/// Zeroizing wrapper around the 32-byte master encryption key.
pub struct MasterKey(Zeroizing<[u8; KEY_LEN]>);

impl MasterKey {
    /// Parses a base64-encoded 32-byte master key.
    pub fn from_base64(encoded: &str) -> Result<Self, CoreError> {
        let mut raw = BASE64
            .decode(encoded.trim())
            .map_err(|_| CoreError::Crypto("invalid base64 master key".to_string()))?;
        if raw.len() != KEY_LEN {
            raw.zeroize();
            return Err(CoreError::Crypto(format!(
                "master key must decode to exactly {KEY_LEN} bytes"
            )));
        }
        let mut arr = [0u8; KEY_LEN];
        arr.copy_from_slice(&raw);
        raw.zeroize();
        Ok(Self(Zeroizing::new(arr)))
    }

    /// Loads a master key from disk, refusing files readable by group or others on Unix.
    pub fn from_file(path: &Path) -> Result<Self, CoreError> {
        let meta = std::fs::metadata(path)
            .map_err(|err| CoreError::Crypto(format!("failed to stat master key file: {err}")))?;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(CoreError::Crypto(format!(
                "master key file permissions {mode:04o} are too permissive (require 0600)"
            )));
        }
        let content =
            Zeroizing::new(std::fs::read_to_string(path).map_err(|err| {
                CoreError::Crypto(format!("failed to read master key file: {err}"))
            })?);
        Self::from_base64(&content)
    }

    /// Generates a fresh random 32-byte master key (used by tests and `init`).
    pub fn generate() -> Self {
        let mut arr = [0u8; KEY_LEN];
        rand::rngs::OsRng.fill_bytes(&mut arr);
        Self(Zeroizing::new(arr))
    }

    /// Encodes the key as base64 inside a `Zeroizing<String>`.
    pub fn to_base64(&self) -> Zeroizing<String> {
        Zeroizing::new(BASE64.encode(*self.0))
    }

    /// Derives a domain-separated 32-byte subkey (e.g., for HMAC cookie signing).
    pub fn derive_subkey(&self, domain: &str) -> Zeroizing<[u8; KEY_LEN]> {
        let mut hasher = Sha256::new();
        hasher.update(domain.as_bytes());
        hasher.update(b":");
        hasher.update(*self.0);
        let digest = hasher.finalize();
        let mut out = [0u8; KEY_LEN];
        out.copy_from_slice(&digest);
        Zeroizing::new(out)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

#[derive(Debug, Clone)]
pub struct EncryptedSecret {
    pub ciphertext: Vec<u8>,
    pub nonce: Vec<u8>,
    pub key_version: i64,
}

/// Encrypts and decrypts secrets bound via AAD to `(secret_id, scope, name)`.
pub struct SecretVault {
    cipher: XChaCha20Poly1305,
    key_version: i64,
}

impl SecretVault {
    pub fn new(master_key: &MasterKey, key_version: i64) -> Self {
        let cipher = XChaCha20Poly1305::new(master_key.as_bytes().into());
        Self {
            cipher,
            key_version,
        }
    }

    fn aad(secret_id: SecretId, scope: &str, name: &str) -> String {
        format!("v1:{secret_id}:{scope}:{name}")
    }

    pub fn encrypt(
        &self,
        secret_id: SecretId,
        scope: &str,
        name: &str,
        plaintext: &str,
    ) -> Result<EncryptedSecret, CoreError> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = XNonce::from_slice(&nonce_bytes);
        let aad = Self::aad(secret_id, scope, name);
        let ciphertext = self
            .cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| CoreError::Crypto("failed to encrypt secret".to_string()))?;

        Ok(EncryptedSecret {
            ciphertext,
            nonce: nonce_bytes.to_vec(),
            key_version: self.key_version,
        })
    }

    pub fn decrypt(
        &self,
        secret_id: SecretId,
        scope: &str,
        name: &str,
        ciphertext: &[u8],
        nonce_bytes: &[u8],
    ) -> Result<Zeroizing<String>, CoreError> {
        if nonce_bytes.len() != NONCE_LEN {
            return Err(CoreError::Crypto("invalid secret nonce length".to_string()));
        }
        let nonce = XNonce::from_slice(nonce_bytes);
        let aad = Self::aad(secret_id, scope, name);
        let plaintext = self
            .cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| CoreError::Crypto("secret decryption failed".to_string()))?;
        let text = String::from_utf8(plaintext)
            .map_err(|_| CoreError::Crypto("decrypted secret is not valid UTF-8".to_string()))?;
        Ok(Zeroizing::new(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_roundtrip_and_aad_binding() {
        let key = MasterKey::generate();
        let vault = SecretVault::new(&key, 1);
        let id = SecretId::new();

        let enc = vault
            .encrypt(id, "global", "API_TOKEN", "s3cr3t-value")
            .unwrap();
        let dec = vault
            .decrypt(id, "global", "API_TOKEN", &enc.ciphertext, &enc.nonce)
            .unwrap();
        assert_eq!(dec.as_str(), "s3cr3t-value");

        // Wrong AAD must fail decryption (prevents row swapping in SQLite).
        assert!(vault
            .decrypt(id, "pipeline", "API_TOKEN", &enc.ciphertext, &enc.nonce)
            .is_err());

        // Wrong key must fail decryption.
        let other = SecretVault::new(&MasterKey::generate(), 1);
        assert!(other
            .decrypt(id, "global", "API_TOKEN", &enc.ciphertext, &enc.nonce)
            .is_err());
    }

    #[test]
    fn refuses_permissive_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        let key = MasterKey::generate();
        std::fs::write(&path, key.to_base64().as_str()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(MasterKey::from_file(&path).is_err());

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(MasterKey::from_file(&path).is_ok());
    }
}
