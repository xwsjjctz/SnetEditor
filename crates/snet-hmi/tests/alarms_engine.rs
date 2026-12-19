//! Alarm engine tests with synthetic receiver batches and a fake audit sink.

mod alarms_support;

use alarms_support::*;
use serde_json::{json, Value};
use snet_hmi::alarms::{AckResult, ActiveFilter, AlarmConfigLoad, AlarmEngine, HistoryQuery};
use snet_hmi::core::{event_bus, HmiEvent};
use snet_hmi::testing::{memory_pool, synthetic_registry};
use sqlx::SqlitePool;
use std::sync::{atomic::Ordering, Arc};
use tokio::sync::broadcast;

struct Rig {
    engine: Arc<AlarmEngine>,
    audit: Arc<FakeAudit>,
    events: broadcast::Receiver<HmiEvent>,
    pool: SqlitePool,
}

async fn rig_on(pool: SqlitePool, records: Vec<snet_protocol::alarm_config::AlarmRecord>) -> Rig {
    let bus = event_bus();
    let events = bus.subscribe();
    let audit = Arc::new(FakeAudit::default());
    let engine = AlarmEngine::start_with_config(
        &pool,
        AlarmConfigLoad::from_db(alarm_db(records)),
        Arc::new(synthetic_registry()),
        Arc::new(NoLive),
        bus,
        audit.clone(),
        None,
    )
    .await
    .unwrap();
    Rig {
        engine,
        audit,
        events,
        pool,
    }
}

async fn rig() -> Rig {
    rig_on(
        memory_pool().await,
        vec![analog_record(FV, 2), switch_on_record(PUMP, 0)],
    )
    .await
}

fn drain(events: &mut broadcast::Receiver<HmiEvent>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let HmiEvent::Alarm { payload } = event {
            out.push(payload);
        }
    }
    out
}

fn actions(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|event| {
            format!(
                "{}:{}",
                event["action"].as_str().unwrap(),
                event["kind"].as_str().unwrap_or("-")
            )
        })
        .collect()
}

async fn active(rig: &Rig) -> Vec<Value> {
    alarms(&rig.engine.active(&ActiveFilter::default()).await)
}

#[tokio::test]
async fn local_path_raises_and_returns_with_deadband() {
    let mut rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    assert!(active(&rig).await.is_empty());
    assert!(drain(&mut rig.events).is_empty(), "baseline raises nothing");

    engine.process_batch(&floats(&[(FV, 85.0)], at(1))).await;
    let list = active(&rig).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["kind"], "high");
    assert_eq!(list[0]["status"], "active_unacknowledged");
    assert_eq!(list[0]["level"], 2);
    assert_eq!(list[0]["limit"], 80.0);
    assert_eq!(list[0]["value"], 85.0);
    assert_eq!(list[0]["source"], "local");
    assert_eq!(list[0]["tag"], "FV1001");

    engine.process_batch(&floats(&[(FV, 95.0)], at(2))).await;
    assert_eq!(active(&rig).await.len(), 2);

    // inside the dead band of H (78..80): H holds, HH (88) clears
    engine.process_batch(&floats(&[(FV, 79.0)], at(3))).await;
    let list = active(&rig).await;
    let status_of = |kind: &str| {
        list.iter()
            .find(|alarm| alarm["kind"] == kind)
            .map(|alarm| alarm["status"].as_str().unwrap().to_owned())
    };
    assert_eq!(status_of("high").as_deref(), Some("active_unacknowledged"));
    assert_eq!(
        status_of("high_high").as_deref(),
        Some("returned_unacknowledged")
    );
    engine.process_batch(&floats(&[(FV, 70.0)], at(4))).await;
    assert!(active(&rig).await.iter().all(|a| a["returned"] == true));

    assert_eq!(
        actions(&drain(&mut rig.events)),
        [
            "raise:high",
            "raise:high_high",
            "return:high_high",
            "return:high"
        ]
    );
}

