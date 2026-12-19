//! Engine-level tests of the ops module with fake writer / audit / live sources and a
//! synthetic faceplate inventory. Nothing here touches a network or a project.

use axum::http::StatusCode;
use chrono::Utc;
use snet_apu::faceplate::{
    ActionDelay, FaceplateInventory, FaceplateTarget, Operation, OperationKind, Origin, PinBinding,
    PinInfo, PointAttribute, PointRef, Precondition, StepValue, TargetKind, VendorFaceplate,
    WriteStep,
};
use snet_hmi::core::{
    event_bus, ApiError, AuditEntry, AuditSink, BoxFuture, Capability, EventBus, HmiEvent,
    LiveSource, LiveValue, OpRequest, PointWriter, Principal, PrincipalSource, Tag, TagId,
    TagRegistry, ValueKind, WriteOutcome,
};
use snet_hmi::ops::{self, EngineParts, OpsEngine};
use snet_hmi::testing::{memory_pool, FixedPrincipal};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

// ---------------------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Call {
    kind: &'static str,
    id: TagId,
    value: f32,
    seconds: u32,
    at: Instant,
}

struct FakeWriter {
    enabled: AtomicBool,
    calls: Mutex<Vec<Call>>,
    refuse: Mutex<HashSet<usize>>,
    error: Mutex<HashSet<usize>>,
}

impl FakeWriter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(true),
            calls: Mutex::new(Vec::new()),
            refuse: Mutex::new(HashSet::new()),
            error: Mutex::new(HashSet::new()),
        })
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn record(
        &self,
        kind: &'static str,
        id: TagId,
        value: f32,
        seconds: u32,
    ) -> Result<WriteOutcome, String> {
        let mut calls = self.calls.lock().unwrap();
        let nth = calls.len();
        calls.push(Call {
            kind,
            id,
            value,
            seconds,
            at: Instant::now(),
        });
        if self.error.lock().unwrap().contains(&nth) {
            return Err("link down".into());
        }
        if self.refuse.lock().unwrap().contains(&nth) {
            return Ok(WriteOutcome {
                ok: false,
                status: Some(3),
                detail: "refused by controller".into(),
            });
        }
        Ok(WriteOutcome {
            ok: true,
            status: Some(0),
            detail: "ok".into(),
        })
    }
}

impl PointWriter for FakeWriter {
    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }
    fn write(&self, id: TagId, value: f32) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        let outcome = self.record("write", id, value, 0);
        Box::pin(async move { outcome })
    }
    fn force(
        &self,
        id: TagId,
        value: f32,
        seconds: u32,
    ) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        let outcome = self.record("force", id, value, seconds);
        Box::pin(async move { outcome })
    }
    fn release(&self, id: TagId) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        let outcome = self.record("release", id, 0.0, 0);
        Box::pin(async move { outcome })
    }
}

struct FakeAudit {
    entries: Mutex<Vec<AuditEntry>>,
    down: AtomicBool,
}

impl FakeAudit {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(Vec::new()),
            down: AtomicBool::new(false),
        })
    }
    fn entries(&self) -> Vec<AuditEntry> {
        self.entries.lock().unwrap().clone()
    }
}

impl AuditSink for FakeAudit {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'_, Result<(), ApiError>> {
        let result = if self.down.load(Ordering::SeqCst) {
            Err(ApiError::internal("audit store down"))
        } else {
            self.entries.lock().unwrap().push(entry);
            Ok(())
        };
        Box::pin(async move { result })
    }
}

#[derive(Default)]
struct FakeLive(Mutex<HashMap<TagId, LiveValue>>);

impl FakeLive {
    fn set(&self, id: TagId, value: f64, stale: bool) {
        self.0.lock().unwrap().insert(
            id,
            LiveValue {
                value,
                quality: Some(0),
                alarm_word: None,
                updated_at: Utc::now(),
                stale,
                source: "test".into(),
            },
        );
    }
}

impl LiveSource for FakeLive {
    fn get(&self, id: TagId) -> Option<LiveValue> {
        self.0.lock().unwrap().get(&id).cloned()
    }
}

// ---------------------------------------------------------------------------------------
// Synthetic project
// ---------------------------------------------------------------------------------------

const SPT: u16 = 20;
const MVT: u16 = 21;
const AMT: u16 = 22;
const PVT: u16 = 23;
const SR1T: u16 = 30;
const SP1T: u16 = 31;
const SP1_SRC: u16 = 32;
const ODD: u16 = 40;

fn id(index: u16) -> TagId {
    TagId { station: 0, index }
}

fn tag(name: &str, index: u16, kind: ValueKind, range: Option<(f64, f64)>) -> Tag {
    Tag {
        id: id(index),
        name: name.into(),
        comment: Some(format!("synthetic {name}")),
        unit: None,
        kind,
        range,
        io: None,
        group: None,
        info_id: 0x0100_0000 | u32::from(index),
        alarm: None,
    }
}

fn registry() -> TagRegistry {
    TagRegistry::new(vec![
        tag("SPT", SPT, ValueKind::Float, Some((0.0, 100.0))),
        tag("MVT", MVT, ValueKind::Float, Some((0.0, 100.0))),
        tag("AMT", AMT, ValueKind::Int, None),
        tag("PVT", PVT, ValueKind::Float, Some((0.0, 100.0))),
        tag("SR1T", SR1T, ValueKind::Int, None),
        tag("SP1T", SP1T, ValueKind::Int, None),
        tag("SP1SRC", SP1_SRC, ValueKind::Int, None),
        tag("ODD", ODD, ValueKind::Other, None),
    ])
}

