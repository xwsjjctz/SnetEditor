//! Runtime configuration for the I/O API served by `snet web`.
//!
//! There is no configuration file: the command line (`--listen`, `--database`,
//! `--project`, `--connector`, `--point-scale`, `--io-label`, …) is parsed into
//! these structs and validated once at startup.

use anyhow::{bail, Context, Result};
use snet_collect::{parse_connector_specs, SnetConnectorConfig};
use std::{
    collections::HashSet,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct WebConfig {
    pub listen: String,
    /// SQLite file for the I/O buffer; omitted means `SNET_DATABASE_PATH` or
    /// `~/.snet/inspector.db`.
    pub database: Option<PathBuf>,
    pub snet_connectors: Vec<SnetConnectorConfig>,
    /// Drawing labels for the physical channels, shown next to live values.
    pub io_modules: Vec<IoModuleLabels>,
    /// UWin 工程目录。给了就在启动时解析 dev_v1.db，得到每个点的量程与作用方向。
    pub project: Option<PathBuf>,
    /// 手工覆盖：`"<packed_index>:<low>:<high>:<invert>"`，可重复。
    pub point_scales: Vec<String>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            database: None,
            snet_connectors: Vec::new(),
            io_modules: Vec::new(),
            project: None,
            point_scales: Vec::new(),
        }
    }
}

impl WebConfig {
    /// Check the listen address, the receivers and the manual I/O labels.
    pub fn validate(&mut self) -> Result<()> {
        self.listen
            .parse::<SocketAddr>()
            .with_context(|| format!("invalid snet-web listen address: {}", self.listen))?;
        let mut ids = HashSet::new();
        for connector in &self.snet_connectors {
            connector.validate()?;
            if !ids.insert(connector.id.clone()) {
                bail!("SNet connector id must be unique: {}", connector.id);
            }
        }
        validate_io_modules(&mut self.io_modules)?;
        validate_point_scale_overrides(&self.point_scales)?;
        Ok(())
    }
}

/// 一个通道的显示标定：量程 + 作用方向（反作用 = 20 mA 对应下限）。
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ChannelScale {
    pub station: u8,
    pub module: u8,
    pub channel: u8,
    pub packed_index: u16,
    pub tag: String,
    pub low: f64,
    pub high: f64,
    pub invert: bool,
}

/// One I/O module as it appears in the wiring drawing. `channels[n]` labels
/// channel n; an entry without tag and name means nothing is wired there.
#[derive(Clone, Debug, Default, serde::Serialize, PartialEq)]
pub struct IoModuleLabels {
    pub station: u8,
    pub module: u8,
    /// Board model from the drawing, compared with the scanned board name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Signal type from the drawing, e.g. "AI Pt100热电阻".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    pub channels: Vec<IoChannelLabel>,
}

#[derive(Clone, Debug, Default, serde::Serialize, PartialEq)]
pub struct IoChannelLabel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Highest module index and channel count stored by the SNet I/O tables.
const MAX_IO_MODULE: u8 = 31;
const MAX_IO_CHANNELS: usize = 32;

fn default_listen() -> String {
    "127.0.0.1:8898".into()
}

/// Trim labels and treat blank ones as absent, so `""` and `{}` both mean
/// "not wired".
fn normalize_label(value: &mut Option<String>) {
    *value = value
        .take()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
}

fn validate_io_modules(modules: &mut [IoModuleLabels]) -> Result<()> {
    let mut seen = HashSet::new();
    for module in modules {
        let (station, index) = (module.station, module.module);
        if index > MAX_IO_MODULE {
            bail!("I/O module index must be 0..={MAX_IO_MODULE}: station {station} module {index}");
        }
        if !seen.insert((station, index)) {
            bail!("I/O module listed twice: station {station} module {index}");
        }
        if module.channels.len() > MAX_IO_CHANNELS {
            bail!(
                "I/O module station {station} module {index} has more than {MAX_IO_CHANNELS} channels"
            );
        }
        normalize_module(module);
    }
    Ok(())
}

