//! Security primitives: AEAD secret vault, constant-time HMAC/token verification,
//! Argon2id password hashing, and streaming Aho-Corasick secret redaction.

pub mod crypto;
pub mod hmac;
pub mod password;
pub mod redactor;

pub use crypto::{EncryptedSecret, MasterKey, SecretVault};
pub use hmac::{constant_time_eq, generate_token, hash_token, verify_webhook_signature};
pub use password::{hash_password, verify_password};
pub use redactor::{RedactorWarning, SecretRedactor};