fn pref(name: &str, index: u16) -> PointRef {
    PointRef {
        reference: u32::from(index),
        tag: Some(name.into()),
        comment: None,
        attribute: 0,
        station: 0,
        point: index,
    }
}

fn pin(name: &str, index: usize, binding: PinBinding) -> PinInfo {
    PinInfo {
        name: name.into(),
        index,
        output: false,
        struct_pin: None,
        negated: false,
        binding,
    }
}

fn write(
    pin: &str,
    point: &PointRef,
    value: StepValue,
    delay: Option<u32>,
    via: Option<&str>,
) -> WriteStep {
    WriteStep {
        pin: pin.into(),
        point: point.clone(),
        attribute: PointAttribute::Value,
        value,
        delay_before: delay.map(ActionDelay),
        via: via.map(str::to_owned),
    }
}

fn operation(
    kind: OperationKind,
    label: &str,
    steps: Vec<WriteStep>,
    blocked: &[&str],
) -> Operation {
    Operation {
        kind,
        label: label.into(),
        origin: Origin::VendorFaceplate,
        steps,
        requires: Vec::new(),
        blocked_by: blocked.iter().map(|text| (*text).to_owned()).collect(),
        notes: Vec::new(),
    }
}

fn operand(name: &'static str, min: f64, max: f64) -> StepValue {
    StepValue::Operand {
        name,
        min: Some(min),
        max: Some(max),
    }
}

fn pid_target() -> FaceplateTarget {
    let sv = pref("SPT", SPT);
    let mv = pref("MVT", MVT);
    let am = pref("AMT", AMT);
    let mut manual = operation(
        OperationKind::SetManualOutput,
        "manual output",
        vec![write("MV", &mv, operand("MV", 0.0, 100.0), None, None)],
        &[],
    );
    manual.requires.push(Precondition::PinEquals {
        pin: "AM".into(),
        value: 1.0,
    });
    FaceplateTarget {
        kind: TargetKind::Pid1,
        program: "P1".into(),
        program_number: 1,
        block: 1,
        label: String::new(),
        function_block: None,
        primary_tag: Some("PVT".into()),
        pins: vec![
            pin("SV", 1, PinBinding::Point(sv.clone())),
            pin("PV", 2, PinBinding::Point(pref("PVT", PVT))),
            pin("MV", 5, PinBinding::Point(mv.clone())),
            pin("AM", 6, PinBinding::Point(am.clone())),
            pin(
                "KP",
                7,
                PinBinding::Wire {
                    source_block: 9,
                    source_output: 1,
                    origin: None,
                    via: None,
                },
            ),
            PinInfo {
                output: true,
                ..pin("Q", 0, PinBinding::Point(pref("PVT", PVT)))
            },
            pin("DE", 13, PinBinding::Constant { value: Some(2.5) }),
        ],
        faceplate: VendorFaceplate {
            supported: true,
            template_id: Some(168),
            bindable: true,
            issues: Vec::new(),
        },
        operations: vec![
            operation(
                OperationKind::SetSetpoint,
                "setpoint",
                vec![write("SV", &sv, operand("SV", 0.0, 90.0), None, None)],
                &[],
            ),
            manual,
            operation(
                OperationKind::AdjustManualOutput,
                "MV +1",
                vec![write(
                    "MV",
                    &mv,
                    StepValue::Relative { delta: 1.0 },
                    None,
                    None,
                )],
                &[],
            ),
            operation(
                OperationKind::AdjustManualOutput,
                "MV -1",
                vec![write(
                    "MV",
                    &mv,
                    StepValue::Relative { delta: -1.0 },
                    None,
                    None,
                )],
                &[],
            ),
            operation(
                OperationKind::SetAutoMode,
                "auto",
                vec![write("AM", &am, StepValue::Fixed(0.0), None, None)],
                &[],
            ),
            operation(
                OperationKind::SetKp,
                "kp",
                Vec::new(),
                &["KP is fed by another block"],
            ),
        ],
        unmapped: Vec::new(),
    }
}

fn pulse_steps(pin: &str, point: &PointRef, via: Option<&str>) -> Vec<WriteStep> {
    vec![
        write(pin, point, StepValue::Fixed(1.0), None, via),
        write(pin, point, StepValue::Fixed(0.0), Some(1), via),
    ]
}

fn motor_target() -> FaceplateTarget {
    let sr1 = pref("SR1T", SR1T);
    let src = pref("SP1SRC", SP1_SRC);
    FaceplateTarget {
        kind: TargetKind::MotorBlock,
        program: "P2".into(),
        program_number: 2,
        block: 5,
        label: String::new(),
        function_block: Some("MotorX".into()),
        primary_tag: Some("SR1T".into()),
        pins: vec![
            pin("SR1", 1, PinBinding::Point(sr1.clone())),
            pin(
                "SP1",
                2,
                PinBinding::Wire {
                    source_block: 7,
                    source_output: 1,
                    origin: Some(src.clone()),
                    via: Some("MOVE#7".into()),
                },
            ),
        ],
        faceplate: VendorFaceplate {
            supported: false,
            template_id: None,
            bindable: false,
            issues: Vec::new(),
        },
        operations: vec![
            operation(
                OperationKind::Start,
                "start",
                pulse_steps("SR1", &sr1, None),
                &[],
            ),
            operation(
                OperationKind::Stop,
                "stop",
                pulse_steps("SP1", &src, Some("MOVE#7")),
                &[],
            ),
        ],
        unmapped: Vec::new(),
    }
}

// ---------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------

