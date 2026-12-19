//! The shared HTTP core: URL building, the bearer token, and response checking.

use crate::error::{ClientError, ClientResult};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::{
    sync::{Arc, RwLock},
    time::Duration,
};

/// Upper bound for one HTTP request (history queries are the slow ones).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Client for one `snet web` server. Cheap to clone: clones share the connection pool and the
/// session token, so a login through one clone is seen by all of them.
#[derive(Clone)]
pub struct SnetClient {
    inner: Arc<Inner>,
}

struct Inner {
    server: String,
    /// `http(s)://host:port[/prefix]/api/v2/`, always with a trailing slash.
    api: Url,
    http: reqwest::Client,
    token: RwLock<Option<String>>,
}

impl SnetClient {
    /// `server` is the server root, for example `http://127.0.0.1:8898`; `/api/v2/` is added.
    /// No connection is made here.
    pub fn new(server: &str) -> ClientResult<Self> {
        Self::with_token(server, None)
    }

    /// Like [`SnetClient::new`] with a session token already known (from an earlier login).
    pub fn with_token(server: &str, token: Option<String>) -> ClientResult<Self> {
        let text = server.trim().trim_end_matches('/');
        let mut root = Url::parse(text)
            .map_err(|error| ClientError::InvalidServer(format!("{text}: {error}")))?;
        match root.scheme() {
            "http" | "https" => {}
            other => {
                return Err(ClientError::InvalidServer(format!(
                    "{text}: scheme `{other}` is not http or https"
                )))
            }
        }
        if root.host_str().is_none() {
            return Err(ClientError::InvalidServer(format!("{text}: no host")));
        }
        root.set_query(None);
        root.set_fragment(None);
        // Keep a path prefix a reverse proxy may add, then append the API root.
        let mut path = root.path().trim_end_matches('/').to_owned();
        path.push_str("/api/v2/");
        root.set_path(&path);

        // The server is an explicit address the operator typed. The system proxy (often set
        // for internet access) must not sit in front of it, least of all for 127.0.0.1.
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("snet-client/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            inner: Arc::new(Inner {
                server: text.to_owned(),
                api: root,
                http,
                token: RwLock::new(token),
            }),
        })
    }

    /// The server root this client was created for (without `/api/v2`).
    pub fn server(&self) -> &str {
        &self.inner.server
    }

    /// The `/api/v2/` root URL.
    pub fn api_url(&self) -> &Url {
        &self.inner.api
    }

    /// The session token sent as `Authorization: Bearer`, if any.
    pub fn token(&self) -> Option<String> {
        self.inner
            .token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replace the token (`None` = anonymous). Login and logout call this themselves.
    pub fn set_token(&self, token: Option<String>) {
        *self.inner.token.write().unwrap_or_else(|e| e.into_inner()) = token;
    }

    /// URL of `/api/v2/<segments…>`. Each segment is percent-encoded on its own, so a tag name
    /// or picture name cannot change the path.
    pub(crate) fn endpoint(&self, segments: &[&str]) -> Url {
        let mut url = self.inner.api.clone();
        if let Ok(mut parts) = url.path_segments_mut() {
            parts.pop_if_empty();
            for segment in segments {
                parts.push(segment);
            }
        }
        url
    }

    /// A request to `/api/v2/<segments…>` carrying the bearer token when there is one.
    pub(crate) fn request(&self, method: Method, segments: &[&str]) -> RequestBuilder {
        let builder = self
            .inner
            .http
            .request(method, self.endpoint(segments))
            .header(reqwest::header::ACCEPT, "application/json");
        match self.token() {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }

    /// Send and decode a JSON body. `endpoint` only names the route in decode errors.
    pub(crate) async fn send_json<T: DeserializeOwned>(
        &self,
        builder: RequestBuilder,
        endpoint: &str,
    ) -> ClientResult<T> {
        let response = builder.send().await?;
        let bytes = check(response).await?.bytes().await?;
        serde_json::from_slice(&bytes).map_err(|error| ClientError::Decode {
            endpoint: endpoint.to_owned(),
            message: error.to_string(),
        })
    }

    /// Send a request whose answer carries no body the client needs (`204`, or `{"ok": true}`).
    pub(crate) async fn send_empty(&self, builder: RequestBuilder) -> ClientResult<()> {
        let response = builder.send().await?;
        check(response).await?;
        Ok(())
    }

    /// Send and return the raw response (for `ETag` handling).
    pub(crate) async fn send_raw(&self, builder: RequestBuilder) -> ClientResult<Response> {
        let response = builder.send().await?;
        check_allowing_not_modified(response).await
    }

    /// `POST` with a JSON body, decoding the JSON answer.
    pub(crate) async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &B,
    ) -> ClientResult<T> {
        let endpoint = segments.join("/");
        let builder = self.request(Method::POST, segments).json(body);
        self.send_json(builder, &endpoint).await
    }

    /// `GET` with query pairs, decoding the JSON answer.
    pub(crate) async fn get_json<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> ClientResult<T> {
        let endpoint = segments.join("/");
        let builder = self.request(Method::GET, segments).query(query);
        self.send_json(builder, &endpoint).await
    }

    /// URL of the push channel `/api/v2/ws`, with the `ws` or `wss` scheme.
    pub(crate) fn websocket_url(&self) -> Url {
        let mut url = self.endpoint(&["ws"]);
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        // `set_scheme` only fails for special/non-special mismatches that http(s) never hits.
        let _ = url.set_scheme(scheme);
        url
    }
}

