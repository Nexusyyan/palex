//! Constant-time Bearer token authentication for `/v1/*` endpoints.

use std::fmt;
use std::hint::black_box;

use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use sha2::{Digest, Sha256};

use crate::error::RelayError;

/// Verifies `Authorization: Bearer <token>` headers without leaking token bytes or length.
#[derive(Clone)]
pub struct TokenVerifier {
    expected_digest: [u8; 32],
}

impl fmt::Debug for TokenVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenVerifier")
            .field("expected_digest", &"[REDACTED]")
            .finish()
    }
}

impl TokenVerifier {
    /// Creates a verifier from the configured non-empty Bearer token.
    pub fn new(expected_token: &str) -> Result<Self, RelayError> {
        if expected_token.is_empty() || expected_token.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(RelayError::Config(
                "bearer token must be non-empty and contain no ASCII whitespace".to_string(),
            ));
        }
        let digest: [u8; 32] = Sha256::digest(expected_token.as_bytes()).into();
        Ok(Self {
            expected_digest: digest,
        })
    }

    /// Returns true if the supplied raw token matches the expected token in constant time.
    pub fn verify_token(&self, candidate: &str) -> bool {
        let candidate_digest: [u8; 32] = Sha256::digest(candidate.as_bytes()).into();
        constant_time_eq_32(&self.expected_digest, &candidate_digest)
    }

    /// Extracts and verifies the Bearer token from HTTP request headers.
    pub fn verify_headers(&self, headers: &HeaderMap) -> bool {
        let Some(raw_header) = headers.get(AUTHORIZATION) else {
            return false;
        };
        let Ok(header_str) = raw_header.to_str() else {
            return false;
        };
        let Some(token) = extract_bearer_token(header_str) else {
            return false;
        };
        self.verify_token(token)
    }
}

/// Extracts `<token>` from a strict `Bearer <token>` authorization header value.
pub fn extract_bearer_token(header_value: &str) -> Option<&str> {
    let (scheme, token) = header_value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    if token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    Some(token)
}

/// Constant-time equality over fixed 32-byte digests using an unshort-circuited XOR fold.
pub fn constant_time_eq_32(lhs: &[u8; 32], rhs: &[u8; 32]) -> bool {
    let mut diff: u8 = 0;
    for i in 0..32 {
        diff |= black_box(lhs[i]) ^ black_box(rhs[i]);
    }
    black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn verifies_exact_bearer_header_and_rejects_invalid_variants() {
        let verifier = TokenVerifier::new("correct-horse-battery-staple").expect("verifier");

        let mut ok_headers = HeaderMap::new();
        ok_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer correct-horse-battery-staple"),
        );
        assert!(verifier.verify_headers(&ok_headers));

        let mut wrong_headers = HeaderMap::new();
        wrong_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong-token"),
        );
        assert!(!verifier.verify_headers(&wrong_headers));

        let mut wrong_scheme = HeaderMap::new();
        wrong_scheme.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Basic correct-horse-battery-staple"),
        );
        assert!(!verifier.verify_headers(&wrong_scheme));

        let mut missing_token = HeaderMap::new();
        missing_token.insert(AUTHORIZATION, HeaderValue::from_static("Bearer "));
        assert!(!verifier.verify_headers(&missing_token));

        assert!(!verifier.verify_headers(&HeaderMap::new()));
    }

    #[test]
    fn debug_redacts_verifier_digest() {
        let verifier = TokenVerifier::new("secret-token").expect("verifier");
        let formatted = format!("{verifier:?}");
        assert!(formatted.contains("[REDACTED]"));
        assert!(!formatted.contains("secret-token"));
    }
}
