//! `/history` (samples and statistics), `/events` (vendor logs) and `/trends/groups`.

use super::query_pairs;
use crate::client::SnetClient;
use crate::error::ClientResult;
use crate::model::{
    EventQuery, EventsResponse, HistoryQuery, HistoryResponse, TrendGroup, TrendGroupRequest,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Groups {
    groups: Vec<TrendGroup>,
}

impl SnetClient {
    /// `GET /history`: samples or interval statistics of one or more points. Reads the vendor
    /// `.hdb` files when the project has them, otherwise the server's own history.
    pub async fn history(&self, query: &HistoryQuery) -> ClientResult<HistoryResponse> {
        let tags = query.tags.join(",");
        let mut pairs = vec![("tags", tags)];
        let optional = query_pairs(vec![
            ("from", query.from.map(|at| at.timestamp().to_string())),
            ("to", query.to.map(|at| at.timestamp().to_string())),
            ("step", query.step.map(|n| n.to_string())),
            ("mode", query.mode.clone()),
            ("limit", query.limit.map(|n| n.to_string())),
            ("source", query.source.clone()),
            ("data", query.data.clone()),
        ]);
        pairs.extend(optional);
        if query.fill_hold {
            pairs.push(("fill", "hold".to_owned()));
        }
        self.get_json(&["history"], &pairs).await
    }

    /// `GET /events`: the vendor operation log (`op`) and system log (`sys`). Needs the engineering
    /// project; without one the server answers `404`.
    pub async fn events(&self, query: &EventQuery) -> ClientResult<EventsResponse> {
        let pairs = query_pairs(vec![
            ("kind", query.kind.clone()),
            ("from", query.from.map(|at| at.timestamp().to_string())),
            ("to", query.to.map(|at| at.timestamp().to_string())),
            ("grep", query.grep.clone()),
            ("limit", query.limit.map(|n| n.to_string())),
        ]);
        self.get_json(&["events"], &pairs).await
    }

    /// `GET /trends/groups`: the trend groups the caller owns plus the shared ones.
    pub async fn trend_groups(&self) -> ClientResult<Vec<TrendGroup>> {
        let answer: Groups = self.get_json(&["trends", "groups"], &[]).await?;
        Ok(answer.groups)
    }

    /// `POST /trends/groups`: create a group (needs a session; names are unique per owner).
    pub async fn create_trend_group(
        &self,
        request: &TrendGroupRequest,
    ) -> ClientResult<TrendGroup> {
        self.post_json(&["trends", "groups"], request).await
    }

    /// `PUT /trends/groups/{id}`: change the fields that are set. Only the owner may change a group.
    pub async fn update_trend_group(
        &self,
        id: i64,
        request: &TrendGroupRequest,
    ) -> ClientResult<TrendGroup> {
        let id = id.to_string();
        self.put_json(&["trends", "groups", id.as_str()], request)
            .await
    }

    /// `DELETE /trends/groups/{id}`. Only the owner may delete a group.
    pub async fn delete_trend_group(&self, id: i64) -> ClientResult<()> {
        let id = id.to_string();
        self.delete_empty(&["trends", "groups", id.as_str()]).await
    }
}
