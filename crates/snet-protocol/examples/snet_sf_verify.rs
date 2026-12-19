//! Read-only verifier for a captured SF/PDO write datagram.
//!
//! Usage (the example is built by default and never opens a socket):
//!   cargo run -p snet-protocol --example snet_sf_verify -- <hex>
//!   cargo run -p snet-protocol --example snet_sf_verify -- --verify <hex>
//!
//! `hex` is the complete UDP payload copied from Wireshark ("Copy as Hex
//! Stream"), from the project-ID low bytes through the trailing marker. The
//! tool recomputes the outer CRC32 and the inner chained rolling CRC, judges
//! whether the payload is plaintext SF/PDO or likely encrypted, and prints each
//! Tag record's InfoID / value type / attribute / value.
//!
//! It is the field-capture companion to the opt-in write scaffold
//! (`snet_ao_write_example`): capture one real UWin write, run this, and the
//! unverified items (rolling-CRC chaining, plaintext assumption, exact InfoID
//! bytes, session seq/conn) can be settled by comparison.
//!
//! This example never sends a datagram.

mod common;

use anyhow::{bail, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hex = match args.as_slice() {
        [] => {
            bail!("需要一条完整 UDP 载荷的 hex（Wireshark: Copy as Hex Stream）；用 --help 看用法")
        }
        [flag] if flag == "-h" || flag == "--help" => {
            eprintln!(
                "用法：snet_sf_verify [--verify] <hex>\n\
                 \n\
                 hex 为 SF 数据报的完整 UDP 载荷（从工程 ID 低位到 Tech 尾标）。\n\
                 只读：只打印外层/内层 CRC 和 Tag 字段，不发包、不联网。"
            );
            return Ok(());
        }
        [flag, hex] if flag == "--verify" => hex,
        [hex] => hex,
        _ => bail!("用法：snet_sf_verify [--verify] <hex>"),
    };
    let bytes = common::decode_hex(hex)?;
    common::verify(&bytes);
    Ok(())
}
