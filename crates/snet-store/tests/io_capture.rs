//! Physical I/O scans end to end: decode, persist, list.
//!
//! Always run synthetic checks. Reference measurements and captured datagrams
//! are local only. Set `SNET_REQUIRE_FIXTURES=1` to require both.
use serde_json::Value;
use snet_protocol::{
    fixtures, io::analog_format, parse_data_frame, parse_io_frame, synthetic, IoDiagnostic, IoKind,
    IoScanBlock, PureRustBlackBox, SnetDataBlock, SnetFrame,
};
use snet_store as database;
use snet_store::SnetIoQuery;

const FIELD: &str = "snet-io/field-20261020.json";

fn decode(bytes: &[u8]) -> IoScanBlock {
    parse_io_frame(&SnetFrame::parse(bytes).unwrap(), Some(&PureRustBlackBox))
        .unwrap()
        .unwrap()
}

async fn memory_pool() -> sqlx::SqlitePool {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    database::migrate(&pool).await.unwrap();
    pool
}

fn query(connector: &str) -> SnetIoQuery {
    SnetIoQuery {
        connector_id: Some(connector.into()),
        fresh_only: true,
        limit: 10000,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------
// Synthetic range checks and an optional comparison with local measurements
// ---------------------------------------------------------------------------------------

#[test]
fn synthetic_analog_ranges_have_expected_units_and_endpoints() {
    for (kind, code, unit, low, high) in [
        (IoKind::Ai, 0x29, "mA", 4.0, 20.0),
        (IoKind::Ao, 0x42, "mA", 4.0, 20.0),
        (IoKind::Ai, 0x34, "V", -10.0, 10.0),
        (IoKind::Ao, 0x57, "V", -5.0, 5.0),
        (IoKind::Ai, 0x36, "Ω", 0.0, 400.0),
    ] {
        for raw in [0, 1, 16384, 32768, u16::MAX] {
            let (_, actual_unit, value) = analog_format(kind, code, raw).unwrap();
            let expected = low + (high - low) * f64::from(raw) / f64::from(u16::MAX);
            assert_eq!(actual_unit, unit);
            assert!((value - expected).abs() < 0.0002);
        }
    }
    assert_eq!(analog_format(IoKind::Ai, 0x2e, 8000).unwrap().2, 0.0);
    assert!(analog_format(IoKind::Ai, 0x3f, 0).is_none());
    assert!(analog_format(IoKind::Ao, 0x5f, 0).is_none());
}

#[test]
fn electrical_conversions_match_local_reference() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/internal/fixtures/snet-io/vendor-conversions.json");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && !fixtures::required(std::env::var("SNET_REQUIRE_FIXTURES").ok().as_deref()) =>
        {
            eprintln!(
                "skipping local conversion comparison: missing {}",
                path.display()
            );
            return;
        }
        Err(e) => panic!("cannot read {}: {e}", path.display()),
    };
    let fixture: Value = serde_json::from_slice(&bytes).expect("invalid conversion reference");
    for (key, kind, mask, unknown) in [
        ("ai", IoKind::Ai, 0x20, &[25u8, 27, 28, 29, 30, 31][..]),
        ("ao", IoKind::Ao, 0x40, &[27u8, 29, 30, 31][..]),
    ] {
        let rows = fixture[key].as_array().unwrap();
        assert!(!rows.is_empty());
        for row in rows {
            let typ = row["type"].as_u64().unwrap() as u8;
            let values = if key == "ai" {
                &row["vendor_boundary_values"]
            } else {
                &row["values"]
            };
            let values = values.as_object().unwrap();
            assert!(!values.is_empty());
            for (raw, expected) in values {
                let actual = analog_format(kind, mask | typ, raw.parse().unwrap());
                if unknown.contains(&typ) {
                    assert!(actual.is_none());
                } else {
                    assert!(
                        (actual.unwrap().2 - expected.as_f64().unwrap()).abs() < 0.0002,
                        "{key} type {typ} raw {raw}: {actual:?} expected {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn demo_scans_decode_identically_through_both_entry_points() {
    let modules = synthetic::demo_modules();
    for (index, bytes) in synthetic::demo_io_datagrams().iter().enumerate() {
        let frame = SnetFrame::parse(bytes).unwrap();
        let decoded = decode(bytes);
        assert_eq!(decoded.station, synthetic::DEMO_STATION);
        assert_eq!(usize::from(decoded.subtype), 3 + index);
        assert_eq!(
            parse_data_frame(&frame, Some(&PureRustBlackBox)).unwrap(),
            Some(SnetDataBlock::Io(decoded.clone()))
        );
        for module in &decoded.modules {
            let slot = usize::from(module.module_index);
            let (node, board) = match modules.get(slot) {
                Some(synthetic::ModuleSpec::Analog {
                    node_address,
                    board_type,
                    ..
                })
                | Some(synthetic::ModuleSpec::Digital {
                    node_address,
                    board_type,
                    ..
                }) => (*node_address, *board_type),
                _ => (0, 0),
            };
            assert_eq!((module.node_address, module.board_type), (node, board));
            for sample in &module.samples {
                assert_eq!(
                    sample.value.is_some(),
                    sample.diagnostic == IoDiagnostic::Normal && sample.decoded_value.is_some()
                );
            }
        }
    }
}

#[test]
fn ciphertext_requires_decoder_and_corruption_never_becomes_a_sample() {
    let mut bytes = synthetic::demo_io_datagrams().swap_remove(1);
    let frame = SnetFrame::parse(&bytes).unwrap();
    assert!(frame.header.is_blackbox_wrapped());
    assert!(parse_io_frame(&frame, None).is_err());
    bytes[32] ^= 0x80;
    assert!(SnetFrame::parse(&bytes).is_err());
}

#[tokio::test]
async fn demo_replay_persists_physical_values_without_a_project_and_handles_board_replacement() {
    let pool = memory_pool().await;
    let observed = chrono::Utc::now();
    let blocks: Vec<_> = synthetic::demo_io_datagrams()
        .iter()
        .map(|bytes| decode(bytes))
        .collect();
    for block in &blocks {
        database::persist_snet_io_block(&pool, "demo", "recorded", observed, 15, 60, block)
            .await
            .unwrap();
    }
    let rows = database::list_snet_io_snapshots(&pool, &query("demo"))
        .await
        .unwrap();
    // 2 × 16 AI + 16 AO + 32 DI + 16 DO.
    assert_eq!(rows.len(), 96);
    let pt100 = |r: &&database::SnetIoSnapshot| {
        r.sample.kind == IoKind::Ai && r.sample.unit.as_deref() == Some("℃")
    };
    assert_eq!(rows.iter().filter(pt100).count(), 16);
    // Channel 3 of the Pt100 board is an underflow: decoded but no value.
    assert_eq!(
        rows.iter()
            .filter(pt100)
            .filter(|r| r.sample.value.is_some())
            .count(),
        15
    );
    assert!(rows.iter().all(|r| r.fresh));
    let type2_count: i64 = sqlx::query_scalar("select count(*) from snet_point_latest")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(type2_count, 0);
    let history: i64 = sqlx::query_scalar("select count(*) from snet_io_module_history")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(history, 8);

    let first = blocks[0].clone();
    let mut replacement = first.clone();
    replacement.modules.truncate(1);
    replacement.modules[0].board_type = 0xfe;
    replacement.modules[0].samples.clear();
    database::persist_snet_io_block(
        &pool,
        "demo",
        "new",
        observed + chrono::Duration::seconds(1),
        15,
        60,
        &replacement,
    )
    .await
    .unwrap();
    // Older data must not resurrect old channels after a board swap.
    database::persist_snet_io_block(&pool, "demo", "old", observed, 15, 60, &first)
        .await
        .unwrap();
    let module_query = SnetIoQuery {
        module_index: Some(0),
        ..query("demo")
    };
    assert!(database::list_snet_io_snapshots(&pool, &module_query)
        .await
        .unwrap()
        .is_empty());
    let modules = database::list_snet_io_modules(&pool, &module_query)
        .await
        .unwrap();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].module.board_type, 0xfe);
    assert_eq!(modules[0].module.raw.len(), 512);
    assert!(
        database::persist_snet_io_block(&pool, "bad", "bad", observed, 0, 60, &first)
            .await
            .is_err()
    );
    let old = observed - chrono::Duration::seconds(30);
    database::persist_snet_io_block(&pool, "stale", "old", old, 15, 60, &first)
        .await
        .unwrap();
    assert!(database::list_snet_io_snapshots(&pool, &query("stale"))
        .await
        .unwrap()
        .is_empty());
    pool.close().await;
}

// ---------------------------------------------------------------------------------------
// Field regressions: local-only capture, skipped when absent
// ---------------------------------------------------------------------------------------

fn field_blocks(fixture: &Value) -> Vec<IoScanBlock> {
    fixture["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| decode(&fixtures::hex(record["datagram_hex"].as_str().unwrap())))
        .collect()
}

#[test]
fn field_datagrams_match_vendor_module_channel_and_value_oracle() {
    let Some(fixture) = fixtures::local_json(FIELD) else {
        return;
    };
    assert_eq!(
        fixture["source_sha256"],
        "9713c9b64d902611c8bb12ff3c23cf6a9db20713b96748580ac5a2723e591fe2"
    );
    let records = fixture["records"].as_array().unwrap();
    assert_eq!(records.len(), 18);
    let mut counts = [0; 4];
    for record in records {
        let bytes = fixtures::hex(record["datagram_hex"].as_str().unwrap());
        let frame = SnetFrame::parse(&bytes).unwrap();
        let decoded = decode(&bytes);
        assert_eq!(
            u64::from(decoded.station),
            record["station"].as_u64().unwrap()
        );
        assert_eq!(
            u64::from(decoded.subtype),
            record["subtype"].as_u64().unwrap()
        );
        assert_eq!(
            parse_data_frame(&frame, Some(&PureRustBlackBox)).unwrap(),
            Some(SnetDataBlock::Io(decoded.clone()))
        );
        for (module, expected) in decoded
            .modules
            .iter()
            .zip(record["modules"].as_array().unwrap())
        {
            assert_eq!(
                u64::from(module.module_index),
                expected["module_index"].as_u64().unwrap()
            );
            assert_eq!(
                u64::from(module.board_type),
                expected["board_type"].as_u64().unwrap()
            );
            assert_eq!(
                u64::from(module.node_address),
                expected["node_address"].as_u64().unwrap()
            );
            let expected_samples = expected["samples"].as_array().unwrap();
            assert_eq!(module.samples.len(), expected_samples.len());
            for (sample, expected) in module.samples.iter().zip(expected_samples) {
                assert_eq!(
                    u64::from(sample.channel),
                    expected["channel"].as_u64().unwrap()
                );
                assert_eq!(serde_json::to_value(sample.kind).unwrap(), expected["kind"]);
                assert_eq!(
                    serde_json::to_value(sample.diagnostic).unwrap(),
                    expected["diagnostic"]
                );
                assert_eq!(
                    u64::from(sample.signal_type),
                    expected["signal_type"].as_u64().unwrap()
                );
                assert_eq!(sample.raw_value.map(u64::from), expected["raw"].as_u64());
                if let Some(value) = expected["decoded"].as_f64() {
                    assert!(
                        (sample.decoded_value.unwrap() - value).abs() < 0.0001,
                        "{sample:?} expected {value}"
                    );
                }
                assert_eq!(
                    sample.value.is_some(),
                    sample.diagnostic == IoDiagnostic::Normal && sample.decoded_value.is_some()
                );
                if decoded.subtype <= 11 && record["ordinal"].as_u64().unwrap() < 100 {
                    match sample.kind {
                        IoKind::Ai => counts[0] += 1,
                        IoKind::Ao => counts[1] += 1,
                        IoKind::Di => counts[2] += 1,
                        IoKind::Do => counts[3] += 1,
                        _ => {}
                    }
                }
            }
        }
    }
    assert_eq!(counts, [112, 48, 128, 48]);
}

#[test]
fn field_ciphertext_requires_decoder() {
    let Some(fixture) = fixtures::local_json(FIELD) else {
        return;
    };
    let record = fixture["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| fixtures::hex(r["datagram_hex"].as_str().unwrap())[12] & 0x80 != 0)
        .unwrap();
    let mut bytes = fixtures::hex(record["datagram_hex"].as_str().unwrap());
    let frame = SnetFrame::parse(&bytes).unwrap();
    assert!(parse_io_frame(&frame, None).is_err());
    bytes[32] ^= 0x80;
    assert!(SnetFrame::parse(&bytes).is_err());
}

#[tokio::test]
async fn field_replay_persists_physical_values_without_a_project() {
    let Some(fixture) = fixtures::local_json(FIELD) else {
        return;
    };
    let pool = memory_pool().await;
    let observed = chrono::Utc::now();
    for block in field_blocks(&fixture) {
        database::persist_snet_io_block(
            &pool,
            "offline-test",
            "recorded",
            observed,
            15,
            60,
            &block,
        )
        .await
        .unwrap();
    }
    let rows = database::list_snet_io_snapshots(&pool, &query("offline-test"))
        .await
        .unwrap();
    assert_eq!(rows.len(), 336);
    let celsius = |r: &&database::SnetIoSnapshot| {
        r.sample.kind == IoKind::Ai && r.sample.unit.as_deref() == Some("℃")
    };
    assert_eq!(rows.iter().filter(celsius).count(), 48);
    assert_eq!(
        rows.iter()
            .filter(celsius)
            .filter(|r| r.sample.value.is_some())
            .count(),
        37
    );
    let history: i64 = sqlx::query_scalar("select count(*) from snet_io_module_history")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(history, 32);
    pool.close().await;
}
