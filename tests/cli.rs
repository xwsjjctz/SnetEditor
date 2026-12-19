//! End-to-end CLI guarantees: the offline replay path must never open a database
//! unless persistence is explicitly requested, and persisted values must be
//! queryable without any engineering project.
//!
//! The capture is the synthetic demo cabinet (`snet_protocol::synthetic`): four scan
//! frames, one of them BlackBox-encrypted, 96 channels in all.

use serde_json::Value;
use snet_protocol::{read_capture, synthetic, write_capture, CaptureRecord};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("snet-cli-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn capture_path(dir: &Path) -> PathBuf {
    // Recorded a minute ago: old enough that nothing reads back as fresh.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    let start = now - 60_000;
    let records: Vec<_> = synthetic::demo_io_datagrams()
        .into_iter()
        .enumerate()
        .map(|(index, datagram)| CaptureRecord {
            observed_millis: start + index as i64 * 100,
            sender: "192.0.2.2:46286".parse().expect("socket"),
            datagram,
        })
        .collect();
    let path = dir.join("demo.snetcap");
    write_capture(&path, &records).expect("write capture");
    path
}

fn invoke(database: &PathBuf, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_snet"))
        .env("SNET_DATABASE_PATH", database)
        .args(args)
        .output()
        .expect("run snet");
    assert!(
        output.status.success(),
        "snet {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).expect("json output")
}

#[test]
fn replay_dry_run_never_creates_a_database() {
    let dir = workspace();
    let database = dir.join("io.db");
    let capture = capture_path(&dir);
    let dry = invoke(
        &database,
        &["--output", "json", "replay", capture.to_str().unwrap()],
    );
    assert_eq!(dry["io_blocks"], 4);
    assert_eq!(dry["invalid"], 0);
    assert_eq!(dry["io_channel_observations"], 96);
    assert_eq!(dry["persisted"], false);
    assert!(
        !database.exists(),
        "a validation-only replay must not open a database"
    );
    // The capture must also be readable back by the library that wrote it.
    assert_eq!(
        read_capture(&capture).expect("read back").len(),
        synthetic::demo_io_datagrams().len()
    );
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn explicit_persist_then_query_returns_physical_channel_state() {
    let dir = workspace();
    let database = dir.join("io.db");
    let capture = capture_path(&dir);
    let path = capture.to_str().expect("path");
    let persisted = invoke(
        &database,
        &[
            "--output",
            "json",
            "replay",
            path,
            "--persist",
            "--connector-id",
            "demo-test",
        ],
    );
    assert_eq!(persisted["io_blocks"], 4);
    assert_eq!(persisted["persisted"], true);

    let all = invoke(
        &database,
        &[
            "--output",
            "json",
            "io-snapshot",
            "--connector-id",
            "demo-test",
            "--limit",
            "10000",
        ],
    );
    assert_eq!(all.as_array().expect("rows").len(), 96);
    assert!(all
        .as_array()
        .expect("rows")
        .iter()
        .all(|row| row["fresh"] == false));

    let filtered = invoke(
        &database,
        &[
            "--output",
            "json",
            "io-snapshot",
            "--connector-id",
            "demo-test",
            "--module-index",
            "1",
            "--channel",
            "3",
        ],
    );
    let rows = filtered.as_array().expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["sample"]["diagnostic"], "underflow");
    assert_eq!(rows[0]["sample"]["value"], Value::Null);
    assert_eq!(rows[0]["sample"]["decoded_value"], -200.0);

    fs::remove_dir_all(dir).expect("cleanup");
}

fn doctor_arguments(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_snet"))
        .args(args)
        .output()
        .expect("run snet doctor")
}

#[test]
fn doctor_reports_a_healthy_path_once_frames_arrive() {
    let port = std::net::UdpSocket::bind("127.0.0.1:0")
        .expect("pick a free port")
        .local_addr()
        .expect("local address")
        .port();
    let bind = format!("127.0.0.1:{port}");
    let datagram = synthetic::demo_io_datagrams().swap_remove(0);

    // Unicast to the bound port exercises the same receive/parse path as a
    // multicast frame, without depending on how the CI host routes multicast.
    // The sender keeps going for longer than the probe window so a slow process
    // start (parallel test runs) cannot make the probe miss every packet.
    let sender = std::thread::spawn(move || {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender socket");
        for index in 0..40 {
            if index % 3 == 0 {
                socket
                    .send_to(&[0u8; 4], ("127.0.0.1", port))
                    .expect("send junk");
            } else {
                socket
                    .send_to(&datagram, ("127.0.0.1", port))
                    .expect("send frame");
            }
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    });

    let output = doctor_arguments(&[
        "doctor",
        "--interface-address",
        "127.0.0.1",
        "--group",
        "239.255.42.99",
        "--bind",
        &bind,
        "--seconds",
        "3",
        "--no-nic-stats",
        "--json",
    ]);
    sender.join().expect("sender finishes");
    assert!(
        output.status.success(),
        "snet doctor should pass: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("json report");
    assert_eq!(report["verdict"], "ok");
    let target = &report["targets"][0];
    assert_eq!(target["interface_address"], "127.0.0.1");
    assert!(target["accepted_frames"].as_u64().unwrap() >= 1);
    assert!(target["invalid_frames"].as_u64().unwrap() >= 1);
    assert!(target["senders"][0]["sender"] == "127.0.0.1");
}

#[test]
fn doctor_fails_loudly_when_the_address_is_not_on_this_machine() {
    let output = doctor_arguments(&[
        "doctor",
        "--interface-address",
        "192.0.2.77",
        "--group",
        "239.255.42.99",
        "--bind",
        "127.0.0.1:0",
        "--seconds",
        "1",
        "--no-nic-stats",
        "--json",
    ]);
    assert!(!output.status.success(), "a broken path must exit non-zero");
    let report: Value = serde_json::from_slice(&output.stdout).expect("json report");
    assert_eq!(report["verdict"], "address_missing");
    let checks = report["targets"][0]["checks"].as_array().expect("checks");
    assert_eq!(checks[0]["name"], "本机地址");
    assert_eq!(checks[0]["status"], "fail");
    assert!(String::from_utf8_lossy(&output.stderr).contains("地址无效"));
}

#[test]
fn project_file_encode_refuses_to_overwrite_its_template() {
    let dir = workspace();
    let template = dir.join("CtrlPrjSrc.iec");
    fs::write(&template, b"not really an encrypted project file").expect("write template");
    let output = Command::new(env!("CARGO_BIN_EXE_snet"))
        .args([
            "project-file-encode",
            template.to_str().expect("path"),
            template.to_str().expect("path"),
            template.to_str().expect("path"),
        ])
        .output()
        .expect("run snet project-file-encode");
    assert!(
        !output.status.success(),
        "overwriting the template must fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("would overwrite the template"),
        "stderr: {stderr}"
    );
    // The vendor file is untouched: the command must not have opened it for writing.
    assert_eq!(
        fs::read(&template).expect("read template"),
        b"not really an encrypted project file"
    );
    fs::remove_dir_all(dir).expect("cleanup");
}