struct Harness {
    engine: Arc<OpsEngine>,
    writer: Arc<FakeWriter>,
    audit: Arc<FakeAudit>,
    live: Arc<FakeLive>,
    bus: EventBus,
}

async fn harness_with(ttl: Duration, with_writer: bool) -> Harness {
    let pool = memory_pool().await;
    ops::migrate(&pool).await.unwrap();
    let writer = FakeWriter::new();
    let audit = FakeAudit::new();
    let live = Arc::new(FakeLive::default());
    let bus = event_bus();
    let writer_dyn: Option<Arc<dyn PointWriter>> = if with_writer {
        Some(writer.clone())
    } else {
        None
    };
    let engine = OpsEngine::new(EngineParts {
        pool,
        registry: Arc::new(registry()),
        live: live.clone(),
        bus: bus.clone(),
        audit: audit.clone(),
        writer: writer_dyn,
        inventory: FaceplateInventory {
            targets: vec![pid_target(), motor_target()],
            unclassified_instances: Vec::new(),
        },
        ttl,
    });
    Harness {
        engine,
        writer,
        audit,
        live,
        bus,
    }
}

async fn harness() -> Harness {
    harness_with(Duration::from_secs(60), true).await
}

const ALL: [Capability; 6] = [
    Capability::View,
    Capability::Setpoint,
    Capability::Drive,
    Capability::PointWrite,
    Capability::PointForce,
    Capability::PictureOperate,
];

fn user(name: &str, caps: &[Capability]) -> Principal {
    FixedPrincipal::session(name, caps).0
}

fn operator() -> Principal {
    user("alice", &ALL)
}

fn request(target: &str, operation: &str, value: Option<f64>) -> OpRequest {
    OpRequest {
        target: target.into(),
        operation: operation.into(),
        value,
        pulse_ms: None,
        origin: None,
    }
}

fn expect_err<T: std::fmt::Debug>(
    result: Result<T, ApiError>,
    status: StatusCode,
    code: &str,
) -> ApiError {
    let error = result.expect_err("expected an error");
    assert_eq!(error.status, status, "{error}");
    assert_eq!(error.code, code, "{error}");
    error
}

// ---------------------------------------------------------------------------------------
// Prepare / commit basics
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn prepare_validates_and_stores_without_writing() {
    let h = harness().await;
    let prepared = h
        .engine
        .prepare(&operator(), &request("S0_1_1", "set_setpoint", Some(50.0)))
        .await
        .unwrap();
    assert_eq!(prepared.confirm, ops::Confirm::Ack);
    assert_eq!(prepared.steps.len(), 1);
    assert!(prepared.summary.contains("SPT"), "{}", prepared.summary);
    assert!(prepared.expires_at > Utc::now());
    assert!(h.writer.calls().is_empty(), "prepare must not write");
    assert!(h.audit.entries().is_empty());
    assert_eq!(h.engine.pending_count(), 1);
}

#[tokio::test]
async fn commit_writes_once_and_audits_before_and_after() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(50.0)))
        .await
        .unwrap();
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(report.ok, "{report:?}");
    let calls = h.writer.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        (calls[0].kind, calls[0].id, calls[0].value),
        ("write", id(SPT), 50.0)
    );
    let entries = h.audit.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].action, "ops.commit");
    assert_eq!(entries[0].result, "started");
    assert_eq!(entries[1].action, "ops.result");
    assert_eq!(entries[1].result, "ok");
    assert_eq!(entries[0].user, "alice");
    // Exactly once.
    expect_err(
        h.engine.commit(&op, &prepared.op_id, None).await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    assert_eq!(h.writer.calls().len(), 1);
}

#[tokio::test]
async fn only_the_creator_can_commit() {
    let h = harness().await;
    let prepared = h
        .engine
        .prepare(&operator(), &request("S0_1_1", "set_setpoint", Some(10.0)))
        .await
        .unwrap();
    let other = user("mallory", &ALL);
    expect_err(
        h.engine.commit(&other, &prepared.op_id, None).await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    assert!(h.writer.calls().is_empty());
    // The creator still can.
    assert!(
        h.engine
            .commit(&operator(), &prepared.op_id, None)
            .await
            .unwrap()
            .ok
    );
}

#[tokio::test]
async fn expired_operations_cannot_be_committed() {
    let h = harness_with(Duration::from_millis(80), true).await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(10.0)))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    expect_err(
        h.engine.commit(&op, &prepared.op_id, None).await,
        StatusCode::GONE,
        "expired",
    );
    assert!(h.writer.calls().is_empty());
    assert_eq!(h.engine.pending_count(), 0);
    let recent = h.engine.recent(10).await.unwrap();
    assert_eq!(recent[0]["state"], "expired");
}

#[tokio::test]
async fn unknown_or_malformed_op_ids_are_not_found() {
    let h = harness().await;
    expect_err(
        h.engine.commit(&operator(), "not-a-uuid", None).await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    expect_err(
        h.engine
            .commit(&operator(), "00000000-0000-4000-8000-000000000000", None)
            .await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
}

#[tokio::test]
async fn two_simultaneous_commits_write_once() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(10.0)))
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        h.engine.commit(&op, &prepared.op_id, None),
        h.engine.commit(&op, &prepared.op_id, None)
    );
    assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1, "{a:?} {b:?}");
    assert_eq!(h.writer.calls().len(), 1);
}