/// Build the manual `[[io_modules]]` overrides from the repeatable CLI flags:
///
/// * `--io-module "STATION:MODULE[:MODEL[:SIGNAL]]"`
/// * `--io-label "STATION:MODULE:CHANNEL:TAG[:NAME]"`
pub fn parse_io_overrides(
    module_specs: &[String],
    label_specs: &[String],
) -> Result<Vec<IoModuleLabels>> {
    let mut modules: Vec<IoModuleLabels> = Vec::new();
    for spec in module_specs {
        let parts: Vec<&str> = spec.splitn(4, ':').collect();
        if parts.len() < 2 {
            bail!("--io-module 需要 `STATION:MODULE[:MODEL[:SIGNAL]]`，收到 `{spec}`");
        }
        let station = parse_station(parts[0], spec)?;
        let module = parse_module(parts[1], spec)?;
        let entry = module_entry(&mut modules, station, module);
        if let Some(model) = parts.get(2) {
            let model = model.trim();
            if !model.is_empty() {
                entry.model = Some(model.to_owned());
            }
        }
        if let Some(signal) = parts.get(3) {
            let signal = signal.trim();
            if !signal.is_empty() {
                entry.signal = Some(signal.to_owned());
            }
        }
    }
    for spec in label_specs {
        let parts: Vec<&str> = spec.splitn(5, ':').collect();
        if parts.len() < 4 {
            bail!("--io-label 需要 `STATION:MODULE:CHANNEL:TAG[:NAME]`，收到 `{spec}`");
        }
        let station = parse_station(parts[0], spec)?;
        let module = parse_module(parts[1], spec)?;
        let channel = parts[2]
            .trim()
            .parse::<usize>()
            .with_context(|| format!("--io-label 的通道号无效：`{spec}`"))?;
        if channel >= MAX_IO_CHANNELS {
            bail!("--io-label 通道号必须小于 {MAX_IO_CHANNELS}：`{spec}`");
        }
        let tag = parts[3].trim();
        let name = parts.get(4).map(|value| value.trim()).unwrap_or("");
        if tag.is_empty() && name.is_empty() {
            bail!("--io-label 至少要给位号或名称：`{spec}`");
        }
        let entry = module_entry(&mut modules, station, module);
        if entry.channels.len() <= channel {
            entry
                .channels
                .resize(channel + 1, IoChannelLabel::default());
        }
        let label = &mut entry.channels[channel];
        if !tag.is_empty() {
            label.tag = Some(tag.to_owned());
        }
        if !name.is_empty() {
            label.name = Some(name.to_owned());
        }
    }
    validate_io_modules(&mut modules)?;
    Ok(modules)
}

fn parse_station(text: &str, spec: &str) -> Result<u8> {
    text.trim()
        .parse::<u8>()
        .with_context(|| format!("站号无效：`{spec}`"))
}

fn parse_module(text: &str, spec: &str) -> Result<u8> {
    text.trim()
        .parse::<u8>()
        .with_context(|| format!("模件号无效：`{spec}`"))
}

fn module_entry(modules: &mut Vec<IoModuleLabels>, station: u8, module: u8) -> &mut IoModuleLabels {
    if let Some(index) = modules
        .iter()
        .position(|entry| entry.station == station && entry.module == module)
    {
        return &mut modules[index];
    }
    modules.push(IoModuleLabels {
        station,
        module,
        ..IoModuleLabels::default()
    });
    modules.last_mut().expect("just pushed")
}

