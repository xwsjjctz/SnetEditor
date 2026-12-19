//! Controller status (Type-1 subtype 1) and module communication counters (subtype 23):
//! decode, persist, list.
//!
//! The always-run tests use the synthetic demo controllers from
//! `snet_protocol::synthetic`. The field regressions replay real datagrams from the
//! local-only `tests/fixtures/snet-io/controller-comm-20261020.json` and skip when it
//! is absent (`SNET_REQUIRE_FIXTURES=1` makes that a failure).
use serde_json::Value;
use snet_protocol::{
    assess_io_comm, fixtures, parse_data_frame, synthetic, IoCommState, PureRustBlackBox,
    SnetDataBlock, SnetFrame,
};
use snet_store as database;
use snet_store::SnetIoCommRecorder;

const FIELD: &str = "snet-io/controller-comm-20261020.json";

/// `(observed_millis, sender, block)` in arrival order.
type Observed = (i64, String, SnetDataBlock);

fn decode(bytes: &[u8]) -> SnetDataBlock {
    parse_data_frame(&SnetFrame::parse(bytes).unwrap(), Some(&PureRustBlackBox))
        .unwrap()
        .unwrap()
}

/// The demo cabinet as it would arrive: both controllers, then two counter snapshots
/// `DEMO_COMM_WINDOW_MILLIS` apart. Senders use the documentation range 192.0.2.0/24.
fn demo_blocks() -> Vec<Observed> {
    let start = 1_700_000_000_000;
    let mut out: Vec<Observed> = synthetic::demo_controller_specs()
        .iter()
        .map(|spec| {
            (
                start,
                format!("192.0.2.{}:46286", spec.snet_address),
                decode(&synthetic::controller_status_datagram(
                    synthetic::DEMO_STATION,
                    spec,
                )),
            )
        })
        .collect();
    for (index, counters) in synthetic::demo_comm_counters().iter().enumerate() {
        out.push((
            start + index as i64 * synthetic::DEMO_COMM_WINDOW_MILLIS,
            "192.0.2.2:46286".into(),
            decode(&synthetic::io_comm_datagram(
                synthetic::DEMO_STATION,
                counters,
            )),
        ));
    }
    out
}

fn field_blocks() -> Option<Vec<Observed>> {
    let fixture: Value = fixtures::local_json(FIELD)?;
    assert_eq!(
        fixture["source_sha256"],
        "296b47b9a3950f05ee7157676ab9a33df45d035af47f262787fc6c09de834cc0"
    );
    Some(
        fixture["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| {
                (
                    record["observed_millis"].as_i64().unwrap(),
                    record["sender"].as_str().unwrap().to_owned(),
                    decode(&fixtures::hex(record["datagram_hex"].as_str().unwrap())),
                )
            })
            .collect(),
    )
}

/// Persist `blocks` under connector `id`, then check what the store lists back.
async fn persist_and_list(id: &str, blocks: Vec<Observed>, window: i64, present: usize) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    database::migrate(&pool).await.unwrap();
    let mut recorder = SnetIoCommRecorder::default();
    for (millis, sender, block) in blocks {
        let at = chrono::DateTime::from_timestamp_millis(millis).unwrap();
        match &block {
            SnetDataBlock::Controller(status) => {
                database::persist_snet_controller_status(&pool, id, &sender, at, 15, status)
                    .await
                    .unwrap()
            }
            SnetDataBlock::IoComm(comm) => {
                let baseline = recorder.baseline(id, at, comm);
                database::persist_snet_io_comm(&pool, id, &sender, at, 15, comm, baseline.as_ref())
                    .await
                    .unwrap()
            }
            other => panic!("unexpected block {other:?}"),
        }
    }
    let controllers = database::list_snet_controllers(&pool, Some(id), Some(0))
        .await
        .unwrap();
    assert_eq!(controllers.len(), 2);
    assert!(controllers.iter().all(|c| !c.fresh), "replayed time is old");
    let comm = database::list_snet_io_comm(&pool, Some(id), None)
        .await
        .unwrap();
    assert_eq!(comm.len(), 1);
    assert_eq!(comm[0].window_millis, Some(window));
    assert_eq!(comm[0].modules[present - 1].state, IoCommState::Normal);
    assert_eq!(comm[0].modules[present].state, IoCommState::NoResponse);
    pool.close().await;
}

// ---------------------------------------------------------------------------------------
// Always run: synthetic demo controllers
// ---------------------------------------------------------------------------------------

#[test]
fn demo_controller_status_decodes_every_field() {
    let statuses: Vec<_> = demo_blocks()
        .into_iter()
        .filter_map(|(_, sender, block)| match block {
            SnetDataBlock::Controller(status) => Some((sender, status)),
            _ => None,
        })
        .collect();
    assert_eq!(statuses.len(), 2);
    for (sender, status) in &statuses {
        assert_eq!(status.station, synthetic::DEMO_STATION);
        assert_eq!(status.raw.len(), 448);
        assert_eq!(status.hardware_code, 0x82);
        assert_eq!(status.cnet_ok, [true, true]);
        assert_eq!(status.project_id, synthetic::DEMO_PROJECT_ID);
        assert_eq!(
            (
                status.rdb_version,
                status.apu_version,
                status.program_version,
                status.io_version
            ),
            (80, 1583, 20_260_101, 212)
        );
        assert_eq!(status.memory_total, 512 * 1024 * 1024);
        assert_eq!(status.memory_usage_percent, Some(6));
        assert_eq!(status.cnet_load_raw, [1000, 2000]);
        assert!(sender.starts_with(&format!("192.0.2.{}:", status.snet_address)));
    }
    let main = &statuses[0].1;
    assert_eq!(
        (main.snet_address, main.run_flags, main.main_run),
        (2, 0xC7, true)
    );
    assert_eq!(main.system_time_seconds, Some(3600));
    assert_eq!(main.cpu_usage_percent, 12);
    let standby = &statuses[1].1;
    assert_eq!(
        (standby.snet_address, standby.run_flags, standby.main_run),
        (3, 0x87, false)
    );
    assert_eq!(standby.cpu_usage_percent, 27);
}

