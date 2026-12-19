//! Typed client for the HMI backend served as `/api/v2` by `snet web` (see
//! `docs/hmi-backend-design.md`).
//!
//! * [`SnetClient`] wraps the HTTP endpoints. Every method maps to one route of
//!   `snet_hmi::router`; request and response types live in [`model`].
//! * [`SnetClient::connect_live`] opens the `/api/v2/ws` push channel as a [`LiveSocket`].
//!
//! The JSON produced by the server is the contract: the models mirror the handlers, and fields
//! whose shape is owned by another module are kept as [`serde_json::Value`].
//!
//! The client never talks to the field network. It only connects to the server it was given.

pub mod analysis;
pub mod api;
mod client;
mod error;
pub mod live;
pub mod model;

pub use client::SnetClient;
pub use error::{ClientError, ClientResult};
pub use live::{LiveEvent, LiveSocket};