/// 从工程目录（`dev_v1.db` 的转化块）解析每个已链接通道的量程与作用方向。
///
/// 原始记录布局：`+0x34` 上限、`+0x38` 下限、`+0x3C` 斜率、`+0x40` 偏置；
/// 斜率 `< 0` 表示反作用（20 mA 对应量程下限），现场 8 个温控阀都是这种。
pub fn channel_scales_from_project(project: &Path) -> Result<Vec<ChannelScale>> {
    let catalog = snet_protocol::project::parse_project_directory(project, None)
        .with_context(|| format!("无法解析工程 {}", project.display()))?;
    let mut scales = Vec::new();
    for point in &catalog.points {
        let (Some(module), Some(channel)) = (point.module_address, point.channel) else {
            continue;
        };
        let Some(raw) = point.raw_dev.as_deref() else {
            continue;
        };
        if raw.len() < 0x40 {
            continue;
        }
        let f = |offset: usize| {
            f32::from_le_bytes([
                raw[offset],
                raw[offset + 1],
                raw[offset + 2],
                raw[offset + 3],
            ])
        };
        let (high, low, k) = (f(0x34), f(0x38), f(0x3c));
        if !high.is_finite() || !low.is_finite() || high == low {
            continue;
        }
        scales.push(ChannelScale {
            station: point.station,
            module,
            channel,
            packed_index: point.packed_index,
            tag: point.tag.clone(),
            low: f64::from(low.min(high)),
            high: f64::from(low.max(high)),
            invert: k.is_finite() && k < 0.0,
        });
    }
    Ok(scales)
}

/// 从工程推导通道标签，取代手填的 `[[io_modules]]`：
///
/// - 板卡型号、信号类型：每个控制站 `DataNN/cfg/DesignIO.cfg` 的 I/O 组态；
/// - 每路的位号、名称：点表里链到该槽位/通道的记录点（位号、注释）。
///
/// 只收槽位 0..=31（I/O 表的上限）；同一通道链了多个点时取点号最小的那个。
pub fn io_labels_from_project(project: &Path) -> Result<Vec<IoModuleLabels>> {
    use snet_protocol::io_design::{design_files, IoDesign};
    let catalog = snet_protocol::project::parse_project_directory(project, None)
        .with_context(|| format!("无法解析工程 {}", project.display()))?;
    let mut designs = Vec::new();
    for (_, station, path) in design_files(project, None)? {
        let bytes = fs::read(&path).with_context(|| format!("读取 {}", path.display()))?;
        let design = IoDesign::parse(&bytes).with_context(|| path.display().to_string())?;
        designs.push((station, design));
    }
    Ok(io_labels_from_design(&designs, &catalog.points))
}

/// [`io_labels_from_project`] 的纯函数部分：`(站号, I/O 组态)` + 点表 → 通道标签。
pub fn io_labels_from_design(
    designs: &[(u8, snet_protocol::io_design::IoDesign)],
    points: &[snet_protocol::ProjectPoint],
) -> Vec<IoModuleLabels> {
    let mut points: Vec<&snet_protocol::ProjectPoint> = points
        .iter()
        .filter(|p| p.module_address.is_some() && p.channel.is_some())
        .collect();
    points.sort_by_key(|p| p.packed_index);
    let mut labels = Vec::new();
    for (station, design) in designs {
        let station = *station;
        for module in &design.modules {
            if module.slot > MAX_IO_MODULE {
                continue;
            }
            let count = usize::from(module.channel_count().unwrap_or(0)).min(MAX_IO_CHANNELS);
            let mut channels = vec![IoChannelLabel::default(); count];
            for point in &points {
                if point.station != station || point.module_address != Some(module.slot) {
                    continue;
                }
                let Some(slot) = point.channel.and_then(|c| channels.get_mut(usize::from(c)))
                else {
                    continue;
                };
                if slot.tag.is_none() {
                    slot.tag = Some(point.tag.clone());
                    slot.name = point.comment.clone();
                }
            }
            let mut label = IoModuleLabels {
                station,
                module: module.slot,
                model: module.board.map(str::to_owned),
                signal: Some(module.signal_label()),
                channels,
            };
            normalize_module(&mut label);
            labels.push(label);
        }
    }
    labels
}