#[test]
fn demo_comm_counters_separate_present_modules_from_empty_slots() {
    let counters: Vec<_> = demo_blocks()
        .into_iter()
        .filter_map(|(millis, _, block)| match block {
            SnetDataBlock::IoComm(block) => Some((millis, block)),
            _ => None,
        })
        .collect();
    assert_eq!(counters.len(), 2);
    let (first_at, first) = &counters[0];
    let (last_at, last) = &counters[1];
    assert_eq!(last_at - first_at, synthetic::DEMO_COMM_WINDOW_MILLIS);
    assert_eq!(first.counters[0], [100_000, 99_999, 100_000, 99_999]);
    assert_eq!(first.counters[5], [1250, 1250, 0, 0]);
    for module in 0..64 {
        let (delta, state) = assess_io_comm(first.counters[module], last.counters[module]);
        let expected = if module < 5 {
            IoCommState::Normal
        } else {
            IoCommState::NoResponse
        };
        assert_eq!(state, expected, "module {module}");
        assert!(delta.unwrap()[0] > 0);
    }
}

#[tokio::test]
async fn demo_blocks_persist_and_list_with_a_baseline() {
    persist_and_list("demo", demo_blocks(), synthetic::DEMO_COMM_WINDOW_MILLIS, 5).await;
}

// ---------------------------------------------------------------------------------------
// Field regressions: local-only capture, skipped when absent
// ---------------------------------------------------------------------------------------

#[test]
fn field_controller_status_matches_vendor_fields() {
    let Some(blocks) = field_blocks() else {
        return;
    };
    let statuses: Vec<_> = blocks
        .iter()
        .filter_map(|(_, sender, block)| match block {
            SnetDataBlock::Controller(status) => Some((sender, status)),
            _ => None,
        })
        .collect();
    assert_eq!(statuses.len(), 2);
    for (sender, status) in &statuses {
        assert_eq!(status.station, 0);
        assert_eq!(status.raw.len(), 448);
        assert_eq!(status.hardware_code, 0x82);
        assert_eq!(status.cnet_ok, [true, true]);
        // A real project ID is present (its value is not pinned here, to keep the
        // field project ID out of the committed source); both controllers agree below.
        assert_ne!(status.project_id, 0);
        assert_eq!(
            (
                status.rdb_version,
                status.apu_version,
                status.program_version,
                status.io_version
            ),
            (80, 1583, 20_051_212, 212)
        );
        assert_eq!(status.memory_total, 512 * 1024 * 1024);
        assert_eq!(status.memory_usage_percent, Some(4));
        assert_eq!(status.cnet_load_raw, [2_139_029, 2_124_973]);
        let ip = sender.split(':').next().unwrap();
        assert!(
            ip.ends_with(&format!(".{}", status.snet_address)),
            "{sender}"
        );
    }
    assert_eq!(statuses[0].1.project_id, statuses[1].1.project_id);
    let main = statuses[0].1;
    assert_eq!(main.snet_address, 2);
    assert_eq!((main.run_flags, main.main_run), (0xC7, true));
    assert_eq!(main.system_time_seconds, Some(7683));
    assert_eq!(main.cpu_usage_percent, 12);
    let standby = statuses[1].1;
    assert_eq!(standby.snet_address, 3);
    assert_eq!((standby.run_flags, standby.main_run), (0x87, false));
    assert_eq!(standby.cpu_usage_percent, 27);
}

#[test]
fn field_comm_counters_separate_present_modules_from_empty_slots() {
    let Some(blocks) = field_blocks() else {
        return;
    };
    let counters: Vec<_> = blocks
        .into_iter()
        .filter_map(|(millis, _, block)| match block {
            SnetDataBlock::IoComm(block) => Some((millis, block)),
            _ => None,
        })
        .collect();
    assert_eq!(counters.len(), 2);
    let (first_at, first) = &counters[0];
    let (last_at, last) = &counters[1];
    assert_eq!(last_at - first_at, 29_499);
    assert_eq!(first.counters[0], [116_942, 116_941, 116_942, 116_941]);
    // The three DO boards (modules 12, 15, 16) poll path 0 more often.
    assert_eq!(first.counters[12], [18_726, 16_387, 18_726, 16_387]);
    assert_eq!(first.counters[17], [1465, 1465, 0, 0]);
    assert_eq!(last.counters[0], [119_890, 119_889, 119_890, 119_889]);
    assert_eq!(last.counters[63], [1501, 1501, 0, 0]);
    for module in 0..64 {
        let (delta, state) = assess_io_comm(first.counters[module], last.counters[module]);
        let expected = if module < 17 {
            IoCommState::Normal
        } else {
            IoCommState::NoResponse
        };
        assert_eq!(state, expected, "module {module}");
        assert!(delta.unwrap()[0] > 0);
    }
}

#[tokio::test]
async fn field_blocks_persist_and_list_with_a_baseline() {
    let Some(blocks) = field_blocks() else {
        return;
    };
    persist_and_list("field", blocks, 29_499, 17).await;
}