#[tokio::test]
async fn local_path_low_deviation_and_switch() {
    let rig = rig_on(
        memory_pool().await,
        vec![
            snet_protocol::alarm_config::AlarmRecord {
                mask: 0x1F, // deviation enabled
                ..analog_record(FV, 2)
            },
            switch_on_record(PUMP, 0),
        ],
    )
    .await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine.process_batch(&floats(&[(FV, 15.0)], at(1))).await; // low, and a deviation (|Δ| 35 > 2)
    let kinds: Vec<String> = active(&rig)
        .await
        .iter()
        .map(|a| a["kind"].as_str().unwrap().to_owned())
        .collect();
    assert!(kinds.contains(&"low".to_owned()));
    assert!(kinds.contains(&"deviation".to_owned()));
    // a calm sample clears the deviation again
    engine.process_batch(&floats(&[(FV, 15.5)], at(2))).await;
    let list = active(&rig).await;
    let deviation = list.iter().find(|a| a["kind"] == "deviation").unwrap();
    assert_eq!(deviation["returned"], true);

    engine.process_batch(&ints(&[(PUMP, 0)], at(3))).await;
    assert_eq!(
        alarms(
            &engine
                .active(&ActiveFilter {
                    tag: Some("p1001_y".into()),
                    ..Default::default()
                })
                .await
        )
        .len(),
        0
    );
    engine.process_batch(&ints(&[(PUMP, 1)], at(4))).await;
    let pump = alarms(
        &engine
            .active(&ActiveFilter {
                tag: Some("P1001_Y".into()),
                ..Default::default()
            })
            .await,
    );
    assert_eq!(pump.len(), 1);
    assert_eq!(pump[0]["kind"], "switch_on");
    assert_eq!(pump[0]["level"], 0);
}

#[tokio::test]
async fn already_in_alarm_at_start_is_recorded_as_present() {
    let mut rig = rig().await;
    rig.engine
        .process_batch(&floats(&[(FV, 95.0)], at(0)))
        .await;
    let events = drain(&mut rig.events);
    assert_eq!(actions(&events), ["present:high", "present:high_high"]);
    assert_eq!(active(&rig).await.len(), 2);
}

#[tokio::test]
async fn controller_path_follows_status_words() {
    let mut rig = rig().await;
    let engine = &rig.engine;
    // Values only: the station is not known to be controller-computed, local rules apply.
    engine
        .process_batch(&floats(&[(FV, 50.0), (TI, 20.0)], at(0)))
        .await;
    // All-zero status words do not switch the station over.
    engine
        .process_batch(&status(&[(FV, 0), (TI, 0)], at(1)))
        .await;
    let status_json = engine.status().await;
    assert_eq!(status_json["stations"][0]["mode"], "local");
    assert_eq!(status_json["controller_flag_decoded"], false);
    drain(&mut rig.events);

    // The controller reports TI high: the station flips to controller mode.
    engine
        .process_batch(&status(&[(FV, 0), (TI, 0x08)], at(2)))
        .await;
    let status_json = engine.status().await;
    assert_eq!(status_json["stations"][0]["mode"], "controller");
    let list = active(&rig).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["tag"], "TI1001");
    assert_eq!(list[0]["kind"], "high");
    assert_eq!(list[0]["source"], "controller");
    assert_eq!(list[0]["level"], 0, "no alarm.db record: general");

    // FV follows the controller now: a local-limit value does not raise anything.
    engine.process_batch(&floats(&[(FV, 95.0)], at(3))).await;
    assert_eq!(active(&rig).await.len(), 1);
    // ... until the controller says so.
    engine.process_batch(&status(&[(FV, 0x18)], at(4))).await;
    assert_eq!(active(&rig).await.len(), 3);
    // Return on word change.
    engine
        .process_batch(&status(&[(FV, 0x08), (TI, 0)], at(5)))
        .await;
    let list = active(&rig).await;
    let returned: Vec<_> = list.iter().filter(|a| a["returned"] == true).collect();
    assert_eq!(returned.len(), 2); // FV high_high and TI high
    assert_eq!(
        actions(&drain(&mut rig.events)),
        [
            "raise:high",
            "raise:high",
            "raise:high_high",
            "return:high_high",
            "return:high"
        ]
    );
}

#[tokio::test]
async fn controller_station_still_evaluates_points_without_status_words() {
    let rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&status(&[(TI, 0x04)], at(0))).await; // flips station 0
    engine.process_batch(&floats(&[(FV, 50.0)], at(1))).await;
    engine.process_batch(&floats(&[(FV, 85.0)], at(2))).await;
    let list = active(&rig).await;
    let fv = list.iter().find(|a| a["tag"] == "FV1001").unwrap();
    assert_eq!(fv["source"], "local");
}