// ---------------------------------------------------------------------------------------
// Safety gates
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn no_writer_means_writes_disabled_and_nothing_is_sent() {
    let h = harness_with(Duration::from_secs(60), false).await;
    expect_err(
        h.engine
            .prepare(&operator(), &request("S0_1_1", "set_setpoint", Some(10.0)))
            .await,
        StatusCode::SERVICE_UNAVAILABLE,
        "writes_disabled",
    );
    assert!(h.writer.calls().is_empty());
    assert_eq!(h.engine.pending_count(), 0);
    let detail = h.engine.detail("S0_1_1").unwrap();
    assert_eq!(detail["writes_enabled"], false);
    assert!(detail["operations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|op| op["writable_now"] == false));
}

#[tokio::test]
async fn disabled_writer_is_refused_at_prepare_and_at_commit() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(10.0)))
        .await
        .unwrap();
    h.writer.enabled.store(false, Ordering::SeqCst);
    expect_err(
        h.engine.commit(&op, &prepared.op_id, None).await,
        StatusCode::SERVICE_UNAVAILABLE,
        "writes_disabled",
    );
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "set_setpoint", Some(10.0)))
            .await,
        StatusCode::SERVICE_UNAVAILABLE,
        "writes_disabled",
    );
    assert!(h.writer.calls().is_empty());
    // Re-enabled: the still-pending op can be committed.
    h.writer.enabled.store(true, Ordering::SeqCst);
    assert!(
        h.engine
            .commit(&op, &prepared.op_id, None)
            .await
            .unwrap()
            .ok
    );
}

#[tokio::test]
async fn failing_audit_blocks_the_write_and_keeps_the_op_pending() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(10.0)))
        .await
        .unwrap();
    h.audit.down.store(true, Ordering::SeqCst);
    expect_err(
        h.engine.commit(&op, &prepared.op_id, None).await,
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
    );
    assert!(h.writer.calls().is_empty(), "no audit, no write");
    assert_eq!(h.engine.pending_count(), 1);
    h.audit.down.store(false, Ordering::SeqCst);
    assert!(
        h.engine
            .commit(&op, &prepared.op_id, None)
            .await
            .unwrap()
            .ok
    );
    assert_eq!(h.writer.calls().len(), 1);
}

#[tokio::test]
async fn writes_need_a_session_and_the_right_capability() {
    let h = harness().await;
    let anonymous = Principal {
        user: "viewer".into(),
        user_id: None,
        roles: vec![],
        capabilities: ALL.iter().copied().collect(),
        source: PrincipalSource::ReadToken,
    };
    expect_err(
        h.engine
            .prepare(&anonymous, &request("S0_1_1", "set_setpoint", Some(1.0)))
            .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    );
    let setpoint_only = user("sp", &[Capability::View, Capability::Setpoint]);
    let drive_only = user("dr", &[Capability::View, Capability::Drive]);
    let writer_only = user("pw", &[Capability::View, Capability::PointWrite]);
    // PID needs setpoint, drive commands need drive, point writes need point.write.
    expect_err(
        h.engine
            .prepare(&drive_only, &request("S0_1_1", "set_setpoint", Some(1.0)))
            .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    expect_err(
        h.engine
            .prepare(&setpoint_only, &request("S0_2_5", "start", None))
            .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    expect_err(
        h.engine
            .prepare(&setpoint_only, &request("SPT", "write", Some(1.0)))
            .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    expect_err(
        h.engine
            .prepare_force(&writer_only, "SPT", 1.0, 5, None)
            .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    h.engine
        .prepare(
            &setpoint_only,
            &request("S0_1_1", "set_setpoint", Some(1.0)),
        )
        .await
        .unwrap();
    h.engine
        .prepare(&drive_only, &request("S0_2_5", "start", None))
        .await
        .unwrap();
    assert!(h.writer.calls().is_empty());
}

#[tokio::test]
async fn capability_is_rechecked_at_commit() {
    let h = harness().await;
    let full = user("alice", &ALL);
    let prepared = h
        .engine
        .prepare(&full, &request("S0_1_1", "set_setpoint", Some(1.0)))
        .await
        .unwrap();
    // Same user, capability revoked in the meantime.
    let demoted = user("alice", &[Capability::View]);
    expect_err(
        h.engine.commit(&demoted, &prepared.op_id, None).await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
    assert!(h.writer.calls().is_empty());
}

// ---------------------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn values_are_checked_against_operand_and_tag_range() {
    let h = harness().await;
    let op = operator();
    // Operand maximum 90 (tighter than the tag range 100).
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "set_setpoint", Some(95.0)))
            .await,
        StatusCode::BAD_REQUEST,
        "out_of_range",
    );
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "set_setpoint", Some(-1.0)))
            .await,
        StatusCode::BAD_REQUEST,
        "out_of_range",
    );
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "set_setpoint", Some(f64::NAN)))
            .await,
        StatusCode::BAD_REQUEST,
        "out_of_range",
    );
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "set_setpoint", None))
            .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    // A value on an operation that takes none.
    expect_err(
        h.engine
            .prepare(&op, &request("S0_2_5", "start", Some(1.0)))
            .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    h.engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(90.0)))
        .await
        .unwrap();
    assert!(h.writer.calls().is_empty());
}

