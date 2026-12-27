//! Shared Argon2 secret hashing and blocking verification helpers for user
//! passwords (`store.rs`) and confidential client secrets (`client.rs`).

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::SaltString;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};

use crate::store::UserStoreError;

pub(crate) fn hash_secret(secret: &str) -> Result<String, UserStoreError> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(secret.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| UserStoreError::new(format!("failed to hash secret: {e}")))
}

pub(crate) fn verify_secret(
    hash_str: &str,
    secret: &str,
    kind: &'static str,
) -> Result<bool, UserStoreError> {
    let parsed = PasswordHash::new(hash_str)
        .map_err(|e| UserStoreError::new(format!("invalid stored {kind} hash: {e}")))?;
    Ok(Argon2::default()
        .verify_password(secret.as_bytes(), &parsed)
        .is_ok())
}

pub(crate) async fn verify_secret_async(
    hash_str: String,
    secret: String,
    kind: &'static str,
) -> Result<bool, UserStoreError> {
    r2e_core::rt::spawn_blocking(move || verify_secret(&hash_str, &secret, kind))
        .await
        .map_err(|e| UserStoreError::new(format!("{kind} verification task failed: {e}")))?
}
