//! 写值执行器：独占 UDP 46601，串行处理写请求，并落审计日志。
//!
//! 设计要点：
//!
//! * 一个专用 OS 线程持有 [`crate::session::SfWriter`]，因为 SF 是阻塞式
//!   UDP + 固定回执端口，放进 async runtime 只会把 reactor 堵住；
//! * 请求通过 `mpsc` 串行化，两次写之间强制最小间隔，避免连点造成抖动；
//! * 每次写都写一行 JSONL 审计，无论成功失败。

use crate::session::SfWriter;
use serde::{Deserialize, Serialize};
use snet_protocol::SfReply;
use std::io::Write as _;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// 一个允许写入的点。`max - min` 对应 4–20 mA 的满量程。
#[derive(Clone, Debug, Deserialize)]
pub struct AllowedPoint {
    /// 点的 packed_index。应与目标工程核对，不能直接填 InfoID。
    pub index: u16,
    pub tag: String,
    #[serde(default)]
    pub min: f32,
    #[serde(default = "default_max")]
    pub max: f32,
    #[serde(default)]
    pub unit: String,
}

/// 解析 `index:位号[:下限:上限]` 形式的白名单项。
pub fn parse_allow(entries: &[String]) -> Result<Vec<AllowedPoint>, String> {
    let mut points = Vec::new();
    for entry in entries {
        let parts: Vec<&str> = entry.split(":").collect();
        if parts.len() < 2 {
            return Err(format!("需要 index:位号[:下限:上限]，收到 {entry}"));
        }
        let index: u16 = parts[0]
            .parse()
            .map_err(|_| format!("index 不是数字：{entry}"))?;
        if index > snet_protocol::MAX_WRITE_INDEX {
            return Err(format!(
                "index {index} 超过协议上限 0x{:04X}（要填 packed_index）",
                snet_protocol::MAX_WRITE_INDEX
            ));
        }
        let min = parts.get(2).and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let max = parts.get(3).and_then(|v| v.parse().ok()).unwrap_or(100.0);
        points.push(AllowedPoint {
            index,
            tag: parts[1].to_string(),
            min,
            max,
            unit: String::new(),
        });
    }
    Ok(points)
}

fn default_max() -> f32 {
    100.0
}

/// 写能力的显式目标：控制器、工程 ID、本机源地址，三样都给齐才算数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteTarget {
    pub controller: Ipv4Addr,
    pub project_id: u64,
    pub src_ip: Ipv4Addr,
}

/// 写能力的门：带了 `--enable-write` 且目标三项齐全才返回 [`WriteTarget`]；
/// 否则返回缺什么（调用方据此退回只读，并把原因打到日志里）。
///
/// `snet web --enable-write` 与 `snet-write` 共用这一个判断，两边不会各自漂移。
pub fn write_gate(
    enable_write: bool,
    controller: Option<Ipv4Addr>,
    project_id: Option<u64>,
    src_ip: Option<Ipv4Addr>,
) -> Result<WriteTarget, &'static str> {
    if !enable_write {
        return Err("未带 --enable-write");
    }
    let controller = controller.ok_or("缺少 --controller")?;
    let project_id = project_id.ok_or("缺少 --project-id")?;
    let src_ip = src_ip.ok_or("缺少 --src-ip")?;
    Ok(WriteTarget {
        controller,
        project_id,
        src_ip,
    })
}