/// Turn a non-success response into [`ClientError::Api`], reading the server's error body.
async fn check(response: Response) -> ClientResult<Response> {
    if response.status().is_success() {
        return Ok(response);
    }
    Err(api_error(response).await)
}

/// Like [`check`] but a `304 Not Modified` is an answer, not an error.
async fn check_allowing_not_modified(response: Response) -> ClientResult<Response> {
    if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
        return Ok(response);
    }
    Err(api_error(response).await)
}

async fn api_error(response: Response) -> ClientError {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let body: Option<Value> = serde_json::from_str(&text).ok();
    let error = body.as_ref().and_then(|body| body.get("error"));
    let (code, message) = match error {
        Some(error) => (
            error
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_owned(),
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        ),
        None => (
            "http_error".to_owned(),
            if text.trim().is_empty() {
                status.to_string()
            } else {
                text
            },
        ),
    };
    ClientError::Api {
        status: status.as_u16(),
        code,
        message,
        body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_root_keeps_a_proxy_prefix_and_drops_query() {
        let client = SnetClient::new("http://127.0.0.1:8898/hmi/?x=1").unwrap();
        assert_eq!(
            client.api_url().as_str(),
            "http://127.0.0.1:8898/hmi/api/v2/"
        );
        assert_eq!(client.server(), "http://127.0.0.1:8898/hmi/?x=1");
        let plain = SnetClient::new("https://example.test:8898/").unwrap();
        assert_eq!(
            plain.api_url().as_str(),
            "https://example.test:8898/api/v2/"
        );
    }

    #[test]
    fn endpoint_segments_are_encoded_one_by_one() {
        let client = SnetClient::new("http://127.0.0.1:8898").unwrap();
        let url = client.endpoint(&["tags", "A/B C"]);
        assert_eq!(url.as_str(), "http://127.0.0.1:8898/api/v2/tags/A%2FB%20C");
        let socket = client.websocket_url();
        assert_eq!(socket.as_str(), "ws://127.0.0.1:8898/api/v2/ws");
    }

    #[test]
    fn bad_server_addresses_are_rejected() {
        assert!(matches!(
            SnetClient::new("ftp://127.0.0.1"),
            Err(ClientError::InvalidServer(_))
        ));
        assert!(matches!(
            SnetClient::new("not a url"),
            Err(ClientError::InvalidServer(_))
        ));
    }

    #[test]
    fn token_is_shared_between_clones() {
        let client = SnetClient::new("http://127.0.0.1:8898").unwrap();
        let other = client.clone();
        client.set_token(Some("abc".into()));
        assert_eq!(other.token().as_deref(), Some("abc"));
        other.set_token(None);
        assert_eq!(client.token(), None);
    }
}