#[tokio::test]
async fn unknown_targets_operations_and_blocked_operations() {
    let h = harness().await;
    let op = operator();
    expect_err(
        h.engine
            .prepare(&op, &request("S0_9_9", "set_setpoint", Some(1.0)))
            .await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "levitate", None))
            .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    // A valid kind the target does not have.
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "start", None))
            .await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    // KP is fed by another block: blocked, with the reason.
    let error = expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "set_kp", Some(1.0)))
            .await,
        StatusCode::CONFLICT,
        "operation_unavailable",
    );
    assert!(error.message.contains("KP is fed"), "{}", error.message);
    // Two operations share a kind: the bare name is ambiguous, the id is not.
    expect_err(
        h.engine
            .prepare(&op, &request("S0_1_1", "adjust_manual_output", None))
            .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    h.engine
        .prepare(&op, &request("S0_1_1", "adjust_manual_output:+1", None))
        .await
        .unwrap();
    // Faceplate key lookup is case-insensitive.
    h.engine
        .prepare(&op, &request("s0_1_1", "set_auto_mode", None))
        .await
        .unwrap();
}

#[tokio::test]
async fn negated_pins_are_not_offered() {
    let mut target = pid_target();
    target
        .pins
        .iter_mut()
        .find(|pin| pin.name == "AM")
        .unwrap()
        .negated = true;
    let h = harness().await;
    // Build a second harness engine with the negated target.
    let pool = memory_pool().await;
    ops::migrate(&pool).await.unwrap();
    let engine = OpsEngine::new(EngineParts {
        pool,
        registry: Arc::new(registry()),
        live: h.live.clone(),
        bus: h.bus.clone(),
        audit: h.audit.clone(),
        writer: Some(h.writer.clone()),
        inventory: FaceplateInventory {
            targets: vec![target],
            unclassified_instances: Vec::new(),
        },
        ttl: Duration::from_secs(60),
    });
    let error = expect_err(
        engine
            .prepare(&operator(), &request("S0_1_1", "set_auto_mode", None))
            .await,
        StatusCode::CONFLICT,
        "operation_unavailable",
    );
    assert!(error.message.contains("negated"), "{}", error.message);
}

// ---------------------------------------------------------------------------------------
// Pulses
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn pulse_writes_one_waits_then_writes_zero() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_2_5", "start", None))
        .await
        .unwrap();
    assert_eq!(
        prepared.steps[1].delay_ms, 50,
        "ActionDelay units are 50 ms"
    );
    assert!(prepared.steps[1].pulse_reset);
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(report.ok && !report.pulse_reset_failed, "{report:?}");
    let calls = h.writer.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].id, calls[0].value), (id(SR1T), 1.0));
    assert_eq!((calls[1].id, calls[1].value), (id(SR1T), 0.0));
    assert!(calls[1].at - calls[0].at >= Duration::from_millis(45));
}

#[tokio::test]
async fn pulse_goes_to_the_point_in_front_of_a_move() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_2_5", "stop", None))
        .await
        .unwrap();
    assert_eq!(prepared.steps[0].via.as_deref(), Some("MOVE#7"));
    h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(h.writer.calls().iter().all(|call| call.id == id(SP1_SRC)));
}

#[tokio::test]
async fn pulse_ms_can_override_the_delay_within_bounds() {
    let h = harness().await;
    let op = operator();
    let mut req = request("S0_2_5", "start", None);
    req.pulse_ms = Some(120);
    let prepared = h.engine.prepare(&op, &req).await.unwrap();
    assert_eq!(prepared.steps[1].delay_ms, 120);
    req.pulse_ms = Some(6000);
    expect_err(
        h.engine.prepare(&op, &req).await,
        StatusCode::BAD_REQUEST,
        "out_of_range",
    );
    req.pulse_ms = Some(10);
    expect_err(
        h.engine.prepare(&op, &req).await,
        StatusCode::BAD_REQUEST,
        "out_of_range",
    );
    // Not a pulse operation.
    let mut other = request("S0_1_1", "set_auto_mode", None);
    other.pulse_ms = Some(100);
    expect_err(
        h.engine.prepare(&op, &other).await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
}

#[tokio::test]
async fn failed_pulse_reset_is_reported_prominently() {
    let h = harness().await;
    let mut events = h.bus.subscribe();
    h.writer.refuse.lock().unwrap().insert(1); // second call = the 0
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_2_5", "start", None))
        .await
        .unwrap();
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(!report.ok);
    assert!(report.pulse_reset_failed);
    assert!(report
        .error
        .as_deref()
        .unwrap()
        .contains("PULSE RESET FAILED"));
    assert_eq!(report.steps[0].state, "ok");
    assert_eq!(report.steps[1].state, "failed");

    let entries = h.audit.entries();
    let actions: Vec<&str> = entries.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(
        actions,
        ["ops.commit", "ops.pulse_reset_failed", "ops.result"]
    );
    assert!(entries[1].result.contains("FAILED"));
    assert!(
        entries[2].result.contains("PULSE RESET FAILED"),
        "{}",
        entries[2].result
    );

    let mut saw_critical = false;
    while let Ok(event) = events.try_recv() {
        if let HmiEvent::Operation { payload } = event {
            if payload["event"] == "pulse_reset_failed" {
                assert_eq!(payload["level"], "critical");
                saw_critical = true;
            }
        }
    }
    assert!(saw_critical, "a pulse_reset_failed event must be published");
    let recent = h.engine.recent(5).await.unwrap();
    assert_eq!(recent[0]["state"], "failed");
    assert_eq!(recent[0]["result"]["pulse_reset_failed"], true);
}

#[tokio::test]
async fn a_failing_step_stops_the_sequence() {
    let h = harness().await;
    h.writer.error.lock().unwrap().insert(0); // the 1 itself fails with a link error
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_2_5", "start", None))
        .await
        .unwrap();
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(!report.ok);
    assert!(!report.pulse_reset_failed, "the 1 never went out");
    assert_eq!(report.steps[0].state, "failed");
    assert_eq!(report.steps[1].state, "skipped");
    assert_eq!(
        h.writer.calls().len(),
        1,
        "the 0 must not be sent after a failed 1"
    );
}

#[tokio::test]
async fn one_operation_per_target_at_a_time() {
    let h = harness().await;
    let op = operator();
    let first = h
        .engine
        .prepare(&op, &request("S0_2_5", "start", None))
        .await
        .unwrap();
    let second = h
        .engine
        .prepare(&op, &request("S0_2_5", "stop", None))
        .await
        .unwrap();
    let engine = h.engine.clone();
    let runner = {
        let (op, id) = (op.clone(), first.op_id.clone());
        tokio::spawn(async move { engine.commit(&op, &id, None).await })
    };
    tokio::time::sleep(Duration::from_millis(15)).await; // inside the pulse delay
    expect_err(
        h.engine
            .prepare(&op, &request("S0_2_5", "start", None))
            .await,
        StatusCode::CONFLICT,
        "conflict",
    );
    // Same record point through a different target kind: also busy.
    expect_err(
        h.engine
            .prepare(&op, &request("SR1T", "write", Some(1.0)))
            .await,
        StatusCode::CONFLICT,
        "conflict",
    );
    // The second prepared op on the same target cannot start either.
    expect_err(
        h.engine.commit(&op, &second.op_id, None).await,
        StatusCode::CONFLICT,
        "conflict",
    );
    assert!(runner.await.unwrap().unwrap().ok);
    // Free again.
    assert!(h.engine.commit(&op, &second.op_id, None).await.unwrap().ok);
}

#[tokio::test]
async fn a_dropped_commit_future_does_not_abandon_a_pulse() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_2_5", "start", None))
        .await
        .unwrap();
    let engine = h.engine.clone();
    let id = prepared.op_id.clone();
    let caller = {
        let op = op.clone();
        tokio::spawn(async move { engine.commit(&op, &id, None).await })
    };
    tokio::time::sleep(Duration::from_millis(15)).await;
    caller.abort(); // the client went away mid-pulse
    tokio::time::sleep(Duration::from_millis(150)).await;
    let calls = h.writer.calls();
    assert_eq!(calls.len(), 2, "the 0 must still be sent: {calls:?}");
    assert_eq!(calls[1].value, 0.0);
}

