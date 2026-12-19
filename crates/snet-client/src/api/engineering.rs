//! Offline engineering API. All calls require an engineering session.
use crate::{ClientResult, SnetClient};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Deserialize)]
pub struct Preview {
    pub preview_id: String,
    pub report: Value,
    pub export_enabled: bool,
    pub verified_against_vendor: bool,
}

#[derive(Debug, Deserialize)]
pub struct Export {
    pub copy_id: String,
    pub report: Value,
    pub verified_against_vendor: bool,
}

pub enum Resource {
    Projects,
    Checks,
    Points,
    Hardware,
    Pictures,
    History,
    Programs,
}

impl SnetClient {
    pub async fn engineering(&self, resource: Resource) -> ClientResult<Value> {
        let name = match resource {
            Resource::Projects => "projects",
            Resource::Checks => "checks",
            Resource::Points => "points",
            Resource::Hardware => "hardware",
            Resource::Pictures => "pictures",
            Resource::History => "history",
            Resource::Programs => "programs",
        };
        self.get_json(&["engineering", name], &[]).await
    }

    pub async fn engineering_fbd(&self, station: &str, pou: &str) -> ClientResult<Value> {
        self.get_json(
            &["engineering", "fbd"],
            &[("station", station.into()), ("pou", pou.into())],
        )
        .await
    }

    pub async fn engineering_simulation(&self, station: &str, form: &Value) -> ClientResult<Value> {
        self.post_json(
            &["engineering", "simulation"],
            &json!({"station":station,"form":form}),
        )
        .await
    }

    pub async fn engineering_preview(&self, change: &Value) -> ClientResult<Preview> {
        self.post_json(&["engineering", "preview"], change).await
    }

    /// Confirm the most recent preview and create a new server-side copy.
    pub async fn engineering_export(&self, preview_id: &str) -> ClientResult<Export> {
        self.post_json(
            &["engineering", "copies"],
            &json!({"preview_id":preview_id,"confirm":true}),
        )
        .await
    }
}
