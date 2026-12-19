//! Structured create / edit / delete for UWin operator-station pictures (`Data63/pic`).
//!
//! **Nothing here has been verified against a save made by the vendor picture editor**; every
//! operation returns [`EditReport`] warnings and the findings notes
//! (local notes) list the reference saves needed.

mod config;
mod gallery;
mod group_ops;
mod ini;
mod ops;
mod popup;
mod project;
mod runtime_write;
mod serialize;
mod widgets;

pub use config::*;
pub use gallery::*;
pub use ini::*;
pub use ops::*;
pub use project::*;
pub use runtime_write::*;
pub use serialize::*;
pub use widgets::*;