// ---------------------------------------------------------------------------------------
// Relative steps
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn relative_steps_use_the_live_value() {
    let h = harness().await;
    let op = operator();
    h.live.set(id(MVT), 40.0, false);
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "adjust_manual_output:+1", None))
        .await
        .unwrap();
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(report.ok);
    assert_eq!(h.writer.calls()[0].value, 41.0);
    assert_eq!(report.steps[0].value, Some(41.0));
}

#[tokio::test]
async fn relative_steps_fail_without_a_fresh_live_value() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "adjust_manual_output:-1", None))
        .await
        .unwrap();
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(!report.ok);
    assert!(h.writer.calls().is_empty(), "no live value, no write");

    h.live.set(id(MVT), 40.0, true);
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "adjust_manual_output:-1", None))
        .await
        .unwrap();
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(!report.ok, "stale value");
    assert!(h.writer.calls().is_empty());

    // Result outside the point's range.
    h.live.set(id(MVT), 0.0, false);
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "adjust_manual_output:-1", None))
        .await
        .unwrap();
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(!report.ok);
    assert!(h.writer.calls().is_empty());
}

// ---------------------------------------------------------------------------------------
// Single-point writes and force
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn point_writes_need_the_value_again() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("spt", "write", Some(55.5)))
        .await
        .unwrap();
    assert_eq!(prepared.confirm, ops::Confirm::Reenter);
    // Missing and wrong re-entries are refused and write nothing.
    expect_err(
        h.engine.commit(&op, &prepared.op_id, None).await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    expect_err(
        h.engine.commit(&op, &prepared.op_id, Some(55.0)).await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert!(h.writer.calls().is_empty());
    let report = h
        .engine
        .commit(&op, &prepared.op_id, Some(55.5))
        .await
        .unwrap();
    assert!(report.ok);
    assert_eq!(h.writer.calls()[0].value, 55.5);
}

#[tokio::test]
async fn repeated_wrong_reentry_cancels_the_operation() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("SPT", "write", Some(5.0)))
        .await
        .unwrap();
    for _ in 0..3 {
        expect_err(
            h.engine.commit(&op, &prepared.op_id, Some(6.0)).await,
            StatusCode::BAD_REQUEST,
            "bad_request",
        );
    }
    expect_err(
        h.engine.commit(&op, &prepared.op_id, Some(5.0)).await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    assert!(h.writer.calls().is_empty());
    assert_eq!(h.engine.recent(1).await.unwrap()[0]["state"], "cancelled");
}

