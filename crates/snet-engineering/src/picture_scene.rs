//! Offline scene geometry in picture pixels. A path identifies a node in this snapshot,
//! including nodes without an instance ID. Spatial proximity does not imply a binding.
use serde::Serialize;
use serde_json::Value;

mod annotate;
mod extract;
pub mod json;
mod spatial;

pub use annotate::annotate;
pub use extract::extract;
pub use spatial::{hit, select, Mode};

#[derive(Debug, Default, Serialize)]
pub struct SceneObject {
    pub path: String,
    pub id: Option<u32>,
    pub kind: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// [left, top, width, height], after property inheritance.
    pub bounds: Option<[f64; 4]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub vertices: Vec<[f64; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub widget_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_style: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}
