//! HTTP API for decoded SNet data. The base router exposes read-only snapshot endpoints.
//!
//! [`run_console`] is the whole process: multicast receiver, persistence worker,
//! HTTP server and shutdown handling. The `snet web` subcommand
//! calls it, so there is only one console entry point to keep working.
//!
//! Access control is a single read-only bearer token (`SNET_READ_TOKEN`). When no
//! token is configured the listener refuses any non-loopback address.

pub mod auth;
pub mod config;
pub mod console;
pub mod error;
pub mod handlers;
pub mod logging;
pub mod router;
pub mod state;

pub use config::{
    apply_point_scale_overrides, channel_scales_from_project, connector_from_project,
    io_labels_from_design, io_labels_from_project, labels_for, merge_io_labels, parse_io_overrides,
    resolve_config, scales_for, validate_point_scale_overrides, ChannelScale, IoChannelLabel,
    IoModuleLabels, WebConfig,
};
pub use console::{run_console, run_console_with_config, ConsoleOptions, HmiWriter};
pub use error::ApiError;
pub use router::{build_router, serve, serve_with};
pub use state::ServerState;