/// 规整写令牌：未设置或全是空白都视为没有令牌。
pub fn write_token(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

impl AllowedPoint {
    /// 工程值 → 期望的 4–20 mA 电流。
    pub fn milli_amps(&self, value: f32) -> f32 {
        let span = self.max - self.min;
        if span.abs() < f32::EPSILON {
            return 4.0;
        }
        4.0 + (value - self.min) / span * 16.0
    }

    pub fn contains(&self, value: f32) -> bool {
        let (low, high) = if self.min <= self.max {
            (self.min, self.max)
        } else {
            (self.max, self.min)
        };
        (low..=high).contains(&value)
    }
}

/// 启动时确定的写能力参数。
#[derive(Clone, Debug)]
pub struct WriterOptions {
    /// 本机源地址，必须落在控制器认可的网段（现场为 `192.0.2.0/24`）。
    pub src_ip: Ipv4Addr,
    /// 主控制器地址。
    pub controller: Ipv4Addr,
    pub project_id: u64,
    pub allow: Vec<AllowedPoint>,
    pub audit_path: PathBuf,
    /// 两次写之间的最小间隔。
    pub min_interval: Duration,
    pub reply_timeout: Duration,
}

#[derive(Debug)]
pub enum WriteError {
    /// 写能力没开启或参数不全。
    Disabled(String),
    /// 点不在白名单。
    NotAllowed(u16),
    /// 值超出该点量程。
    OutOfRange { index: u16, value: f32 },
    /// 控制器拒绝 / 超时 / 链路故障。
    Link(String),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled(text) => write!(f, "写能力未开启：{text}"),
            Self::NotAllowed(index) => write!(f, "点 {index} 不在可写白名单内"),
            Self::OutOfRange { index, value } => {
                write!(f, "点 {index} 的值 {value} 超出白名单量程")
            }
            Self::Link(text) => write!(f, "控制器链路错误：{text}"),
        }
    }
}

/// 一行审计记录（JSONL）。
#[derive(Clone, Debug, Serialize)]
pub struct AuditLine {
    pub at: String,
    pub controller: String,
    pub source_ip: String,
    pub index: u16,
    pub tag: String,
    pub value: f32,
    pub requested_milli_amps: f32,
    pub result: String,
    pub status: Option<u8>,
    pub reply_seq: Option<u32>,
    pub conn_id: Option<u16>,
    pub elapsed_ms: u128,
}

struct WriteRequest {
    index: u16,
    value: f32,
    /// >0 表示"保持"这么多秒（期间持续压写），0 表示只写一次。
    hold_seconds: u32,
    release: bool,
    reply: oneshot::Sender<Result<SfReply, WriteError>>,
}

/// 正在保持的点：控制程序每个扫描周期会覆盖，所以必须持续压写。
struct Hold {
    index: u16,
    value: f32,
    until: Instant,
    next_at: Instant,
}

/// 保持时的压写周期：必须显著快于控制器扫描周期（实测 100 ms 稳定有效）。
const HOLD_INTERVAL: Duration = Duration::from_millis(120);

/// 句柄：克隆后可以并发调用，实际写入由内部单线程串行完成。
#[derive(Clone)]
pub struct WriteService {
    sender: mpsc::Sender<WriteRequest>,
    allow: std::sync::Arc<Vec<AllowedPoint>>,
    enabled: bool,
}

impl WriteService {
    /// 启动写线程。`enabled == false` 时服务仍然存在，但每次写都返回
    /// [`WriteError::Disabled`]，便于前端明确显示"只读模式"。
    pub fn start(options: WriterOptions, enabled: bool) -> anyhow::Result<Self> {
        let allow = std::sync::Arc::new(options.allow.clone());
        let (sender, receiver) = mpsc::channel::<WriteRequest>();
        let thread_options = options.clone();
        std::thread::Builder::new()
            .name("snet-sf-writer".into())
            .spawn(move || writer_loop(thread_options, receiver, enabled))?;
        Ok(Self {
            sender,
            allow,
            enabled,
        })
    }

