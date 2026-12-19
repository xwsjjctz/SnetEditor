//! Command-line surface for the UWin SNet toolkit.
//!
//! Everything here works on bytes that already exist: captured datagrams,
//! encrypted engineering-project directories and `.snetcap` files. The only
//! commands that touch a database are the explicit catalogue/snapshot queries
//! and `replay --persist`.

pub mod alarm_info;
pub mod args;
pub mod check_channel;
pub mod command;
pub mod doctor;
pub mod events;
pub mod hardware;
pub mod history;
pub mod hmi_writer;
pub mod lifecycle;
pub mod output;
pub mod picture_info;
pub mod project_config;

pub use args::{
    Cli, DoctorArgs, OutputFormat, SnetArgs, SnetCommand, SnetProjectArgs, SnetProjectCommand,
    SnetWebArgs,
};
pub use command::manage_snet;