/// 把手填的 `[[io_modules]]` 叠到工程推导的标签上：手填的板卡/信号、以及**有内容**的通道
/// （写了位号或名称）覆盖推导值；手填里的 `{}` 不清空推导出的通道。工程里没有的模件原样追加。
pub fn merge_io_labels(
    mut derived: Vec<IoModuleLabels>,
    manual: &[IoModuleLabels],
) -> Vec<IoModuleLabels> {
    for module in manual {
        let Some(target) = derived
            .iter_mut()
            .find(|m| m.station == module.station && m.module == module.module)
        else {
            derived.push(module.clone());
            continue;
        };
        if module.model.is_some() {
            target.model = module.model.clone();
        }
        if module.signal.is_some() {
            target.signal = module.signal.clone();
        }
        for (index, channel) in module.channels.iter().enumerate() {
            if channel.tag.is_none() && channel.name.is_none() {
                continue;
            }
            if target.channels.len() <= index {
                target.channels.resize(index + 1, IoChannelLabel::default());
            }
            target.channels[index] = channel.clone();
        }
    }
    derived.sort_by_key(|m| (m.station, m.module));
    derived
}

/// Effective channel labels: project-derived base merged with manual overrides.
pub fn labels_for(config: &WebConfig) -> Vec<IoModuleLabels> {
    let mut labels = config.io_modules.clone();
    if let Some(project) = &config.project {
        match io_labels_from_project(project) {
            Ok(derived) => {
                let channels: usize = derived
                    .iter()
                    .map(|m| m.channels.iter().filter(|c| c.tag.is_some()).count())
                    .sum();
                tracing::info!(
                    modules = derived.len(),
                    channels,
                    project = %project.display(),
                    "已从工程推导通道标签"
                );
                labels = merge_io_labels(derived, &config.io_modules);
            }
            Err(error) => {
                tracing::warn!(%error, "从工程推导通道标签失败，只用命令行给的通道标签")
            }
        }
    }
    labels
}

/// Effective channel scales: project-derived base with `--point-scale` overrides.
pub fn scales_for(config: &WebConfig) -> Vec<ChannelScale> {
    let mut scales = Vec::new();
    if let Some(project) = &config.project {
        match channel_scales_from_project(project) {
            Ok(parsed) => {
                tracing::info!(
                    count = parsed.len(),
                    project = %project.display(),
                    "已从工程解析通道量程与作用方向"
                );
                scales = parsed;
            }
            Err(error) => {
                tracing::warn!(%error, "解析工程失败，阀门开度将按 0~100 正作用显示")
            }
        }
    }
    if let Err(error) = apply_point_scale_overrides(&mut scales, &config.point_scales) {
        tracing::warn!(%error, "point-scale 覆盖项无效，已忽略");
    }
    scales
}

/// 没有 `--connector` 时，按工程生成一个只读接收器：默认端口与四个组播组，
/// `interface_address` 由调用方给（本机 DCS 网卡地址）；工程给了就带上工程 ID
/// （I/O 扫描帧的 UWin/Tech 标记照常放行），id/名称取工程名。
pub fn connector_from_project(
    project: Option<&Path>,
    interface_address: &str,
    allowed_senders: &[String],
) -> Result<SnetConnectorConfig> {
    let catalog = project
        .map(|path| {
            snet_protocol::project::parse_project_directory(path, None)
                .with_context(|| format!("无法解析工程 {}", path.display()))
        })
        .transpose()?;
    let name = catalog
        .as_ref()
        .map(|c| c.project_name.trim().to_owned())
        .filter(|name| !name.is_empty());
    let mut connector = SnetConnectorConfig::new(
        name.clone().unwrap_or_else(|| "snet".into()),
        name.map_or_else(|| "UWin SNet".into(), |n| format!("{n} UWin SNet")),
    );
    connector.interface_address = interface_address.trim().to_owned();
    connector.allowed_senders = allowed_senders.to_vec();
    connector.expected_project_id = catalog.and_then(|c| c.wire_project_id);
    connector.validate()?;
    Ok(connector)
}

