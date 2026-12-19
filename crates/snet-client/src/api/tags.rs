//! `/tags` (the point registry) and `/live` (latest values).

use super::query_pairs;
use crate::client::SnetClient;
use crate::error::ClientResult;
use crate::model::{LiveResponse, Tag, TagPage, TagQuery};

impl SnetClient {
    /// `GET /tags`: one page of the registry. Read-only.
    pub async fn tags(&self, query: &TagQuery) -> ClientResult<TagPage> {
        let pairs = query_pairs(vec![
            ("q", query.text.clone()),
            ("group", query.group.clone()),
            ("limit", query.limit.map(|n| n.to_string())),
            ("offset", query.offset.map(|n| n.to_string())),
        ]);
        self.get_json(&["tags"], &pairs).await
    }

    /// `GET /tags/{name}`: one tag, case-insensitive, with an optional `.AV` suffix.
    /// An unknown name is `404` with code `not_found`.
    pub async fn tag(&self, name: &str) -> ClientResult<Tag> {
        self.get_json(&["tags", name], &[]).await
    }

    /// `GET /live?tags=A,B`: latest values. An empty list asks for every point that has a value.
    /// Names that are not in the registry come back in `unknown`; registry points that have not
    /// been received yet come back in `missing`.
    pub async fn live(&self, tags: &[&str]) -> ClientResult<LiveResponse> {
        let pairs: Vec<(&str, String)> = if tags.is_empty() {
            Vec::new()
        } else {
            vec![("tags", tags.join(","))]
        };
        self.get_json(&["live"], &pairs).await
    }
}
