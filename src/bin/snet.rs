//! `snet`: the single entry point for the UWin SNet toolkit.
//!
//! Every subcommand operates on bytes that already exist — captures, encrypted
//! engineering projects, or a replay file — except the explicit snapshot and
//! catalogue queries, which only read the inspector database, and `snet web`,
//! which serves the read-only console.

use anyhow::{anyhow, Result};
use clap::Parser;
use snet_cli::{manage_snet, Cli, SnetArgs};

/// Stack for the thread that parses the command line and runs the command. clap's derive builds
/// the whole subcommand tree in one frame, and in a debug build that frame alone passes the
/// 1 MiB main-thread stack of Windows once `apu` has about a dozen subcommands (even
/// `snet --version` overflowed).
const STACK_BYTES: usize = 32 * 1024 * 1024;

fn main() -> Result<()> {
    std::thread::Builder::new()
        .name("snet".into())
        .stack_size(STACK_BYTES)
        .spawn(run)?
        .join()
        .map_err(|_| anyhow!("snet terminated by a panic"))?
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(manage_snet(
            SnetArgs {
                command: cli.command,
            },
            cli.output,
        ))
}
