//! Router assembly and the listener.

use crate::{auth::require_token, config::IoModuleLabels, handlers::*, state::ServerState};
use anyhow::{Context, Result};
use axum::{middleware, routing::get, Router};
use std::sync::Arc;
use tokio::sync::watch;
use tracing::info;

/// Build the read-only router. Only `GET` routes exist on purpose, and there is
/// no MCP, event, camera or maintenance endpoint.
pub fn build_router(state: ServerState) -> Router {
    Router::new()
        .route("/api/snet/projects", get(handle_snet_projects))
        .route("/api/snet/points", get(handle_snet_points))
        .route("/api/snet/snapshots", get(handle_snet_snapshots))
        .route("/api/snet/io/snapshots", get(handle_snet_io_snapshots))
        .route("/api/snet/io/modules", get(handle_snet_io_modules))
        .route("/api/snet/io/history", get(handle_snet_io_history))
        .route("/api/snet/io/activity", get(handle_snet_io_activity))
        .route("/api/snet/io/comm", get(handle_snet_io_comm))
        .route("/api/snet/io/labels", get(handle_snet_io_labels))
        .route("/api/snet/controllers", get(handle_snet_controllers))
        .route("/api/snet/channels/verify", get(handle_snet_channel_verify))
        .with_state(state.clone())
        .route_layer(middleware::from_fn_with_state(state, require_token))
}

/// Serve `state` on `listen` until the shutdown signal fires.
///
/// Refuses a non-loopback address when no read token is configured, so an
/// operator cannot accidentally publish unauthenticated DCS data on the LAN.
pub async fn serve(
    state: ServerState,
    listen: &str,
    shutdown: watch::Receiver<bool>,
) -> Result<()> {
    serve_with(state, listen, shutdown, None).await
}

/// Like [`serve`], but merges `extra` routes (the opt-in write API).
///
/// `extra` must carry its own authentication; the read-token layer only covers
/// the read-only routes. Passing `None` is exactly [`serve`].
pub async fn serve_with(
    state: ServerState,
    listen: &str,
    mut shutdown: watch::Receiver<bool>,
    extra: Option<Router>,
) -> Result<()> {
    let listen_address: std::net::SocketAddr = listen
        .parse()
        .with_context(|| format!("invalid listen address: {listen}"))?;
    if !listen_address.ip().is_loopback() && state.is_unauthenticated() {
        anyhow::bail!(
            "refusing to listen on non-loopback address {listen} without SNET_READ_TOKEN"
        );
    }
    let listener = tokio::net::TcpListener::bind(listen_address)
        .await
        .with_context(|| format!("failed to bind server at {listen}"))?;
    info!(
        listen = %listen,
        authenticated = !state.is_unauthenticated(),
        modules = state.io_labels.len(),
        "SNet API started"
    );
    let router = match extra {
        Some(extra) => build_router(state).merge(extra),
        None => build_router(state),
    };
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = shutdown.changed().await;
        })
        .await
        .context("server failed")
}

/// Convenience for tests and callers that hold labels separately.
pub fn state_with_labels(state: ServerState, labels: Vec<IoModuleLabels>) -> ServerState {
    let mut state = state;
    state.io_labels = Arc::new(labels);
    state
}
