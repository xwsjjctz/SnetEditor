//! Endpoint methods of [`crate::SnetClient`], one module per area of `/api/v2`.
//!
//! Each method is one route of `snet_hmi::router`. Runtime read routes need the `view` capability; each
//! write route needs a logged-in session and its own capability (see the route docs in
//! `docs/hmi-backend-design.md`).

mod admin;
mod alarms;
mod auth;
pub mod engineering;
mod history;
pub mod legacy;
mod ops;
mod pictures;
mod tags;

use crate::client::SnetClient;
use crate::error::ClientResult;
use reqwest::Method;
use serde::{de::DeserializeOwned, Serialize};

impl SnetClient {
    /// `PUT` a JSON body and decode the answer.
    pub(crate) async fn put_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &B,
    ) -> ClientResult<T> {
        let endpoint = segments.join("/");
        let builder = self.request(Method::PUT, segments).json(body);
        self.send_json(builder, &endpoint).await
    }

    /// `PATCH` a JSON body and decode the answer.
    pub(crate) async fn patch_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &B,
    ) -> ClientResult<T> {
        let endpoint = segments.join("/");
        let builder = self.request(Method::PATCH, segments).json(body);
        self.send_json(builder, &endpoint).await
    }

    /// `DELETE` and ignore the answer body.
    pub(crate) async fn delete_empty(&self, segments: &[&str]) -> ClientResult<()> {
        self.send_empty(self.request(Method::DELETE, segments))
            .await
    }
}

/// Query pairs of a request, with the unset (`None`) ones left out.
pub(crate) fn query_pairs(
    pairs: Vec<(&'static str, Option<String>)>,
) -> Vec<(&'static str, String)> {
    pairs
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect()
}
