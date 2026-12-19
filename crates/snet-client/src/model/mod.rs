//! Request and response types of `/api/v2`. Field names and enum spellings are the JSON the
//! server writes; see the handlers in `crates/snet-hmi/src` for the source of each one.

pub mod alarms;
pub mod auth;
pub mod history;
pub mod live;
pub mod ops;
pub mod pictures;
pub mod tags;

pub use alarms::*;
pub use auth::*;
pub use history::*;
pub use live::*;
pub use ops::*;
pub use pictures::*;
pub use tags::*;

use serde::{Deserialize, Deserializer};

/// A number that the server may write as `null` (JSON has no NaN): `null` reads as NaN.
pub(crate) fn f64_or_nan<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    Ok(Option::<f64>::deserialize(deserializer)?.unwrap_or(f64::NAN))
}

/// `{"ok": true}` style answers. The field is optional so an empty object also decodes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OkResponse {
    #[serde(default)]
    pub ok: bool,
}