#[tokio::test]
async fn acknowledge_flow_and_audit() {
    let mut rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine.process_batch(&floats(&[(FV, 85.0)], at(1))).await;
    let id = active(&rig).await[0]["id"].as_u64().unwrap();
    drain(&mut rig.events);

    // audit failure fails the action and changes nothing
    rig.audit.fail.store(true, Ordering::SeqCst);
    assert!(engine.ack("alice", id).await.is_err());
    assert_eq!(active(&rig).await[0]["status"], "active_unacknowledged");
    assert!(drain(&mut rig.events).is_empty());
    rig.audit.fail.store(false, Ordering::SeqCst);

    let (result, view) = engine.ack("alice", id).await.unwrap();
    assert_eq!(result, AckResult::Acknowledged);
    assert_eq!(view["acked_by"], "alice");
    assert_eq!(active(&rig).await[0]["status"], "active_acknowledged");
    assert_eq!(rig.audit.actions(), ["alarm.ack"]);
    assert_eq!(actions(&drain(&mut rig.events)), ["ack:high"]);
    // second ack: conflict; unknown id: not found
    assert_eq!(
        engine.ack("alice", id).await.unwrap_err().status.as_u16(),
        409
    );
    assert_eq!(
        engine.ack("alice", 9999).await.unwrap_err().status.as_u16(),
        404
    );

    // acknowledged + returned = gone
    engine.process_batch(&floats(&[(FV, 60.0)], at(2))).await;
    assert!(active(&rig).await.is_empty());
}

#[tokio::test]
async fn returned_alarm_is_cleared_by_ack() {
    let rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine.process_batch(&floats(&[(FV, 85.0)], at(1))).await;
    engine.process_batch(&floats(&[(FV, 60.0)], at(2))).await;
    let list = active(&rig).await;
    assert_eq!(list[0]["status"], "returned_unacknowledged");
    let id = list[0]["id"].as_u64().unwrap();
    let (result, _) = engine.ack("bob", id).await.unwrap();
    assert_eq!(result, AckResult::Cleared);
    assert!(active(&rig).await.is_empty());
}

#[tokio::test]
async fn ack_many_reports_skipped_ids() {
    let rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine.process_batch(&floats(&[(FV, 95.0)], at(1))).await;
    let ids: Vec<u64> = active(&rig)
        .await
        .iter()
        .map(|a| a["id"].as_u64().unwrap())
        .collect();
    let result = engine
        .ack_many("carol", &[ids[0], ids[0], 4242, ids[1]])
        .await
        .unwrap();
    assert_eq!(result["acknowledged"].as_array().unwrap().len(), 2);
    assert_eq!(result["skipped"].as_array().unwrap().len(), 2);
    assert_eq!(
        rig.audit.actions(),
        ["alarm.ack"],
        "one audit record per request"
    );
}

#[tokio::test]
async fn active_alarms_sort_unacknowledged_first_then_level_then_time() {
    let rig = rig_on(
        memory_pool().await,
        vec![
            analog_record(FV, 1),
            analog_record(TI, 3),
            switch_on_record(PUMP, 0),
        ],
    )
    .await;
    let engine = &rig.engine;
    engine
        .process_batch(&floats(&[(FV, 50.0), (TI, 50.0)], at(0)))
        .await;
    engine.process_batch(&ints(&[(PUMP, 0)], at(0))).await;
    engine.process_batch(&floats(&[(FV, 85.0)], at(1))).await; // level 1
    engine.process_batch(&ints(&[(PUMP, 1)], at(2))).await; // level 0
    engine.process_batch(&floats(&[(TI, 85.0)], at(3))).await; // level 3
    let list = active(&rig).await;
    let order: Vec<&str> = list.iter().map(|a| a["tag"].as_str().unwrap()).collect();
    assert_eq!(order, ["TI1001", "FV1001", "P1001_Y"]);
    // acknowledge the most severe: it drops behind the unacknowledged ones
    let id = list[0]["id"].as_u64().unwrap();
    rig.engine.ack("u", id).await.unwrap();
    let list = active(&rig).await;
    let order: Vec<&str> = list.iter().map(|a| a["tag"].as_str().unwrap()).collect();
    assert_eq!(order, ["FV1001", "P1001_Y", "TI1001"]);
}

