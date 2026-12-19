//! Log formatting shared by the binaries.
//!
//! Compact output keeps `field=value` pairs on one line so a plant log collector
//! can parse them; JSON is available for aggregation systems.

use clap::ValueEnum;
use std::fmt;
use tracing::field::Field;
use tracing_subscriber::{
    field::MakeExt,
    fmt::{format, time::ChronoLocal},
    EnvFilter,
};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum LogFormat {
    Compact,
    Pretty,
    Json,
}

fn plain_log_fields() -> impl for<'writer> format::FormatFields<'writer> + Clone {
    format::debug_fn(
        |writer: &mut format::Writer<'_>, field: &Field, value: &dyn fmt::Debug| {
            let name = field.name().strip_prefix("r#").unwrap_or(field.name());
            if name == "message" {
                write!(writer, "{value:?}")
            } else {
                write!(writer, "{name}={value:?}")
            }
        },
    )
    .delimited(" ")
}

pub fn init_logging(format: LogFormat) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    match format {
        LogFormat::Compact => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .with_writer(std::io::stderr)
            .with_timer(ChronoLocal::rfc_3339())
            .fmt_fields(plain_log_fields())
            .compact()
            .init(),
        LogFormat::Pretty => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .with_writer(std::io::stderr)
            .with_timer(ChronoLocal::rfc_3339())
            .pretty()
            .init(),
        LogFormat::Json => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .with_timer(ChronoLocal::rfc_3339())
            .json()
            .init(),
    }
}