    pub fn allowlist(&self) -> &[AllowedPoint] {
        &self.allow
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn find(&self, index: u16) -> Option<&AllowedPoint> {
        self.allow.iter().find(|point| point.index == index)
    }

    /// 写一个点的工程值（只写一次）。会先做白名单与量程校验。
    pub async fn write_value(&self, index: u16, value: f32) -> Result<SfReply, WriteError> {
        self.dispatch(index, value, 0, false).await
    }

    /// **保持**：在 `seconds` 秒内持续压写该值。
    ///
    /// 现场实测：控制器每个扫描周期都会用控制程序的输出覆盖写入值，
    /// 单次写只生效几十毫秒。以 120 ms 周期持续压写即可稳定保持
    /// （实测 ch14 从 4 mA 稳定到 20.00 mA）。
    pub async fn hold(&self, index: u16, value: f32, seconds: u32) -> Result<SfReply, WriteError> {
        if seconds == 0 {
            return Err(WriteError::Disabled("保持时长必须大于 0 秒".into()));
        }
        self.dispatch(index, value, seconds, false).await
    }

    /// 取消保持：之后控制程序重新接管该点。
    pub async fn release(&self, index: u16) -> Result<(), WriteError> {
        let (reply_sender, reply_receiver) = oneshot::channel();
        self.sender
            .send(WriteRequest {
                index,
                value: 0.0,
                hold_seconds: 0,
                release: true,
                reply: reply_sender,
            })
            .map_err(|_| WriteError::Link("写线程已退出".into()))?;
        reply_receiver
            .await
            .map_err(|_| WriteError::Link("写线程没有返回结果".into()))?
            .map(|_| ())
    }

    async fn dispatch(
        &self,
        index: u16,
        value: f32,
        hold_seconds: u32,
        release: bool,
    ) -> Result<SfReply, WriteError> {
        if !self.enabled {
            return Err(WriteError::Disabled(
                "进程未带 --enable-write，或缺少 --controller/--project-id".into(),
            ));
        }
        let Some(point) = self.find(index) else {
            return Err(WriteError::NotAllowed(index));
        };
        if !point.contains(value) {
            return Err(WriteError::OutOfRange { index, value });
        }
        let (reply_sender, reply_receiver) = oneshot::channel();
        self.sender
            .send(WriteRequest {
                index,
                value,
                hold_seconds,
                release,
                reply: reply_sender,
            })
            .map_err(|_| WriteError::Link("写线程已退出".into()))?;
        reply_receiver
            .await
            .map_err(|_| WriteError::Link("写线程没有返回结果".into()))?
    }
}

fn writer_loop(options: WriterOptions, receiver: mpsc::Receiver<WriteRequest>, enabled: bool) {
    let mut session: Option<SfWriter> = None;
    let mut last_write = Instant::now() - options.min_interval;
    let mut hold: Option<Hold> = None;
    let target = std::net::SocketAddrV4::new(options.controller, snet_protocol::SF_SLAVE_PORT);

    loop {
        // 有保持任务时按压写周期唤醒，否则阻塞等请求。
        let timeout = match &hold {
            Some(active) => active.next_at.saturating_duration_since(Instant::now()),
            None => Duration::from_secs(1),
        };
        match receiver.recv_timeout(timeout) {
            Ok(request) => {
                let started = Instant::now();
                let point = options
                    .allow
                    .iter()
                    .find(|point| point.index == request.index)
                    .cloned();
                let tag = point.as_ref().map(|p| p.tag.clone()).unwrap_or_default();
                let expected_ma = point
                    .as_ref()
                    .map(|p| p.milli_amps(request.value))
                    .unwrap_or_default();

                if request.release {
                    let was_holding = hold.take().is_some();
                    append_audit(
                        &options.audit_path,
                        &AuditLine {
                            at: chrono::Local::now().to_rfc3339(),
                            controller: options.controller.to_string(),
                            source_ip: options.src_ip.to_string(),
                            index: request.index,
                            tag,
                            value: request.value,
                            requested_milli_amps: 0.0,
                            result: if was_holding {
                                "release".to_string()
                            } else {
                                "release (未在保持)".to_string()
                            },
                            status: None,
                            reply_seq: None,
                            conn_id: None,
                            elapsed_ms: started.elapsed().as_millis(),
                        },
                    );
                    let _ = request.reply.send(Ok(SfReply {
                        cmd: 4,
                        dtype: snet_protocol::DTYPE_TAG,
                        record_len: 0,
                        seq: 0,
                        conn_id: 0,
                        status: 0,
                    }));
                    continue;
                }

                let outcome = if !enabled {
                    Err(WriteError::Disabled("写线程以只读模式启动".into()))
                } else {
                    let wait = options
                        .min_interval
                        .checked_sub(last_write.elapsed())
                        .unwrap_or_default();
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                    let mut result =
                        write_once(&mut session, &options, target, request.index, request.value);
                    if result.is_err() {
                        session = None;
                        result = write_once(
                            &mut session,
                            &options,
                            target,
                            request.index,
                            request.value,
                        );
                    }
                    result
                };
                last_write = Instant::now();

                let (status, reply_seq, conn_id) = match &outcome {
                    Ok(reply) => (Some(reply.status), Some(reply.seq), Some(reply.conn_id)),
                    Err(_) => (None, None, None),
                };
                let result_text = match (&outcome, request.hold_seconds) {
                    (Ok(_), 0) => "ok".to_string(),
                    (Ok(_), seconds) => format!("hold {seconds}s"),
                    (Err(error), _) => error.to_string(),
                };
                append_audit(
                    &options.audit_path,
                    &AuditLine {
                        at: chrono::Local::now().to_rfc3339(),
                        controller: options.controller.to_string(),
                        source_ip: options.src_ip.to_string(),
                        index: request.index,
                        tag,
                        value: request.value,
                        requested_milli_amps: expected_ma,
                        result: result_text,
                        status,
                        reply_seq,
                        conn_id,
                        elapsed_ms: started.elapsed().as_millis(),
                    },
                );
                if outcome.is_ok() && request.hold_seconds > 0 {
                    hold = Some(Hold {
                        index: request.index,
                        value: request.value,
                        until: Instant::now()
                            + Duration::from_secs(u64::from(request.hold_seconds)),
                        next_at: Instant::now() + HOLD_INTERVAL,
                    });
                } else if request.hold_seconds == 0 {
                    hold = None;
                }
                let _ = request.reply.send(outcome);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        // 保持压写：每 HOLD_INTERVAL 重发一次，直到到期。
        if let Some(active) = &mut hold {
            let now = Instant::now();
            if now >= active.until {
                append_audit(
                    &options.audit_path,
                    &AuditLine {
                        at: chrono::Local::now().to_rfc3339(),
                        controller: options.controller.to_string(),
                        source_ip: options.src_ip.to_string(),
                        index: active.index,
                        tag: options
                            .allow
                            .iter()
                            .find(|p| p.index == active.index)
                            .map(|p| p.tag.clone())
                            .unwrap_or_default(),
                        value: active.value,
                        requested_milli_amps: 0.0,
                        result: "hold-expired".to_string(),
                        status: None,
                        reply_seq: None,
                        conn_id: None,
                        elapsed_ms: 0,
                    },
                );
                hold = None;
            } else if now >= active.next_at {
                let _ = write_once(&mut session, &options, target, active.index, active.value);
                last_write = Instant::now();
                active.next_at = Instant::now() + HOLD_INTERVAL;
            }
        }
    }
}

fn write_once(
    session: &mut Option<SfWriter>,
    options: &WriterOptions,
    target: std::net::SocketAddrV4,
    index: u16,
    value: f32,
) -> Result<SfReply, WriteError> {
    if session.is_none() {
        let mut writer = SfWriter::bind_with_timeout(options.src_ip, options.reply_timeout)
            .map_err(|error| WriteError::Link(error.to_string()))?;
        // 对端可能停留在上一轮的状态 3，cmd=1 会回 status=1 并复位；重试整轮。
        let mut last = String::new();
        for _ in 0..3 {
            match writer.connect(target, options.project_id) {
                Ok(_) => {
                    last.clear();
                    break;
                }
                Err(error) => last = error.to_string(),
            }
        }
        if !last.is_empty() {
            return Err(WriteError::Link(last));
        }
        *session = Some(writer);
    }
    let writer = session.as_mut().expect("session established above");
    writer
        .write_value(index, value)
        .map_err(|error| WriteError::Link(error.to_string()))
}

fn append_audit(path: &PathBuf, line: &AuditLine) {
    let text = match serde_json::to_string(line) {
        Ok(text) => text,
        Err(_) => return,
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point() -> AllowedPoint {
        AllowedPoint {
            index: 15,
            tag: "AO0015".into(),
            min: 0.0,
            max: 100.0,
            unit: "mA".into(),
        }
    }

    #[test]
    fn engineering_value_maps_to_the_4_20_ma_span() {
        let point = point();
        assert!((point.milli_amps(0.0) - 4.0).abs() < 1e-4);
        assert!((point.milli_amps(50.0) - 12.0).abs() < 1e-4);
        assert!((point.milli_amps(100.0) - 20.0).abs() < 1e-4);
    }

    #[test]
    fn range_check_is_inclusive_and_direction_agnostic() {
        let mut reversed = point();
        reversed.min = 100.0;
        reversed.max = 0.0;
        assert!(reversed.contains(0.0) && reversed.contains(100.0));
        assert!(!reversed.contains(-0.1));
        assert!(!point().contains(100.1));
    }

    #[test]
    fn range_check_rejects_non_finite_values() {
        assert!(!point().contains(f32::NAN));
        assert!(!point().contains(f32::INFINITY));
        assert!(!point().contains(f32::NEG_INFINITY));
    }

    const CONTROLLER: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 4);
    const SRC: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 9);

    #[test]
    fn gate_opens_only_with_switch_and_all_three_targets() {
        assert_eq!(
            write_gate(true, Some(CONTROLLER), Some(0x1234), Some(SRC)),
            Ok(WriteTarget {
                controller: CONTROLLER,
                project_id: 0x1234,
                src_ip: SRC,
            })
        );
    }

    #[test]
    fn gate_stays_shut_when_anything_is_missing() {
        let all = (Some(CONTROLLER), Some(0x1234), Some(SRC));
        assert_eq!(
            write_gate(false, all.0, all.1, all.2),
            Err("未带 --enable-write")
        );
        assert_eq!(
            write_gate(true, None, all.1, all.2),
            Err("缺少 --controller")
        );
        assert_eq!(
            write_gate(true, all.0, None, all.2),
            Err("缺少 --project-id")
        );
        assert_eq!(write_gate(true, all.0, all.1, None), Err("缺少 --src-ip"));
        assert!(write_gate(false, None, None, None).is_err());
    }

    #[test]
    fn blank_token_counts_as_no_token() {
        assert_eq!(write_token(None), None);
        assert_eq!(write_token(Some(String::new())), None);
        assert_eq!(write_token(Some("  \t".into())), None);
        assert_eq!(write_token(Some("s3cret".into())), Some("s3cret".into()));
    }

    #[test]
    fn allow_entries_parse_with_defaults_and_reject_bad_input() {
        let points = parse_allow(&["15:AO0015:0:50".into(), "16:AO0016".into()]).unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(
            (points[0].index, points[0].min, points[0].max),
            (15, 0.0, 50.0)
        );
        assert_eq!((points[1].min, points[1].max), (0.0, 100.0));
        assert!(parse_allow(&["15".into()]).is_err(), "缺位号");
        assert!(parse_allow(&["x:AO".into()]).is_err(), "index 非数字");
        let too_big = format!("{}:AO", u32::from(snet_protocol::MAX_WRITE_INDEX) + 1);
        assert!(parse_allow(&[too_big]).is_err(), "超过协议上限");
    }
}
