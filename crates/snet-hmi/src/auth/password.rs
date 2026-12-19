//! Password hashing (PBKDF2-HMAC-SHA256), random tokens and hex helpers.
//!
//! Nothing in here logs or returns secrets in error messages.

use crate::core::ApiError;
use ring::{digest, pbkdf2, rand::SecureRandom, rand::SystemRandom};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, Ordering};

/// PBKDF2 iteration count used for every new hash in production (OWASP 2023 minimum for
/// PBKDF2-HMAC-SHA256).
pub const PRODUCTION_ITERATIONS: u32 = 600_000;
pub const MIN_PASSWORD_CHARS: usize = 8;
/// Upper bound so a huge request body cannot be used to burn CPU.
pub const MAX_PASSWORD_BYTES: usize = 1024;
pub const SALT_LEN: usize = 16;
pub const HASH_LEN: usize = 32;
/// Stored iteration counts above this are treated as corrupt (and never verified).
const MAX_STORED_ITERATIONS: u32 = 100_000_000;

static ITERATIONS: AtomicU32 = AtomicU32::new(PRODUCTION_ITERATIONS);

/// **Test hook** — lowers the iteration count used for *new* hashes so tests do not spend
/// seconds in PBKDF2.
///
/// Why this is safe:
/// * It is a plain Rust function; no configuration key, environment variable or HTTP request
///   reaches it, and nothing in the product calls it.
/// * It only does anything when `debug_assertions` are on (debug/test builds). In a release
///   build the call is a no-op, so a release binary always hashes with
///   [`PRODUCTION_ITERATIONS`] even if some code linked it in (`cargo test --release` just
///   runs slowly).
/// * Stored hashes carry their own iteration count, so hashes made with a low count verify
///   with that count and never weaken hashes made in production.
#[doc(hidden)]
pub fn set_pbkdf2_iterations_for_tests(iterations: u32) {
    if cfg!(debug_assertions) {
        ITERATIONS.store(iterations.max(1), Ordering::Relaxed);
    }
}

pub fn current_iterations() -> u32 {
    ITERATIONS.load(Ordering::Relaxed)
}

/// A derived password hash with the parameters needed to verify it.
pub struct StoredHash {
    pub hash: Vec<u8>,
    pub salt: Vec<u8>,
    pub iterations: u32,
}

pub fn check_policy(password: &str) -> Result<(), ApiError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(ApiError::bad_request(format!(
            "password must be at least {MIN_PASSWORD_CHARS} characters"
        )));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(ApiError::bad_request("password is too long"));
    }
    Ok(())
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], ApiError> {
    let mut out = [0u8; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| ApiError::internal("system random generator failed"))?;
    Ok(out)
}

fn nonzero(iterations: u32) -> NonZeroU32 {
    NonZeroU32::new(iterations.max(1)).expect("max(1) is non-zero")
}

fn derive_blocking(password: &[u8], salt: &[u8], iterations: u32) -> [u8; HASH_LEN] {
    let mut out = [0u8; HASH_LEN];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        nonzero(iterations),
        salt,
        password,
        &mut out,
    );
    out
}

/// Hash a new password with a fresh random salt (runs on the blocking pool).
pub async fn hash_password(password: &str) -> Result<StoredHash, ApiError> {
    let salt = random_bytes::<SALT_LEN>()?;
    let iterations = current_iterations();
    let password = password.as_bytes().to_vec();
    let hash = tokio::task::spawn_blocking(move || derive_blocking(&password, &salt, iterations))
        .await
        .map_err(|_| ApiError::internal("password hashing task failed"))?;
    Ok(StoredHash {
        hash: hash.to_vec(),
        salt: salt.to_vec(),
        iterations,
    })
}

/// Constant-time verification against a stored hash (blocking pool).
pub async fn verify_password(password: &str, stored: StoredHash) -> bool {
    if stored.iterations == 0 || stored.iterations > MAX_STORED_ITERATIONS {
        return false;
    }
    let password = password.as_bytes().to_vec();
    tokio::task::spawn_blocking(move || {
        pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            nonzero(stored.iterations),
            &stored.salt,
            &password,
            &stored.hash,
        )
        .is_ok()
    })
    .await
    .unwrap_or(false)
}

/// Burn the same CPU as a real verification (used for unknown / locked / disabled users so the
/// response time does not tell them apart from a bad password).
pub async fn dummy_verify(password: &str) {
    let password = password.as_bytes().to_vec();
    let iterations = current_iterations();
    let _ = tokio::task::spawn_blocking(move || {
        derive_blocking(&password, b"snet-hmi-dummy-salt", iterations)
    })
    .await;
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256(data: &[u8]) -> Vec<u8> {
    digest::digest(&digest::SHA256, data).as_ref().to_vec()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&sha256(data))
}

/// Constant-time comparison of two byte strings of any length (both are hashed first, so the
/// length of the secret does not leak either).
pub fn secrets_equal(a: &[u8], b_digest: &[u8]) -> bool {
    let a = sha256(a);
    if a.len() != b_digest.len() {
        return false;
    }
    // Both sides are fixed-length digests; fold every byte so the loop does not stop early.
    let diff = a
        .iter()
        .zip(b_digest)
        .fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hash_and_verify_roundtrip() {
        set_pbkdf2_iterations_for_tests(10);
        let stored = hash_password("correct horse").await.unwrap();
        assert_eq!(
            stored.iterations,
            if cfg!(debug_assertions) {
                10
            } else {
                PRODUCTION_ITERATIONS
            }
        );
        let again = StoredHash {
            hash: stored.hash.clone(),
            salt: stored.salt.clone(),
            iterations: stored.iterations,
        };
        assert!(verify_password("correct horse", again).await);
        assert!(!verify_password("wrong horse", stored).await);
    }

    #[test]
    fn policy_counts_characters_not_bytes() {
        assert!(check_policy("1234567").is_err());
        assert!(check_policy("12345678").is_ok());
        // 8 CJK characters are fine although they are 24 bytes.
        assert!(check_policy("一二三四五六七八").is_ok());
        assert!(check_policy(&"x".repeat(MAX_PASSWORD_BYTES + 1)).is_err());
    }

    #[test]
    fn hex_is_lowercase() {
        assert_eq!(hex(&[0x00, 0xab, 0xff]), "00abff");
    }
}