#[tokio::test]
async fn point_write_validation() {
    let h = harness().await;
    let op = operator();
    for (tag, value) in [
        ("SPT", 100.5), // above range
        ("SPT", -0.1),  // below range
        ("AMT", 0.5),   // int point, not an integer
        ("ODD", 1.0),   // unknown value type
        ("SPT", f64::INFINITY),
    ] {
        expect_err(
            h.engine
                .prepare(&op, &request(tag, "write", Some(value)))
                .await,
            StatusCode::BAD_REQUEST,
            "out_of_range",
        );
    }
    expect_err(
        h.engine
            .prepare(&op, &request("NOPE", "write", Some(1.0)))
            .await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
    expect_err(
        h.engine.prepare(&op, &request("SPT", "write", None)).await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    // Integer point with an integer value is fine; so is a pin symbol as the target.
    h.engine
        .prepare(&op, &request("AMT", "write", Some(1.0)))
        .await
        .unwrap();
    let by_pin = h
        .engine
        .prepare(&op, &request("S0_1_1.SV", "write", Some(1.0)))
        .await
        .unwrap();
    assert_eq!(by_pin.target, "SPT");
}

#[tokio::test]
async fn point_pulse_is_a_point_write() {
    let h = harness().await;
    let op = operator();
    let mut req = request("AMT", "pulse", None);
    req.pulse_ms = Some(60);
    let prepared = h.engine.prepare(&op, &req).await.unwrap();
    assert_eq!(prepared.capability, Capability::PointWrite);
    let report = h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    assert!(report.ok);
    let values: Vec<f32> = h.writer.calls().iter().map(|call| call.value).collect();
    assert_eq!(values, [1.0, 0.0]);
    // The viewer-with-setpoint user may not pulse a raw point.
    expect_err(
        h.engine
            .prepare(&user("sp", &[Capability::View, Capability::Setpoint]), &req)
            .await,
        StatusCode::FORBIDDEN,
        "forbidden",
    );
}

#[tokio::test]
async fn force_and_release_are_two_step_and_need_point_force() {
    let h = harness().await;
    let op = operator();
    let prepared = h
        .engine
        .prepare_force(&op, "SPT", 12.0, 30, Some("test".into()))
        .await
        .unwrap();
    assert_eq!(prepared.capability, Capability::PointForce);
    assert_eq!(prepared.confirm, ops::Confirm::Reenter);
    assert!(h.writer.calls().is_empty());
    expect_err(
        h.engine.commit(&op, &prepared.op_id, None).await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
    assert!(
        h.engine
            .commit(&op, &prepared.op_id, Some(12.0))
            .await
            .unwrap()
            .ok
    );
    let calls = h.writer.calls();
    assert_eq!(
        (calls[0].kind, calls[0].value, calls[0].seconds),
        ("force", 12.0, 30)
    );

    let released = h.engine.prepare_release(&op, "SPT", None).await.unwrap();
    assert_eq!(released.confirm, ops::Confirm::Ack);
    assert!(
        h.engine
            .commit(&op, &released.op_id, None)
            .await
            .unwrap()
            .ok
    );
    assert_eq!(h.writer.calls()[1].kind, "release");

    expect_err(
        h.engine.prepare_force(&op, "SPT", 12.0, 0, None).await,
        StatusCode::BAD_REQUEST,
        "out_of_range",
    );
    expect_err(
        h.engine.prepare_force(&op, "SPT", 500.0, 10, None).await,
        StatusCode::BAD_REQUEST,
        "out_of_range",
    );
    // prepare() itself refuses the force/release names.
    expect_err(
        h.engine
            .prepare(&op, &request("SPT", "force", Some(1.0)))
            .await,
        StatusCode::BAD_REQUEST,
        "bad_request",
    );
}

// ---------------------------------------------------------------------------------------
// Symbols, inventory views, history
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn resolve_pin_gives_the_delivery_point() {
    let h = harness().await;
    let engine = &h.engine;
    assert_eq!(engine.resolve_pin("S0_1_1.SV"), Some(id(SPT)));
    assert_eq!(engine.resolve_pin("s0_1_1.sv"), Some(id(SPT)));
    // Fed by a MOVE: the point in front of it.
    assert_eq!(engine.resolve_pin("S0_2_5.SP1"), Some(id(SP1_SRC)));
    assert_eq!(engine.resolve_pin("S0_2_5.SR1"), Some(id(SR1T)));
    // Outputs, unknown pins, wires without an origin, unknown blocks, garbage.
    assert_eq!(engine.resolve_pin("S0_1_1.Q"), None);
    assert_eq!(engine.resolve_pin("S0_1_1.KP"), None);
    assert_eq!(engine.resolve_pin("S0_1_1.NOPE"), None);
    assert_eq!(engine.resolve_pin("S0_9_9.SV"), None);
    assert_eq!(engine.resolve_pin("S0_1_1"), None);
    assert_eq!(engine.resolve_pin(""), None);
}

#[tokio::test]
async fn read_resolution_includes_bound_outputs_but_write_resolution_never_does() {
    let h = harness().await;
    let engine = &h.engine;
    // An output pin bound to a record point is readable (picture display) …
    assert_eq!(engine.resolve_pin_for_read("S0_1_1.Q"), Some(id(PVT)));
    // … but never a write target.
    assert_eq!(engine.resolve_pin("S0_1_1.Q"), None);
    // Inputs read like they are written; a MOVE-fed input reads the point in front of it.
    assert_eq!(engine.resolve_pin_for_read("S0_1_1.SV"), Some(id(SPT)));
    assert_eq!(engine.resolve_pin_for_read("S0_2_5.SP1"), Some(id(SP1_SRC)));
    assert_eq!(engine.resolve_pin_for_read("S0_1_1.NOPE"), None);
    // The CLI spellings work as kind filters.
    assert_eq!(engine.list(Some("pid"), None, 100).len(), 1);
    // A constant pin shows its constant; it is neither readable as a point nor writable.
    assert_eq!(engine.pin_constant("S0_1_1.DE"), Some(2.5));
    assert_eq!(engine.resolve_pin_for_read("S0_1_1.DE"), None);
    assert_eq!(engine.resolve_pin("S0_1_1.DE"), None);
    assert_eq!(engine.pin_constant("S0_1_1.KP"), None);
}

#[tokio::test]
async fn faceplate_list_and_detail() {
    let h = harness().await;
    h.live.set(id(SPT), 33.0, false);
    h.live.set(id(AMT), 1.0, false);
    let all = h.engine.list(None, None, 100);
    assert_eq!(all.len(), 2);
    let pids = h.engine.list(Some("pid1"), None, 100);
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0]["key"], "S0_1_1");
    assert_eq!(h.engine.list(None, Some("sr1t"), 100).len(), 1);
    assert_eq!(h.engine.list(None, Some("motorx"), 100).len(), 1);
    assert_eq!(h.engine.list(None, Some("zzz"), 100).len(), 0);
    assert_eq!(h.engine.list(None, None, 1).len(), 1);
    assert!(h.engine.detail("S0_7_7").is_none());

    let detail = h.engine.detail("S0_1_1").unwrap();
    let pins = detail["pins"].as_array().unwrap();
    let sv = pins.iter().find(|pin| pin["name"] == "SV").unwrap();
    assert_eq!(sv["tag"], "SPT");
    assert_eq!(sv["live"]["value"], 33.0);
    assert_eq!(sv["writable"], true);
    let kp = pins.iter().find(|pin| pin["name"] == "KP").unwrap();
    assert_eq!(kp["writable"], false);
    let q = pins.iter().find(|pin| pin["name"] == "Q").unwrap();
    assert_eq!(q["writable"], false);

    let ops_json = detail["operations"].as_array().unwrap();
    let setpoint = ops_json
        .iter()
        .find(|op| op["id"] == "set_setpoint")
        .unwrap();
    assert_eq!(setpoint["available"], true);
    assert_eq!(setpoint["writable_now"], true);
    assert_eq!(setpoint["capability"], "setpoint");
    assert_eq!(setpoint["operand"]["max"], 90.0);
    let kp_op = ops_json.iter().find(|op| op["id"] == "set_kp").unwrap();
    assert_eq!(kp_op["available"], false);
    assert!(kp_op["blocked_by"][0].as_str().unwrap().contains("KP"));
    let manual = ops_json
        .iter()
        .find(|op| op["id"] == "set_manual_output")
        .unwrap();
    assert_eq!(manual["requires"][0]["current"], 1.0);
    assert_eq!(manual["requires"][0]["met"], true);
    assert!(ops_json
        .iter()
        .any(|op| op["id"] == "adjust_manual_output:+1"));
    assert!(ops_json
        .iter()
        .any(|op| op["id"] == "adjust_manual_output:-1"));
    // The motor's capability is drive.
    let motor = h.engine.detail("S0_2_5").unwrap();
    let start = motor["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["id"] == "start")
        .unwrap();
    assert_eq!(start["capability"], "drive");
    assert_eq!(start["steps"][1]["delay_ms"], 50);
    assert_eq!(start["steps"][1]["value"]["fixed"], 0.0);
}

#[tokio::test]
async fn recent_lists_newest_first_with_states_and_results() {
    let h = harness().await;
    let op = operator();
    let first = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(10.0)))
        .await
        .unwrap();
    h.engine.commit(&op, &first.op_id, None).await.unwrap();
    let second = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(20.0)))
        .await
        .unwrap();
    let recent = h.engine.recent(10).await.unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0]["id"], second.op_id.as_str());
    assert_eq!(recent[0]["state"], "prepared");
    assert_eq!(recent[1]["state"], "done");
    assert_eq!(recent[1]["user"], "alice");
    assert_eq!(recent[1]["value"], 10.0);
    assert_eq!(recent[1]["result"]["ok"], true);
    assert_eq!(recent[1]["steps"][0]["tag"], "SPT");
    assert_eq!(h.engine.recent(1).await.unwrap().len(), 1);
}

