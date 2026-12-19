//! `/pictures/*`: the picture project, render models, evaluated dynamic values, and the action
//! resolution of an object event. Read-only: resolving an event executes nothing.

use crate::client::SnetClient;
use crate::error::{ClientError, ClientResult};
use crate::model::{
    PictureList, PictureModelResponse, PictureState, ResolveRequest, ResolvedEvent,
};
use reqwest::{header, StatusCode};
use serde_json::Value;

impl SnetClient {
    /// `GET /pictures`: the picture project (start-up picture, groups, main pictures and popups).
    pub async fn pictures(&self) -> ClientResult<PictureList> {
        self.get_json(&["pictures"], &[]).await
    }

    /// `GET /pictures/{name}`: the render model. Pass the `etag` of the model you already hold; the
    /// server then answers [`PictureModelResponse::NotModified`] when nothing changed.
    pub async fn picture_model(
        &self,
        name: &str,
        if_none_match: Option<&str>,
    ) -> ClientResult<PictureModelResponse> {
        let mut builder = self.request(reqwest::Method::GET, &["pictures", name]);
        if let Some(etag) = if_none_match {
            builder = builder.header(header::IF_NONE_MATCH, etag);
        }
        let response = self.send_raw(builder).await?;
        if response.status() == StatusCode::NOT_MODIFIED {
            return Ok(PictureModelResponse::NotModified);
        }
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = response.bytes().await?;
        let model: Value = serde_json::from_slice(&bytes).map_err(|error| ClientError::Decode {
            endpoint: format!("pictures/{name}"),
            message: error.to_string(),
        })?;
        Ok(PictureModelResponse::Fresh { etag, model })
    }

    /// `GET /pictures/{name}/state`: every dynamic link evaluated with the live values now.
    /// `lang` is `cn` or `en` (sets the language switch); `points` overrides point values for
    /// simulation (`("FV1001.AV", 2.5)`).
    pub async fn picture_state(
        &self,
        name: &str,
        lang: Option<&str>,
        points: &[(&str, f64)],
    ) -> ClientResult<PictureState> {
        let mut pairs: Vec<(&str, String)> = Vec::new();
        if let Some(lang) = lang {
            pairs.push(("lang", lang.to_owned()));
        }
        for (point, value) in points {
            pairs.push(("point", format!("{point}={value}")));
        }
        self.get_json(&["pictures", name, "state"], &pairs).await
    }

    /// `POST /pictures/{name}/objects/{object_id}/resolve`: the event's actions as drafts. The
    /// drafts are not executed; an operation draft goes through
    /// [`SnetClient::prepare_operation`](crate::SnetClient::prepare_operation) and then a commit.
    pub async fn resolve_picture_event(
        &self,
        name: &str,
        object_id: &str,
        event: &Value,
    ) -> ClientResult<ResolvedEvent> {
        self.post_json(
            &["pictures", name, "objects", object_id, "resolve"],
            &ResolveRequest {
                event: event.clone(),
            },
        )
        .await
    }
}
