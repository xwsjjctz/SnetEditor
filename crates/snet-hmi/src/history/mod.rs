//! History (own SQLite + vendor `.hdb`), interval statistics, trend groups and vendor event
//! logs; `/history`, `/trends/*`, `/events` (design doc §8).
//!
//! Reads of the vendor files run on `spawn_blocking`; the day-file listing, `hdb.cfg` and the
//! parsed event logs are cached.

mod events;
mod params;
mod query;
mod trends;
mod vendor;

use crate::core::TagRegistry;
use crate::{HmiConfig, HmiState};
use axum::{
    routing::{get, put},
    Router,
};
use snet_protocol::events::EventNames;
use sqlx::SqlitePool;
use std::sync::Arc;

pub use query::DEFAULT_ROW_LIMIT;

pub struct HistoryService {
    pool: SqlitePool,
    registry: Arc<TagRegistry>,
    vendor: vendor::VendorFiles,
    events: events::EventLogs,
}

impl HistoryService {
    pub async fn start(
        pool: &SqlitePool,
        config: &HmiConfig,
        registry: Arc<TagRegistry>,
    ) -> anyhow::Result<Arc<Self>> {
        // Event names are optional garnish: a missing install folder only means codes.
        let names = match config.system_dir.clone() {
            Some(dir) => match tokio::task::spawn_blocking(move || EventNames::load(&dir)).await? {
                Ok(names) => Some(names),
                Err(error) => {
                    tracing::warn!("event names unavailable: {error:#}");
                    None
                }
            },
            None => None,
        };
        Ok(Arc::new(Self {
            pool: pool.clone(),
            registry,
            vendor: vendor::VendorFiles::new(config.project.clone()),
            events: events::EventLogs::new(config.project.clone(), names),
        }))
    }
}

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    trends::migrate(pool).await
}

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/history", get(query::history))
        .route("/events", get(events::events))
        .route("/trends/groups", get(trends::list).post(trends::create))
        .route(
            "/trends/groups/{id}",
            put(trends::update).delete(trends::delete),
        )
}
