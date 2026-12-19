//! Pictures: the picture project (`GET /pictures`), the render model (`GET /pictures/{name}`),
//! the evaluated dynamic values (`GET /pictures/{name}/state`) and the action resolution of an
//! object event (`POST /pictures/{name}/objects/{id}/resolve`).
//!
//! The render model is large and owned by the renderer, so it stays a [`serde_json::Value`].

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One picture of the project.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PictureEntry {
    /// The picture name without `.pic`.
    pub name: String,
    /// Picture group the picture belongs to.
    pub group: String,
    pub group_index: Value,
    /// `main`, `popup`, or the raw number when unknown; `null` if not set.
    pub kind: Value,
    pub width: Value,
    pub height: Value,
    pub id: Value,
    pub serial: Value,
    /// The `.pic` file exists in the project folder.
    pub file: bool,
}

/// `GET /pictures` answer. Without a picture folder, `available` is false and the lists are empty.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PictureList {
    pub available: bool,
    /// The picture shown at start-up.
    pub startup: Option<String>,
    pub second: Option<String>,
    /// Picture order as the project keeps it (kept as JSON).
    pub order: Value,
    pub pictures: Vec<PictureEntry>,
}

/// Answer of `GET /pictures/{name}` with the `ETag` handling made explicit.
#[derive(Debug, Clone, PartialEq)]
pub enum PictureModelResponse {
    /// A new model. `etag` is the value to send back as `If-None-Match` next time.
    Fresh { etag: Option<String>, model: Value },
    /// The model the caller already has is still current (`304`).
    NotModified,
}

/// The evaluated value of one dynamic link or widget of a picture.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum PictureValue {
    /// A number (`null` when the value is not a finite number).
    Number(f64),
    Text(String),
    /// The link cannot be computed here; the reason says why.
    Unsupported {
        unsupported: String,
    },
    /// The link has no live value yet; the reason says what is missing.
    Unavailable {
        unavailable: String,
    },
    /// Anything else the server may add later, kept as JSON.
    Other(Value),
}

/// `GET /pictures/{name}/state` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PictureState {
    pub picture: String,
    pub etag: String,
    /// Keyed by the link or widget key of the picture model.
    pub values: BTreeMap<String, PictureValue>,
    /// Tags whose live value is stale.
    pub stale_tags: Vec<String>,
    pub notes: Vec<String>,
}

/// Body of `POST /pictures/{name}/objects/{id}/resolve`: which event of the object.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolveRequest {
    /// An event selector, as the picture model gives it (`{"kind": …}` or a number).
    pub event: Value,
}

/// Answer of the resolve route. Drafts are operation requests (`kind = "op"`), navigation
/// (`kind = "navigate"`) or unsupported actions (`kind = "unsupported"`). Nothing has been
/// executed: an operation draft still needs `POST /ops/prepare` and a commit.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ResolvedEvent {
    pub picture: String,
    pub object: String,
    pub event: Value,
    pub drafts: Vec<Value>,
}
