//! Argon2id password hashing executed off Tokio worker threads.

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use zeroize::Zeroizing;

use crate::error::CoreError;

/// Hashes a plaintext password using Argon2id on a blocking worker thread.
pub async fn hash_password(password: Zeroizing<String>) -> Result<String, CoreError> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|_| CoreError::Crypto("password hashing failed".to_string()))
    })
    .await
    .map_err(|err| CoreError::Crypto(format!("password task failed: {err}")))?
}

/// Verifies a plaintext password against an Argon2id PHC string on a blocking worker thread.
pub async fn verify_password(
    password: Zeroizing<String>,
    phc_hash: String,
) -> Result<bool, CoreError> {
    tokio::task::spawn_blocking(move || {
        let parsed = PasswordHash::new(&phc_hash)
            .map_err(|_| CoreError::Crypto("invalid stored password hash".to_string()))?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok())
    })
    .await
    .map_err(|err| CoreError::Crypto(format!("password verify task failed: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn argon2_roundtrip() {
        let pw = Zeroizing::new("correct-horse-battery-staple".to_string());
        let hash = hash_password(pw.clone()).await.unwrap();
        assert!(verify_password(pw, hash.clone()).await.unwrap());
        assert!(!verify_password(Zeroizing::new("wrong".to_string()), hash)
            .await
            .unwrap());
    }
}
