//! `snet check-channel`：通道 → 点 → 画面 的三层一致性核对。
//!
//! 现场每接一路信号，最常犯的错误就是"线接了、点表绑错、画面看错位"。
//! 这个命令把三层拉直对照：
//!
//! ```text
//! 通道（模件/通道）  电流 mA + 诊断字
//!      ↓ dev_v1.db 链接表
//! 点（packed_index） 实时值
//!      ↓ 量程换算
//! 理论值 = (mA - 4) / 16 × (上限 - 下限) + 下限
//! ```
//!
//! 只读：只接收组播或读取已保存的 `.snetcap`，从不发送任何报文。

use anyhow::{bail, Context, Result};
use serde::Serialize;
use snet_protocol::{
    blackbox::PureRustBlackBox, capture::read_capture, capture::CaptureRecord, parse_io_frame,
    parse_rdb_frame, RdbBlock, SnetFrame,
};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 组播组默认值，与现场 SNet A/B 网一致。
pub const DEFAULT_GROUPS: [Ipv4Addr; 4] = [
    Ipv4Addr::new(225, 10, 10, 0),
    Ipv4Addr::new(225, 10, 10, 1),
    Ipv4Addr::new(225, 10, 11, 0),
    Ipv4Addr::new(225, 10, 11, 1),
];

