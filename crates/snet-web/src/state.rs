//! Shared server state and the error type every handler returns.

use crate::config::{ChannelScale, IoModuleLabels};
use sqlx::SqlitePool;
use std::sync::Arc;

#[derive(Clone)]
pub struct ServerState {
    pub pool: SqlitePool,
    /// Read-only bearer token; `None` means loopback-only access.
    pub read_token: Option<String>,
    /// Drawing labels served to the page; static for the process lifetime.
    pub io_labels: Arc<Vec<IoModuleLabels>>,
    /// 每通道量程与正/反作用（工程 dev_v1.db 或配置覆盖）。
    pub channel_scales: Arc<Vec<ChannelScale>>,
}

impl ServerState {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            read_token: None,
            io_labels: Arc::default(),
            channel_scales: Arc::default(),
        }
    }

    pub fn with_read_token(mut self, token: Option<String>) -> Self {
        self.read_token = token.filter(|value| !value.trim().is_empty());
        self
    }

    pub fn with_io_labels(mut self, labels: Vec<IoModuleLabels>) -> Self {
        self.io_labels = Arc::new(labels);
        self
    }

    pub fn with_channel_scales(mut self, scales: Vec<ChannelScale>) -> Self {
        self.channel_scales = Arc::new(scales);
        self
    }

    /// True when the API would be reachable without any credential.
    pub fn is_unauthenticated(&self) -> bool {
        self.read_token.is_none()
    }

    /// Read token from the environment, preferring the SNet-specific name and
    /// falling back to the historical PEP read token.
    pub fn read_token_from_env() -> Option<String> {
        ["SNET_READ_TOKEN", "PEP_API_READ_TOKEN", "PEP_API_TOKEN"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok())
            .filter(|token| !token.trim().is_empty())
    }
}
