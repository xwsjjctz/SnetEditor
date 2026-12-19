//! Error type of the client.

use crate::model::ops::CommitReport;
use serde_json::Value;
use std::fmt;

pub type ClientResult<T> = Result<T, ClientError>;

/// Everything that can go wrong talking to `/api/v2`.
#[derive(Debug)]
pub enum ClientError {
    /// The server address is not an `http://` or `https://` URL.
    InvalidServer(String),
    /// Connection, TLS or HTTP-level failure (server down, refused, timed out).
    Transport(reqwest::Error),
    /// The server answered with an error status. `code` and `message` come from the
    /// `{"error": {"code", "message"}}` body; `body` keeps the whole JSON (a failed commit also
    /// carries the operation report in it, see [`ClientError::commit_report`]).
    Api {
        status: u16,
        code: String,
        message: String,
        body: Option<Value>,
    },
    /// The response body did not have the expected shape.
    Decode { endpoint: String, message: String },
    /// WebSocket failure (handshake, socket I/O, or a frame that is not JSON).
    WebSocket(String),
    /// The WebSocket was closed by the server or by us.
    Closed,
}

impl ClientError {
    /// HTTP status of an API error.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// The machine-readable error code of an API error (`writes_disabled`, `forbidden`, …).
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } => Some(code),
            _ => None,
        }
    }

    /// True for `401`: no session, expired session, or a token the server does not know.
    pub fn is_unauthorized(&self) -> bool {
        self.status() == Some(401)
    }

    /// For a failed commit (`502 write_failed`): the operation report the server attached,
    /// with the steps that did and did not go out.
    pub fn commit_report(&self) -> Option<CommitReport> {
        match self {
            Self::Api {
                body: Some(body), ..
            } => serde_json::from_value(body.get("op")?.clone()).ok(),
            _ => None,
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidServer(text) => write!(f, "invalid server address: {text}"),
            Self::Transport(error) => write!(f, "cannot reach the server: {error}"),
            Self::Api {
                status,
                code,
                message,
                ..
            } => write!(f, "server refused ({status} {code}): {message}"),
            Self::Decode { endpoint, message } => {
                write!(f, "unexpected response from {endpoint}: {message}")
            }
            Self::WebSocket(text) => write!(f, "live channel: {text}"),
            Self::Closed => write!(f, "live channel closed"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for ClientError {
    fn from(error: reqwest::Error) -> Self {
        Self::Transport(error)
    }
}
