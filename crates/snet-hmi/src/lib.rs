//! HMI backend for the web client: tags, live values, alarms, operations, users and
//! audit, history and pictures, served as `/api/v2` by `snet web` (see
//! `docs/hmi-backend-design.md`).
//!
//! Read-only by default. Every write goes through [`core::PointWriter`] (the existing SF write
//! service with its allowlist), needs a logged-in user with the right capability, a two-step
//! confirmation and an audit record.

pub mod alarms;
pub mod auth;
pub mod core;
mod engineering;
pub mod history;
pub mod live;
pub mod ops;
pub mod pictures;
mod state;
pub mod tags;
#[doc(hidden)]
pub mod testing;

pub use state::{HmiConfig, HmiState};

use axum::Router;

/// All `/api/v2` routes; mount with `Router::new().nest("/api/v2", snet_hmi::router(state))`.
pub fn router(state: HmiState) -> Router {
    Router::new()
        .nest("/engineering", engineering::routes())
        .merge(tags::routes())
        .merge(live::routes())
        .merge(auth::routes())
        .merge(alarms::routes())
        .merge(ops::routes())
        .merge(history::routes())
        .merge(pictures::routes())
        .with_state(state)
}

/// Create the HMI tables (idempotent). Each module owns its `hmi_<module>_*` tables.
pub async fn migrate(pool: &sqlx::SqlitePool) -> anyhow::Result<()> {
    auth::migrate(pool).await?;
    alarms::migrate(pool).await?;
    ops::migrate(pool).await?;
    history::migrate(pool).await?;
    Ok(())
}