fn normalize_module(module: &mut IoModuleLabels) {
    normalize_label(&mut module.model);
    normalize_label(&mut module.signal);
    for channel in &mut module.channels {
        normalize_label(&mut channel.tag);
        normalize_label(&mut channel.name);
    }
}

struct PointScaleOverride {
    index: u16,
    low: f64,
    high: f64,
    invert: bool,
}

fn parse_point_scale(entry: &str) -> Result<PointScaleOverride> {
    let parts: Vec<&str> = entry.split(':').collect();
    if parts.len() < 4 {
        bail!("point-scale 需要 `index:low:high:invert`，收到 {entry}");
    }
    let index = parts[0]
        .parse::<u16>()
        .with_context(|| format!("point-scale 的 index 不是数字：{entry}"))?;
    let low = parts[1]
        .parse::<f64>()
        .with_context(|| format!("point-scale 的 low 不是数字：{entry}"))?;
    let high = parts[2]
        .parse::<f64>()
        .with_context(|| format!("point-scale 的 high 不是数字：{entry}"))?;
    let invert = matches!(parts[3], "1" | "true" | "yes" | "反作用" | "invert");
    Ok(PointScaleOverride {
        index,
        low,
        high,
        invert,
    })
}

pub fn validate_point_scale_overrides(entries: &[String]) -> Result<()> {
    for entry in entries {
        parse_point_scale(entry)?;
    }
    Ok(())
}

/// 应用 `--point-scale index:low:high:invert` 覆盖项：按 packed_index 覆盖已有项，
/// 没有的就新增（模件/通道留空用 255 表示"仅用于校准数值"）。
pub fn apply_point_scale_overrides(
    scales: &mut Vec<ChannelScale>,
    entries: &[String],
) -> Result<()> {
    for entry in entries {
        let parsed = parse_point_scale(entry)?;
        let PointScaleOverride {
            index,
            low,
            high,
            invert,
        } = parsed;
        if let Some(existing) = scales.iter_mut().find(|s| s.packed_index == index) {
            existing.low = low;
            existing.high = high;
            existing.invert = invert;
        } else {
            scales.push(ChannelScale {
                station: 0,
                module: 255,
                channel: 255,
                packed_index: index,
                tag: String::new(),
                low,
                high,
                invert,
            });
        }
    }
    Ok(())
}

/// Assemble and validate a [`WebConfig`] from command-line options.
///
/// With no `--connector`, `--project` and/or `--interface-address` generate one
/// read-only receiver from the project (default groups and port). `--project`
/// alone uses interface `0.0.0.0`, which works on single-NIC hosts but is
/// unreliable on multi-NIC hosts.
pub fn resolve_config(options: &crate::console::ConsoleOptions) -> Result<WebConfig> {
    let connectors = resolve_connectors(options)?;
    let io_modules = parse_io_overrides(&options.io_module_specs, &options.io_label_specs)?;
    let mut config = WebConfig {
        listen: options.listen.clone().unwrap_or_else(default_listen),
        database: options.database.clone(),
        snet_connectors: connectors,
        io_modules,
        project: options.project.clone(),
        point_scales: options.point_scales.clone(),
    };
    config.validate()?;
    Ok(config)
}

