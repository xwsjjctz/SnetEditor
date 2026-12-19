//! The only error shape the console returns.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

#[derive(Debug)]
pub enum ApiError {
    NotFound(String),
    BadRequest(String),
    Unauthorized,
    Internal(anyhow::Error),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "missing or invalid bearer token".into(),
            ),
            Self::Internal(error) => {
                tracing::error!(%error, "SNet console request failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

/// Map a storage error onto a client or server error without leaking internals.
pub fn map_store_error(error: anyhow::Error) -> ApiError {
    let message = format!("{error:#}");
    if message.contains("not found") {
        ApiError::NotFound(message)
    } else if message.contains("cannot ") {
        ApiError::BadRequest(message)
    } else {
        ApiError::Internal(error)
    }
}