#[tokio::test]
async fn shelve_hides_blocks_ack_and_expires() {
    let mut rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine.process_batch(&floats(&[(FV, 85.0)], at(1))).await;
    let id = active(&rig).await[0]["id"].as_u64().unwrap();
    drain(&mut rig.events);

    assert_eq!(
        engine
            .shelve("a", "FV1001", 0, "x")
            .await
            .unwrap_err()
            .status
            .as_u16(),
        400
    );
    assert_eq!(
        engine
            .shelve("a", "FV1001", 5, "  ")
            .await
            .unwrap_err()
            .status
            .as_u16(),
        400
    );
    assert_eq!(
        engine
            .shelve("a", "NOPE", 5, "x")
            .await
            .unwrap_err()
            .status
            .as_u16(),
        404
    );
    let state = engine
        .shelve("a", "fv1001", 5, "sensor check")
        .await
        .unwrap();
    assert_eq!(state["state"], "shelved");
    assert!(active(&rig).await.is_empty());
    let all = alarms(
        &engine
            .active(&ActiveFilter {
                include_shelved: true,
                ..Default::default()
            })
            .await,
    );
    assert_eq!(all[0]["status"], "shelved");
    assert_eq!(engine.ack("a", id).await.unwrap_err().status.as_u16(), 409);
    assert_eq!(rig.audit.actions(), ["alarm.shelve"]);
    assert_eq!(actions(&drain(&mut rig.events)), ["shelve:-"]);
    assert_eq!(engine.tag_states().await["count"], 1);

    // not due yet
    engine.tick(at(1) + chrono::Duration::minutes(1)).await;
    assert_eq!(engine.tag_states().await["count"], 1);
    // expired: back on the list, with an unshelve event by "system"
    engine
        .tick(chrono::Utc::now() + chrono::Duration::minutes(10))
        .await;
    assert_eq!(engine.tag_states().await["count"], 0);
    assert_eq!(active(&rig).await.len(), 1);
    let history = engine
        .history(&HistoryQuery {
            action: Some("unshelve".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(history["events"][0]["user"], "system");
    assert_eq!(history["events"][0]["detail"]["reason"], "expired");
}

#[tokio::test]
async fn alarms_raised_while_shelved_wait_hidden() {
    let rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine.shelve("a", "FV1001", 30, "planned").await.unwrap();
    engine.process_batch(&floats(&[(FV, 85.0)], at(1))).await;
    assert!(active(&rig).await.is_empty());
    engine.unshelve("a", "FV1001", "done").await.unwrap();
    assert_eq!(active(&rig).await.len(), 1);
    assert_eq!(
        engine
            .unshelve("a", "FV1001", "")
            .await
            .unwrap_err()
            .status
            .as_u16(),
        409
    );
}

#[tokio::test]
async fn suppress_and_out_of_service_remove_and_block() {
    let rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine.process_batch(&floats(&[(FV, 85.0)], at(1))).await;
    assert_eq!(active(&rig).await.len(), 1);

    engine
        .suppress("eng", "FV1001", "wiring fault")
        .await
        .unwrap();
    assert!(active(&rig).await.is_empty());
    engine.process_batch(&floats(&[(FV, 95.0)], at(2))).await;
    assert!(active(&rig).await.is_empty(), "no alarms while suppressed");
    engine.unsuppress("eng", "FV1001", "").await.unwrap();
    // nothing is back-filled: the alarm that is still present is not re-listed
    assert!(active(&rig).await.is_empty());
    // a new transition after the lift raises again
    engine.process_batch(&floats(&[(FV, 40.0)], at(3))).await;
    engine.process_batch(&floats(&[(FV, 85.0)], at(4))).await;
    assert_eq!(active(&rig).await.len(), 1);

    engine
        .out_of_service("eng", "FV1001", "removed")
        .await
        .unwrap();
    assert!(active(&rig).await.is_empty());
    let states = engine.tag_states().await;
    assert_eq!(states["states"][0]["state"], "out_of_service");
    engine.in_service("eng", "FV1001", "back").await.unwrap();
    assert_eq!(engine.tag_states().await["count"], 0);
    assert_eq!(
        rig.audit.actions(),
        [
            "alarm.suppress",
            "alarm.unsuppress",
            "alarm.out_of_service",
            "alarm.in_service"
        ]
    );
    let history = engine
        .history(&HistoryQuery {
            tag: Some("fv1001".into()),
            action: Some("removed".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(history["count"], 2);
}

#[tokio::test]
async fn states_survive_restart_and_acked_alarms_stay_acked() {
    let rig1 = rig().await;
    let pool = rig1.pool.clone();
    rig1.engine
        .process_batch(&floats(&[(FV, 50.0)], at(0)))
        .await;
    rig1.engine
        .process_batch(&floats(&[(FV, 85.0)], at(1)))
        .await;
    let id = active(&rig1).await[0]["id"].as_u64().unwrap();
    rig1.engine.ack("a", id).await.unwrap();
    rig1.engine
        .shelve("a", "TI1001", 60, "calibration")
        .await
        .unwrap();
    rig1.engine
        .suppress("a", "P1001_Y", "bad contact")
        .await
        .unwrap();
    drop(rig1);

    let rig2 = rig_on(pool, vec![analog_record(FV, 2), switch_on_record(PUMP, 0)]).await;
    let states = rig2.engine.tag_states().await;
    assert_eq!(states["count"], 2);
    // rebuilt from live data: present, acknowledged as before, with a fresh id
    rig2.engine
        .process_batch(&floats(&[(FV, 85.0)], at(100)))
        .await;
    let list = active(&rig2).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["status"], "active_acknowledged");
    assert_eq!(list[0]["baseline"], true);
    assert!(list[0]["id"].as_u64().unwrap() > id);
    // the suppressed switch point stays quiet
    rig2.engine
        .process_batch(&ints(&[(PUMP, 1)], at(101)))
        .await;
    assert_eq!(active(&rig2).await.len(), 1);
}

#[tokio::test]
async fn history_filters_and_orders_newest_first() {
    let rig = rig().await;
    let engine = &rig.engine;
    engine.process_batch(&floats(&[(FV, 50.0)], at(0))).await;
    engine
        .process_batch(&floats(&[(FV, 85.0)], at(10)).clone())
        .await;
    engine.process_batch(&floats(&[(FV, 60.0)], at(20))).await;
    engine.process_batch(&ints(&[(PUMP, 0)], at(21))).await;
    engine.process_batch(&ints(&[(PUMP, 1)], at(30))).await;

    let all = engine
        .history(&HistoryQuery {
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    let kinds: Vec<(&str, &str)> = all["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["action"].as_str().unwrap(), e["tag"].as_str().unwrap()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("raise", "P1001_Y"),
            ("return", "FV1001"),
            ("raise", "FV1001")
        ]
    );
    let only_fv = engine
        .history(&HistoryQuery {
            tag: Some("fv1001".into()),
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(only_fv["count"], 2);
    let window = engine
        .history(&HistoryQuery {
            from_ms: Some(at(15).timestamp_millis()),
            to_ms: Some(at(25).timestamp_millis()),
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(window["count"], 1);
    assert_eq!(window["events"][0]["action"], "return");
    let limited = engine
        .history(&HistoryQuery {
            limit: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(limited["count"], 1);
}

#[tokio::test]
async fn config_and_status_report() {
    let rig = rig().await;
    let engine = &rig.engine;
    let fv = engine.config(Some("FV1001")).unwrap();
    assert_eq!(fv["enabled"], true);
    assert_eq!(fv["class"], "analog");
    assert_eq!(fv["analog"]["high"], 80.0);
    assert_eq!(fv["analog"]["deadband"], 2.0);
    assert_eq!(fv["level"], 2);
    assert_eq!(fv["level_zh"], "严重");
    let pump = engine.config(Some("P1001_Y")).unwrap();
    assert_eq!(pump["class"], "switch");
    assert_eq!(pump["switch"], "on");
    assert_eq!(engine.config(Some("TI1001")).unwrap()["enabled"], false);
    assert_eq!(
        engine.config(Some("NOPE")).unwrap_err().status.as_u16(),
        404
    );
    assert_eq!(engine.config(None).unwrap()["count"], 2);

    let status = engine.status().await;
    assert_eq!(status["config"]["points"], 2);
    assert_eq!(status["alarms"]["active_unacknowledged"], 0);
    assert_eq!(status["path"], "auto");
    let _ = json!(null);
}

#[tokio::test]
async fn tap_task_feeds_the_engine() {
    let pool = memory_pool().await;
    let (tx, rx) = broadcast::channel(16);
    let engine = AlarmEngine::start_with_config(
        &pool,
        AlarmConfigLoad::from_db(alarm_db(vec![analog_record(FV, 0)])),
        Arc::new(synthetic_registry()),
        Arc::new(NoLive),
        event_bus(),
        Arc::new(FakeAudit::default()),
        Some(rx),
    )
    .await
    .unwrap();
    tx.send(Arc::new(floats(&[(FV, 50.0)], at(0)))).unwrap();
    tx.send(Arc::new(floats(&[(FV, 85.0)], at(1)))).unwrap();
    for _ in 0..100 {
        if !alarms(&engine.active(&ActiveFilter::default()).await).is_empty() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("alarm never appeared");
}
