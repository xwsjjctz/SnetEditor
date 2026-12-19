//! Single read-only bearer token check.
//!
//! Comparison is constant-time so a wrong token cannot be recovered by timing.
//! There is exactly one scope: read. Nothing in this program can mutate state
//! over HTTP, so no action/agent token exists.

use crate::{error::ApiError, state::ServerState};
use axum::{
    extract::{Request, State},
    http::header::AUTHORIZATION,
    middleware::Next,
    response::Response,
};

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn bearer_token(headers: &axum::http::HeaderMap) -> &str {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default()
}

pub async fn require_token(
    State(state): State<ServerState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(expected) = state.read_token.as_deref() else {
        return Ok(next.run(request).await);
    };
    if !constant_time_eq(
        bearer_token(request.headers()).as_bytes(),
        expected.as_bytes(),
    ) {
        tracing::warn!(path = %request.uri().path(), "rejected unauthenticated SNet console request");
        return Err(ApiError::Unauthorized);
    }
    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn compares_only_equal_lengths_and_equal_bytes() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"tokeN"));
        assert!(!constant_time_eq(b"token", b"token "));
        assert!(!constant_time_eq(b"", b"token"));
    }
}