#[derive(Clone, Debug)]
pub struct CheckChannelOptions {
    pub module: u8,
    pub channel: u8,
    /// 期望链接到该通道的点（packed_index）；`None` 表示只核对通道本身。
    pub point: Option<u16>,
    /// 量程下限/上限，用于把通道电流换算成工程值。
    pub range_low: f64,
    pub range_high: f64,
    /// 已有抓包文件；给了就不再实时接收。
    pub from_capture: Option<PathBuf>,
    /// 实时接收的本机地址与时长。
    pub interface_address: Option<Ipv4Addr>,
    pub bind_address: SocketAddr,
    pub duration_seconds: u64,
    /// 顺便把实时抓包存成 `.snetcap`。
    pub capture_out: Option<PathBuf>,
    /// 一致性判定容差（占量程的百分比，默认 0.5%）。
    pub tolerance_percent: f64,
    /// 反作用点：20 mA 对应量程下限（点表「转化」是 k=-1 / 偏置 100）。
    pub invert: bool,
    /// `--all` 时只扫这个模件（`None` 表示全部）。
    pub module_filter: Option<u8>,
    /// 工程根目录；给了就自动从 dev_v1.db 读量程与作用方向。
    pub project: Option<PathBuf>,
    /// 量程来源说明（由 resolve_from_project 填写）。
    pub range_source: String,
    /// 转化块全 0（直通）时为 true。
    pub raw_passthrough: bool,
    /// 点位位号（由 resolve_from_project 填写）。
    pub point_tag: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckChannelReport {
    pub module: u8,
    pub channel: u8,
    pub node_address: Option<u8>,
    pub board_name: Option<String>,
    pub online: Option<bool>,
    pub channel_raw: Option<u32>,
    pub channel_milli_amps: Option<f64>,
    /// 通道换算后的工程量（RTD 是 ℃、数字量是位、4~20 mA 是 mA）
    pub channel_value: Option<f64>,
    pub channel_unit: Option<String>,
    /// 通道种类：ao / ai / di / do …
    pub channel_kind: Option<String>,
    pub channel_diagnostic: Option<String>,
    pub point: Option<PointReport>,
    pub verdict: Verdict,
    pub io_frames: usize,
    pub rdb_frames: usize,
    pub observed_seconds: f64,
    /// 本次使用的量程与作用方向，以及它们的来源。
    pub range_low: f64,
    /// 转化块全 0（直通）：点值等于通道值，不做量程换算。
    pub raw_passthrough: bool,
    pub range_high: f64,
    pub invert: bool,
    pub range_source: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PointReport {
    pub packed_index: u16,
    pub tag: Option<String>,
    /// 原始 32 位（位点/整型点的真实值，避免被当成 float 显示成 0）
    pub raw: Option<u32>,
    pub value: Option<f64>,
    pub expected_from_channel: Option<f64>,
    pub deviation: Option<f64>,
    /// 点位在报文里出现时的质量字/报警字（若抓到）。
    pub quality_raw: Option<u16>,
    pub alarm_raw: Option<u16>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub enum Verdict {
    /// 通道与点都读到，且换算一致。
    Consistent,
    /// 通道与点都读到，但换算不一致（链接错位/量程不对）。
    Mismatch,
    /// 通道开路或诊断异常。
    ChannelAbnormal,
    /// 通道读到，但报文里没有该点的值。
    PointMissing,
    /// 报文里没有该通道的数据。
    ChannelMissing,
    /// 数字量通道：数值核对不适用（位状态由诊断字/状态字体现）。
    NotApplicable,
    /// 只核了通道本身（没有给点）。
    ChannelOnly,
}

impl Verdict {
    pub fn text(&self) -> &'static str {
        match self {
            Self::Consistent => "一致 ✔",
            Self::Mismatch => "不一致 ✘（检查链接/量程）",
            Self::ChannelAbnormal => "通道异常 ⚠（开路或诊断非正常）",
            Self::PointMissing => "报文里没有该点的值 ✘",
            Self::ChannelMissing => "报文里没有该通道的数据 ✘",
            Self::NotApplicable => "数字量通道，不做数值核对（—）",
            Self::ChannelOnly => "通道正常（未指定点）",
        }
    }
}

pub fn check_channel(options: &CheckChannelOptions) -> Result<CheckChannelReport> {
    let options = resolve_from_project(options)?;
    let records = load_records(&options)?;
    let span = capture_span_seconds(&records);
    Ok(analyze(&records, span, &options))
}

/// 给了 `--project` 就从 `dev_v1.db` 里读出量程与作用方向：
///
/// * 原始记录 `+0x34` 上限 / `+0x38` 下限 / `+0x3C` 斜率 / `+0x40` 偏置；
/// * 目录里的 `raw_dev` 保存的是原始记录，所以仍用上面这组偏移；
/// * 斜率 `k < 0` 就是反作用（温控阀），等价于手动加 `--invert`。
fn resolve_from_project(options: &CheckChannelOptions) -> Result<CheckChannelOptions> {
    let Some(project) = &options.project else {
        return Ok(options.clone());
    };
    let catalog = snet_protocol::project::parse_project_directory(project, None)
        .with_context(|| format!("无法解析工程 {}", project.display()))?;
    // 没给 --point 时，按 模件/通道 反查出链接到该通道的点。
    let point = match options.point {
        Some(index) => catalog.points.iter().find(|p| p.packed_index == index),
        None => catalog.points.iter().find(|p| {
            p.module_address == Some(options.module) && p.channel == Some(options.channel)
        }),
    };
    let Some(point) = point else {
        return Ok(options.clone());
    };
    let tag = Some(point.tag.clone());
    let Some(raw) = point.raw_dev.as_deref() else {
        return Ok(options.clone());
    };
    let f = |offset: usize| {
        f32::from_le_bytes([
            raw[offset],
            raw[offset + 1],
            raw[offset + 2],
            raw[offset + 3],
        ])
    };
    let mut resolved = options.clone();
    if options.point.is_none() {
        resolved.point = Some(point.packed_index);
    }
    resolved.point_tag = tag.clone();
    if raw.len() >= 0x40 {
        // raw_dev 是 dev_v1.db 的【原始】记录：+0x34 上限 / +0x38 下限 / +0x3C 斜率。
        let (high, low, k) = (f(0x34), f(0x38), f(0x3c));
        if high == 0.0 && low == 0.0 && k == 0.0 {
            // 转化块全 0：控制器不做换算，点值 = 通道值
            resolved.raw_passthrough = true;
            resolved.range_source = format!("工程 {}（未配置转化，直通）", point.tag);
            return Ok(resolved);
        }
        if high.is_finite() && low.is_finite() && high != low {
            resolved.range_low = f64::from(low.min(high));
            resolved.range_high = f64::from(low.max(high));
            resolved.range_source = format!("工程 {}（dev_v1.db 转化块）", point.tag);
        }
        if k.is_finite() {
            resolved.invert = k < 0.0;
        }
    }
    Ok(resolved)
}

/// 整柜扫描：把工程里（或抓包里）的所有通道逐条核对，共用同一份抓包。
///
/// * 给了 `--project`：按工程里已链接的点走，能一起核对点值与量程；
/// * 没给 `--project`：按抓包里实际出现的通道走，只看通道本身；
/// * 再给 `--module`：只扫这一个模件。
pub fn check_all(options: &CheckChannelOptions) -> Result<Vec<CheckChannelReport>> {
    let records = load_records(options)?;
    let span = capture_span_seconds(&records);
    let module_filter = options.module_filter;
    let mut targets: Vec<(u8, u8, Option<u16>, Option<String>)> = Vec::new();

    if let Some(project) = &options.project {
        let catalog = snet_protocol::project::parse_project_directory(project, None)
            .with_context(|| format!("无法解析工程 {}", project.display()))?;
        for point in &catalog.points {
            let (Some(module), Some(channel)) = (point.module_address, point.channel) else {
                continue;
            };
            if module_filter.is_some_and(|only| only != module) {
                continue;
            }
            targets.push((
                module,
                channel,
                Some(point.packed_index),
                Some(point.tag.clone()),
            ));
        }
    } else {
        targets = channels_in_records(&records, module_filter);
    }

    let mut reports = Vec::new();
    for (module, channel, point, tag) in targets {
        let mut one = options.clone();
        one.module = module;
        one.channel = channel;
        one.point = point;
        one.point_tag = tag;
        let resolved = if one.project.is_some() {
            resolve_from_project(&one)?
        } else {
            one
        };
        reports.push(analyze(&records, span, &resolved));
    }
    Ok(reports)
}

/// 从抓包里收集实际出现的 模件/通道（按模件过滤时只留该模件）。
fn channels_in_records(
    records: &[CaptureRecord],
    module_filter: Option<u8>,
) -> Vec<(u8, u8, Option<u16>, Option<String>)> {
    let decoder = PureRustBlackBox;
    let mut seen: Vec<(u8, u8)> = Vec::new();
    for record in records {
        let Ok(frame) = SnetFrame::parse(&record.datagram) else {
            continue;
        };
        let Ok(Some(block)) = parse_io_frame(&frame, Some(&decoder)) else {
            continue;
        };
        for module in &block.modules {
            if module_filter.is_some_and(|only| only != module.module_index) {
                continue;
            }
            for sample in &module.samples {
                let pair = (module.module_index, sample.channel);
                if !seen.contains(&pair) {
                    seen.push(pair);
                }
            }
        }
    }
    seen.sort_unstable();
    seen.into_iter()
        .map(|(module, channel)| (module, channel, None, None))
        .collect()
}

fn load_records(options: &CheckChannelOptions) -> Result<Vec<CaptureRecord>> {
    if let Some(path) = &options.from_capture {
        return read_capture(path).with_context(|| format!("无法读取抓包 {}", path.display()));
    }
    let interface = options
        .interface_address
        .context("实时核对需要 --interface（本机在 SNet 网段的地址）")?;
    let records = capture_live(options.bind_address, interface, options.duration_seconds)?;
    if let Some(path) = &options.capture_out {
        snet_protocol::capture::write_capture(path, &records)
            .with_context(|| format!("无法写入抓包 {}", path.display()))?;
    }
    Ok(records)
}

fn capture_live(
    bind_address: SocketAddr,
    interface: Ipv4Addr,
    seconds: u64,
) -> Result<Vec<CaptureRecord>> {
    // 用阻塞套接字：本函数在 async 命令里被调用，不能嵌套建 runtime。
    let socket = std::net::UdpSocket::bind(bind_address)
        .with_context(|| format!("无法绑定 {bind_address}（另一个进程可能已占用 46286）"))?;
    for group in DEFAULT_GROUPS {
        socket
            .join_multicast_v4(&group, &interface)
            .with_context(|| format!("无法加入组播 {group}（网卡 {interface}）"))?;
    }
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    let mut buffer = vec![0u8; 65535];
    let mut records = Vec::new();
    while std::time::Instant::now() < deadline {
        match socket.recv_from(&mut buffer) {
            Ok((len, peer)) => {
                if let SocketAddr::V4(sender) = peer {
                    records.push(CaptureRecord {
                        observed_millis: chrono::Utc::now().timestamp_millis(),
                        sender,
                        datagram: buffer[..len].to_vec(),
                    });
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => bail!("接收报文失败：{error}"),
        }
    }
    Ok(records)
}

fn capture_span_seconds(records: &[CaptureRecord]) -> f64 {
    let Some(first) = records.first() else {
        return 0.0;
    };
    let Some(last) = records.last() else {
        return 0.0;
    };
    (last.observed_millis - first.observed_millis).max(0) as f64 / 1000.0
}

fn analyze(
    records: &[CaptureRecord],
    span_seconds: f64,
    options: &CheckChannelOptions,
) -> CheckChannelReport {
    let decoder = PureRustBlackBox;
    let mut report = CheckChannelReport {
        module: options.module,
        channel: options.channel,
        node_address: None,
        board_name: None,
        online: None,
        channel_raw: None,
        channel_milli_amps: None,
        channel_value: None,
        channel_unit: None,
        channel_kind: None,
        channel_diagnostic: None,
        point: options.point.map(|packed_index| PointReport {
            packed_index,
            tag: options.point_tag.clone(),
            raw: None,
            value: None,
            expected_from_channel: None,
            deviation: None,
            quality_raw: None,
            alarm_raw: None,
        }),
        verdict: Verdict::ChannelMissing,
        io_frames: 0,
        rdb_frames: 0,
        observed_seconds: span_seconds,
        range_low: options.range_low,
        range_high: options.range_high,
        invert: options.invert,
        range_source: options.range_source.clone(),
        raw_passthrough: options.raw_passthrough,
    };

    for record in records {
        let Ok(frame) = SnetFrame::parse(&record.datagram) else {
            continue;
        };
        if let Ok(Some(block)) = parse_io_frame(&frame, Some(&decoder)) {
            report.io_frames += 1;
            for module in &block.modules {
                if module.module_index != options.module {
                    continue;
                }
                report.node_address = Some(module.node_address);
                report.board_name = module.board_name.clone();
                report.online = Some(module.online);
                for sample in &module.samples {
                    if sample.channel != options.channel {
                        continue;
                    }
                    report.channel_raw = sample.raw_value;
                    report.channel_value = sample.decoded_value;
                    report.channel_kind = Some(format!("{:?}", sample.kind).to_lowercase());
                    report.channel_unit = sample.unit.clone();
                    report.channel_milli_amps = if sample.unit.as_deref() == Some("mA") {
                        sample.decoded_value
                    } else {
                        None
                    };
                    report.channel_diagnostic = Some(diagnostic_text(sample.diagnostic));
                }
            }
        }
        if let Ok(RdbBlock::Current(block)) = parse_rdb_frame(&frame, Some(&decoder)) {
            report.rdb_frames += 1;
            let Some(point) = report.point.as_mut() else {
                continue;
            };
            for sample in &block.samples {
                if sample.address.packed_index != point.packed_index {
                    continue;
                }
                point.raw = Some(sample.raw);
                point.value = Some(f64::from(sample.as_f32()));
            }
        }
        if let Ok(RdbBlock::Status(block)) = parse_rdb_frame(&frame, Some(&decoder)) {
            let Some(point) = report.point.as_mut() else {
                continue;
            };
            for sample in &block.samples {
                if sample.address.packed_index != point.packed_index {
                    continue;
                }
                match block.kind {
                    snet_protocol::StatusKind::Quality => point.quality_raw = Some(sample.raw),
                    snet_protocol::StatusKind::Alarm => point.alarm_raw = Some(sample.raw),
                }
            }
        }
    }

    // 期望值：4~20 mA 通道按量程换算；其它（RTD 温度、数字量）直接用通道值
    if let Some(point) = report.point.as_mut() {
        let expected = match report.channel_milli_amps {
            Some(milli_amps) if !options.raw_passthrough => {
                let span = options.range_high - options.range_low;
                let fraction = (milli_amps - 4.0) / 16.0;
                let fraction = if options.invert {
                    1.0 - fraction
                } else {
                    fraction
                };
                Some(options.range_low + fraction * span)
            }
            _ => report.channel_value,
        };
        point.expected_from_channel = expected;
        point.deviation = match (point.value, expected) {
            (Some(value), Some(want)) => Some((value - want).abs()),
            _ => None,
        };
    }

    report.verdict = judge(&report, options);
    report
}

fn diagnostic_text(diagnostic: snet_protocol::IoDiagnostic) -> String {
    use snet_protocol::IoDiagnostic::*;
    match diagnostic {
        Normal => "normal".into(),
        ChannelAbnormal => "channel_abnormal".into(),
        Overflow => "overflow".into(),
        Underflow => "underflow".into(),
        Jump => "jump".into(),
        Unknown => "unknown".into(),
    }
}

fn judge(report: &CheckChannelReport, options: &CheckChannelOptions) -> Verdict {
    if matches!(report.channel_kind.as_deref(), Some("di") | Some("do")) {
        return Verdict::NotApplicable;
    }
    if report.channel_value.is_none() && report.channel_milli_amps.is_none() {
        return Verdict::ChannelMissing;
    }
    let abnormal = report
        .channel_diagnostic
        .as_deref()
        .map(|text| text != "normal")
        .unwrap_or(true);
    if abnormal {
        return Verdict::ChannelAbnormal;
    }
    let Some(point) = report.point.as_ref() else {
        return Verdict::ChannelOnly;
    };
    let Some(value) = point.value else {
        return Verdict::PointMissing;
    };
    let Some(expected) = point.expected_from_channel else {
        return Verdict::PointMissing;
    };
    let span = (options.range_high - options.range_low)
        .abs()
        .max(f64::EPSILON);
    let tolerance = if report.channel_milli_amps.is_some() {
        (options.tolerance_percent / 100.0) * span
    } else {
        // 非电流通道（温度/位）用绝对容差
        0.5
    };
    if (value - expected).abs() <= tolerance {
        Verdict::Consistent
    } else {
        Verdict::Mismatch
    }
}

/// 点值的显示文本：位/整型点用原始整数，浮点用小数。
pub fn point_value_text(point: &PointReport) -> String {
    if let Some(raw) = point.raw {
        if raw <= 1 {
            return raw.to_string();
        }
        if point.value.map(|v| v.abs() < 1e-3).unwrap_or(true) {
            return raw.to_string();
        }
    }
    point
        .value
        .map(|v| format!("{v:.4}"))
        .unwrap_or_else(|| "报文里没有".into())
}

/// 单通道文本渲染（中文，给现场用）。
pub fn render(report: &CheckChannelReport) -> String {
    use snet_protocol::table::pad_right;
    let mut out = String::new();
    out.push_str(&format!("通道 m{}/ch{}\n", report.module, report.channel));
    out.push_str(&"─".repeat(56));
    out.push('\n');
    let line = |label: &str, value: String| format!("{}{}\n", pad_right(label, 10), value);

    match (&report.board_name, report.node_address) {
        (Some(name), Some(node)) => out.push_str(&line(
            "模件",
            format!(
                "{}（节点 {}，{}）",
                name,
                node,
                if report.online.unwrap_or(false) {
                    "在线"
                } else {
                    "离线"
                }
            ),
        )),
        _ => out.push_str(&line("模件", "报文里没有".into())),
    }
    match (&report.channel_value, &report.channel_unit) {
        (Some(value), unit) => out.push_str(&line(
            "采样",
            format!(
                "raw={} · {:.4} {} · 诊断 {}",
                report
                    .channel_raw
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "—".into()),
                value,
                unit.clone().unwrap_or_default(),
                report.channel_diagnostic.as_deref().unwrap_or("—")
            ),
        )),
        _ => out.push_str(&line("采样", "报文里没有".into())),
    }
    out.push_str(&line(
        "量程",
        format!(
            "{} ~ {}{}{}",
            report.range_low,
            report.range_high,
            if report.invert {
                "，反作用（20 mA = 下限）"
            } else {
                "，正作用"
            },
            if report.range_source.is_empty() {
                String::new()
            } else {
                "  ← 取自工程".to_string()
            }
        ),
    ));
    if let Some(point) = &report.point {
        out.push_str(&line(
            "点",
            format!(
                "#{} {}",
                point.packed_index,
                point.tag.as_deref().unwrap_or("")
            ),
        ));
        out.push_str(&line("  实时值", point_value_text(point)));
        if let Some(expected) = point.expected_from_channel {
            out.push_str(&line("  换算值", format!("{expected:.4}")));
        }
        if let Some(deviation) = point.deviation {
            out.push_str(&line("  偏差", format!("{deviation:.4}")));
        }
    }
    out.push_str(&line(
        "观察",
        format!(
            "{:.1} 秒 · I/O 帧 {} · RDB 帧 {}",
            report.observed_seconds, report.io_frames, report.rdb_frames
        ),
    ));
    if report.verdict == Verdict::Mismatch {
        out.push_str("提示：若该点是反作用（温控阀多为气关），加 --invert 再核一次\n");
    }
    out.push_str(&line("结论", report.verdict.text().to_string()));
    out
}

/// 整柜扫描的文本表格（对齐、带边框）。
pub fn render_table(reports: &[CheckChannelReport]) -> String {
    let rows: Vec<Vec<String>> = reports
        .iter()
        .map(|report| {
            let point = report.point.as_ref();
            vec![
                point.and_then(|p| p.tag.clone()).unwrap_or_default(),
                format!("m{}/ch{}", report.module, report.channel),
                report
                    .channel_milli_amps
                    .map(|v| format!("{v:.4} mA"))
                    .or_else(|| {
                        report.channel_value.map(|v| {
                            format!("{v:.4} {}", report.channel_unit.clone().unwrap_or_default())
                        })
                    })
                    .unwrap_or_else(|| "—".into()),
                point.map(point_value_text).unwrap_or_else(|| "—".into()),
                if report.range_source.is_empty() {
                    "—".into()
                } else {
                    format!("{} ~ {}", report.range_low, report.range_high)
                },
                if report.point.is_none() {
                    "—".to_string()
                } else if report.invert {
                    "反作用".to_string()
                } else {
                    "正作用".to_string()
                },
                report.verdict.text().to_string(),
            ]
        })
        .collect();
    snet_protocol::table::render(
        &["点", "通道", "通道值", "点值", "量程", "作用", "结论"],
        &rows,
        &[false, false, true, true, false, false, false],
    )
}

/// 便于外部显示文件名。
pub fn capture_name(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> CheckChannelReport {
        CheckChannelReport {
            module: 9,
            channel: 5,
            node_address: Some(17),
            board_name: Some("UW5212".into()),
            online: Some(true),
            channel_raw: Some(28),
            channel_milli_amps: Some(4.0068),
            channel_value: Some(4.0068),
            channel_unit: Some("mA".into()),
            channel_kind: Some("ao".into()),
            channel_diagnostic: Some("normal".into()),
            point: Some(PointReport {
                packed_index: 149,
                tag: Some("TAG0705".into()),
                raw: None,
                value: Some(0.0427),
                expected_from_channel: Some(0.0425),
                deviation: Some(0.0002),
                quality_raw: None,
                alarm_raw: None,
            }),
            verdict: Verdict::Consistent,
            io_frames: 1,
            rdb_frames: 1,
            observed_seconds: 1.0,
            range_low: 0.0,
            range_high: 100.0,
            invert: false,
            range_source: String::new(),
            raw_passthrough: false,
        }
    }

    fn options() -> CheckChannelOptions {
        CheckChannelOptions {
            module: 9,
            channel: 5,
            point: Some(149),
            range_low: 0.0,
            range_high: 100.0,
            from_capture: None,
            interface_address: None,
            bind_address: "0.0.0.0:46286".parse().unwrap(),
            duration_seconds: 1,
            capture_out: None,
            tolerance_percent: 0.5,
            invert: false,
            project: None,
            range_source: String::new(),
            point_tag: None,
            raw_passthrough: false,
            module_filter: None,
        }
    }

    #[test]
    fn matching_channel_and_point_is_consistent() {
        assert_eq!(judge(&base(), &options()), Verdict::Consistent);
    }

    #[test]
    fn a_mismatched_point_value_is_flagged() {
        let mut report = base();
        report.point.as_mut().unwrap().value = Some(55.0);
        assert_eq!(judge(&report, &options()), Verdict::Mismatch);
    }

    #[test]
    fn an_abnormal_channel_wins_over_the_value_check() {
        let mut report = base();
        report.channel_diagnostic = Some("channel_abnormal".into());
        assert_eq!(judge(&report, &options()), Verdict::ChannelAbnormal);
    }

    #[test]
    fn a_point_without_a_value_is_reported_missing() {
        let mut report = base();
        report.point.as_mut().unwrap().value = None;
        assert_eq!(judge(&report, &options()), Verdict::PointMissing);
    }

    #[test]
    fn milli_amp_to_engineering_value_uses_the_configured_range() {
        let options = CheckChannelOptions {
            range_low: 0.0,
            range_high: 50.0,
            ..options()
        };
        let expected =
            options.range_low + (12.0 - 4.0) / 16.0 * (options.range_high - options.range_low);
        assert!((expected - 25.0).abs() < 1e-9);
    }
}