fn resolve_connectors(
    options: &crate::console::ConsoleOptions,
) -> Result<Vec<SnetConnectorConfig>> {
    if !options.connector_specs.is_empty() {
        if options.interface_address.is_some() {
            bail!(
                "已给 --connector：请把网卡地址写在各 connector 的 interface= 里；\
                 --interface-address 只用于按 --project 自动生成单个接收器"
            );
        }
        if !options.allowed_senders.is_empty() {
            bail!(
                "已给 --connector：请把来源过滤写在各 connector 的 senders= 里；\
                 --allowed-sender 只用于按 --project 自动生成单个接收器"
            );
        }
        return parse_connector_specs(&options.connector_specs);
    }
    if !options.allowed_senders.is_empty()
        && options.project.is_none()
        && options.interface_address.is_none()
    {
        bail!("--allowed-sender 要和 --interface-address（或 --project）一起用");
    }
    if options.project.is_none() && options.interface_address.is_none() {
        if options.no_migrate {
            return Ok(Vec::new());
        }
        bail!(
            "snet web 需要接收路径：\n\
             - 从工程生成（推荐）：snet web --project <UWin 工程目录> [--interface-address <本机 DCS 网卡地址>]\n\
             - 自定义/多个接收器：  snet web --connector \"id=...;interface=<IP>;groups=<组播组,...>;bind=<IP:PORT>\" ...\n\
             - 只看已有数据库：    snet web --no-migrate [--database <PATH>]"
        );
    }
    let interface = match &options.interface_address {
        Some(interface) => interface.clone(),
        None => {
            tracing::warn!(
                "--interface-address 未指定，使用 0.0.0.0 让系统挑默认组播网卡（多网卡时不可靠）"
            );
            "0.0.0.0".into()
        }
    };
    let connector = connector_from_project(
        options.project.as_deref(),
        &interface,
        &options.allowed_senders,
    )?;
    tracing::info!(
        id = %connector.id,
        interface = %connector.interface_address,
        project_id = connector.expected_project_id.as_deref().unwrap_or("任意"),
        "按工程生成只读接收器"
    );
    Ok(vec![connector])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_documented_listen_address() {
        let config = WebConfig::default();
        assert_eq!(config.listen, "127.0.0.1:8898");
        assert!(config.database.is_none() && config.snet_connectors.is_empty());
        assert!(config.io_modules.is_empty());
    }

    #[test]
    fn invalid_listen_and_point_scales_are_rejected() {
        let mut config = WebConfig {
            listen: "not-an-address".into(),
            ..WebConfig::default()
        };
        assert!(config.validate().is_err());

        let mut config = WebConfig {
            point_scales: vec!["bad".into()],
            ..WebConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn io_labels_are_normalized_and_bounded() {
        let mut config = WebConfig {
            io_modules: vec![IoModuleLabels {
                station: 0,
                module: 3,
                model: Some("  UW5214  ".into()),
                signal: None,
                channels: vec![
                    IoChannelLabel {
                        tag: Some(" TAG0501 ".into()),
                        name: Some("  示例出口温度  ".into()),
                    },
                    IoChannelLabel::default(),
                    IoChannelLabel {
                        tag: Some("  ".into()),
                        name: Some(String::new()),
                    },
                ],
            }],
            ..WebConfig::default()
        };
        config.validate().unwrap();
        let module = &config.io_modules[0];
        assert_eq!(module.model.as_deref(), Some("UW5214"));
        assert_eq!(module.channels[0].tag.as_deref(), Some("TAG0501"));
        assert_eq!(module.channels[1].tag, None);
        assert_eq!(module.channels[2].tag, None);
        assert_eq!(module.channels[2].name, None);

        let mut duplicated = WebConfig {
            io_modules: vec![
                IoModuleLabels {
                    station: 0,
                    module: 1,
                    ..IoModuleLabels::default()
                },
                IoModuleLabels {
                    station: 0,
                    module: 1,
                    ..IoModuleLabels::default()
                },
            ],
            ..WebConfig::default()
        };
        assert!(duplicated.validate().is_err());

        let too_many_modules = (0..40u8)
            .map(|index| IoModuleLabels {
                station: 0,
                module: index,
                ..IoModuleLabels::default()
            })
            .collect();
        let mut too_many = WebConfig {
            io_modules: too_many_modules,
            ..WebConfig::default()
        };
        assert!(too_many.validate().is_err());

        let mut too_many_channels = WebConfig {
            io_modules: vec![IoModuleLabels {
                station: 0,
                module: 0,
                channels: vec![IoChannelLabel::default(); 33],
                ..IoModuleLabels::default()
            }],
            ..WebConfig::default()
        };
        assert!(too_many_channels.validate().is_err());
    }

    #[test]
    fn io_override_flags_parse_modules_and_channels() {
        let modules = parse_io_overrides(
            &["0:0::AO 4～20mA电流 输出模式".into(), "0:5:UW5212".into()],
            &[
                "0:0:0:FV1001:手填名称".into(),
                "0:0:17:EXTRA".into(),
                "0:5:0:LI1001".into(),
            ],
        )
        .unwrap();
        assert_eq!(modules.iter().map(|m| m.module).collect::<Vec<_>>(), [0, 5]);
        assert_eq!(
            modules[0].signal.as_deref(),
            Some("AO 4～20mA电流 输出模式")
        );
        assert_eq!(modules[0].channels[0].tag.as_deref(), Some("FV1001"));
        assert_eq!(modules[0].channels[0].name.as_deref(), Some("手填名称"));
        assert_eq!(modules[0].channels.len(), 18);
        assert_eq!(modules[0].channels[17].tag.as_deref(), Some("EXTRA"));
        assert_eq!(modules[1].model.as_deref(), Some("UW5212"));
        assert_eq!(modules[1].channels[0].tag.as_deref(), Some("LI1001"));

        assert!(parse_io_overrides(&["0".into()], &[]).is_err());
        assert!(parse_io_overrides(&[], &["0:0:0".into()]).is_err());
        assert!(parse_io_overrides(&[], &["0:0:0:".into()]).is_err());
        assert!(parse_io_overrides(&[], &["0:0:32:TAG".into()]).is_err());
    }

    /// Synthetic `DesignIO.cfg`: slot 0 = UW5231 with 16 AO 4–20 mA channels, slot 2 = UW5311 DI.
    fn synthetic_design() -> snet_protocol::io_design::IoDesign {
        const MODULES: usize = 0x394;
        const MODULE_LEN: usize = 0x200;
        let mut bytes = vec![0u8; snet_protocol::io_design::DESIGN_IO_LEN];
        bytes[0x08..0x0B].copy_from_slice(b"CS1");
        let m = MODULES;
        (bytes[m], bytes[m + 1], bytes[m + 0x19]) = (8, 4, 5);
        for c in 0..16 {
            let r = m + 0x40 + c * 28;
            (bytes[r], bytes[r + 1]) = (0x20, 0x42);
        }
        let m = MODULES + 2 * MODULE_LEN;
        (bytes[m], bytes[m + 1], bytes[m + 0x19]) = (10, 0x41, 5);
        snet_protocol::io_design::IoDesign::parse(&bytes).unwrap()
    }

    fn point(
        station: u8,
        index: u16,
        tag: &str,
        comment: Option<&str>,
        link: Option<(u8, u8)>,
    ) -> snet_protocol::ProjectPoint {
        snet_protocol::ProjectPoint {
            station,
            packed_index: index,
            info_id: 0,
            tag: tag.into(),
            comment: comment.map(str::to_owned),
            unit_id: None,
            unit: None,
            engineering_low: None,
            engineering_high: None,
            value_type: snet_protocol::ProjectValueType::Float32,
            value_type_code: 0,
            module_address: link.map(|(m, _)| m),
            channel: link.map(|(_, c)| c),
            base_flags: 0,
            mapping_confidence: "binary_verified",
            raw_base: Vec::new(),
            raw_info: None,
            raw_dev: None,
        }
    }

    #[test]
    fn labels_come_from_the_io_design_and_the_linked_points() {
        let points = [
            point(0, 7, "FV1001", Some(" 示例：进料阀 "), Some((0, 3))),
            point(0, 9, "FV1001_DUP", None, Some((0, 3))), // second link on CH3: lower index wins
            point(0, 2, "P1001_Y", None, Some((2, 31))),
            point(0, 4, "TI_SOFT", None, None), // no I/O link
            point(0, 5, "TI_FAR", None, Some((40, 0))), // slot outside the design
            point(1, 6, "OTHER_STN", None, Some((0, 0))), // another station
        ];
        let labels = io_labels_from_design(&[(0, synthetic_design())], &points);
        assert_eq!(labels.len(), 2);

        let ao = &labels[0];
        assert_eq!((ao.station, ao.module), (0, 0));
        assert_eq!(ao.model.as_deref(), Some("UW5231"));
        assert_eq!(ao.signal.as_deref(), Some("AO 4～20mA电流"));
        assert_eq!(ao.channels.len(), 16);
        assert_eq!(ao.channels[3].tag.as_deref(), Some("FV1001"));
        assert_eq!(ao.channels[3].name.as_deref(), Some("示例：进料阀"));
        assert_eq!(ao.channels[0], IoChannelLabel::default());

        let di = &labels[1];
        assert_eq!((di.module, di.model.as_deref()), (2, Some("UW5311")));
        assert_eq!(di.signal.as_deref(), Some("DI"));
        assert_eq!(di.channels.len(), 32);
        assert_eq!(di.channels[31].tag.as_deref(), Some("P1001_Y"));
        assert_eq!(di.channels[31].name, None);
    }

    #[test]
    fn manual_labels_override_the_project_only_where_they_say_something() {
        let derived = io_labels_from_design(
            &[(0, synthetic_design())],
            &[
                point(0, 1, "FV1001", Some("工程注释"), Some((0, 0))),
                point(0, 2, "FV1002", Some("保留"), Some((0, 1))),
            ],
        );
        let manual = parse_io_overrides(
            &["0:0::AO 4～20mA电流 输出模式".into(), "0:5:UW5212".into()],
            &[
                "0:0:0:FV1001:手填名称".into(),
                "0:0:17:EXTRA".into(),
                "0:5:0:LI1001".into(),
            ],
        )
        .unwrap();
        let merged = merge_io_labels(derived, &manual);
        assert_eq!(
            merged.iter().map(|m| m.module).collect::<Vec<_>>(),
            [0, 2, 5]
        );
        let ao = &merged[0];
        assert_eq!(ao.model.as_deref(), Some("UW5231")); // not given by hand: kept
        assert_eq!(ao.signal.as_deref(), Some("AO 4～20mA电流 输出模式"));
        assert_eq!(ao.channels[0].name.as_deref(), Some("手填名称"));
        assert_eq!(ao.channels[1].name.as_deref(), Some("保留")); // missing entry does not clear
        assert_eq!(ao.channels.len(), 18);
        assert_eq!(ao.channels[17].tag.as_deref(), Some("EXTRA"));
        assert_eq!(merged[2].channels[0].tag.as_deref(), Some("LI1001"));
    }

    #[test]
    fn connector_without_project_uses_defaults_and_checks_addresses() {
        let connector = connector_from_project(None, " 192.0.2.10 ", &[]).unwrap();
        assert_eq!(connector.id, "snet");
        assert_eq!(connector.interface_address, "192.0.2.10");
        assert_eq!(connector.bind_address, "0.0.0.0:46286");
        assert_eq!(connector.multicast_groups.len(), 4);
        assert!(connector.expected_project_id.is_none() && connector.allowed_senders.is_empty());

        let filtered = connector_from_project(None, "192.0.2.10", &["192.0.2.4".into()]).unwrap();
        assert_eq!(filtered.allowed_senders, ["192.0.2.4"]);

        assert!(connector_from_project(None, "not-an-ip", &[]).is_err());
        assert!(connector_from_project(None, "192.0.2.10", &["bad".into()]).is_err());
        assert!(
            connector_from_project(Some(Path::new("no/such/project")), "192.0.2.10", &[]).is_err()
        );
    }
}