#[tokio::test]
async fn events_are_published_for_prepare_commit_and_steps() {
    let h = harness().await;
    let mut events = h.bus.subscribe();
    let op = operator();
    let prepared = h
        .engine
        .prepare(&op, &request("S0_1_1", "set_setpoint", Some(10.0)))
        .await
        .unwrap();
    h.engine.commit(&op, &prepared.op_id, None).await.unwrap();
    let mut kinds = Vec::new();
    while let Ok(HmiEvent::Operation { payload }) = events.try_recv() {
        kinds.push(payload["event"].as_str().unwrap().to_owned());
    }
    assert_eq!(kinds, ["prepared", "committed", "step", "finished"]);
}

// ---------------------------------------------------------------------------------------
// Real local project (never committed, never writes)
// ---------------------------------------------------------------------------------------

#[test]
#[ignore = "needs SNET_HMI_TEST_PROJECT (a local engineering project directory)"]
fn local_project_inventory_loads() {
    let Ok(path) = std::env::var("SNET_HMI_TEST_PROJECT") else {
        eprintln!("skipping: SNET_HMI_TEST_PROJECT is not set");
        return;
    };
    let catalog = snet_protocol::parse_project_directory(std::path::Path::new(&path), None)
        .expect("point table");
    let registry = TagRegistry::new(
        catalog
            .points
            .iter()
            .map(|point| Tag {
                id: TagId {
                    station: 0,
                    index: point.packed_index,
                },
                name: point.tag.clone(),
                comment: point.comment.clone(),
                unit: None,
                kind: ValueKind::Float,
                range: None,
                io: None,
                group: None,
                info_id: 0,
                alarm: None,
            })
            .collect(),
    );
    let config = snet_hmi::HmiConfig {
        project: Some(path.into()),
        ..Default::default()
    };
    let inventory = ops::load_project_inventory(&config, &registry).expect("inventory");
    println!("faceplate targets: {}", inventory.targets.len());
}
