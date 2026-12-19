//! The hardware page's model, without any drawing: reading a station's I/O design, the link
//! checks of `snet project hardware`, the operation forms and their rules, the verification
//! labels, and the chained library runs (preview and write).
//!
//! Every edit goes through `snet_protocol::io_config_project::edit_station_hardware`. A change set
//! of several operations is chained: each step writes a scratch copy that the next step reads,
//! and only the last step writes the chosen new folder (the same chain as the CLI).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Add,
    Edit,
    Remove,
}
use snet_protocol::io::{analog_format, IoKind};
use snet_protocol::io_config::{
    allowed_terminals, default_poll_time, supported_board, HardwareOp, Redundancy,
};
use snet_protocol::io_config_project::{edit_station_hardware, HardwareEditReport};
use snet_protocol::io_design::{
    design_files, kind_label, uw500_board, uw500_terminal, BoardIo, IoDesign, IoDesignModule,
};
use snet_protocol::{parse_project_directory, ProjectPoint, ProjectValueType};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Slots per control station.
pub const SLOT_COUNT: u8 = 64;
/// Cabinet positions are limited to indices below 0x24.
pub const CABINET_POSITION_MAX: u8 = 0x23;

/// One point linked to a module channel (from the record database).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ChannelLink {
    pub slot: u8,
    pub channel: u8,
    pub tag: String,
    pub comment: Option<String>,
    pub value_type: ProjectValueType,
    pub range: Option<(f32, f32)>,
}

/// A link that does not match the design (`snet project hardware` prints the same checks).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct LinkProblem {
    /// The slot the problem sits on, if it has one (marks the rack cell).
    pub slot: Option<u8>,
    pub text: String,
}

/// One control station's I/O design with its linked points.
#[derive(Clone, Debug, serde::Serialize)]
pub struct StationHardware {
    /// Folder name, e.g. `Data01`.
    pub data_directory: String,
    /// Zero-based station index of the points (`DataNN` is station NN-1).
    pub station: u8,
    pub design: IoDesign,
    pub links: Vec<ChannelLink>,
    pub problems: Vec<LinkProblem>,
    /// Non-fatal notes, e.g. "the point database could not be read".
    pub notes: Vec<String>,
}

impl StationHardware {
    /// The configured module on `slot`, if any (a redundant group has one module per slot).
    pub fn module(&self, slot: u8) -> Option<&IoDesignModule> {
        self.design.modules.iter().find(|m| m.slot == slot)
    }

    /// Short name for the station, e.g. `Data01 (SY1)`.
    pub fn title(&self) -> String {
        if self.design.station_name.is_empty() {
            self.data_directory.clone()
        } else {
            format!("{} ({})", self.data_directory, self.design.station_name)
        }
    }
}

/// Read every control station's `DesignIO.cfg` and the linked points of the project.
pub fn load_project(project: &Path) -> Result<Vec<StationHardware>, String> {
    let files = design_files(project, None).map_err(|error| format!("{error:#}"))?;
    let (catalog, catalog_note) = match parse_project_directory(project, None) {
        Ok(catalog) => (Some(catalog), None),
        Err(error) => (
            None,
            Some(format!("点表不可用（{error:#}），通道链接未核对")),
        ),
    };
    let mut stations = Vec::new();
    for (data_directory, station, path) in files {
        let bytes = fs::read(&path).map_err(|error| format!("读取 {}：{error}", path.display()))?;
        let design =
            IoDesign::parse(&bytes).map_err(|error| format!("{}：{error:#}", path.display()))?;
        let mut notes = Vec::new();
        let links = match &catalog {
            Some(catalog) => catalog
                .points
                .iter()
                .filter(|p| p.station == station)
                .filter_map(link_of)
                .collect(),
            None => {
                notes.extend(catalog_note.clone());
                Vec::new()
            }
        };
        let problems = check_links(&design, &links);
        stations.push(StationHardware {
            data_directory,
            station,
            design,
            links,
            problems,
            notes,
        });
    }
    Ok(stations)
}

fn link_of(point: &ProjectPoint) -> Option<ChannelLink> {
    Some(ChannelLink {
        slot: point.module_address?,
        channel: point.channel?,
        tag: point.tag.clone(),
        comment: point.comment.clone(),
        value_type: point.value_type,
        range: point.engineering_low.zip(point.engineering_high),
    })
}

/// The link checks of `snet project hardware`: a link to an empty slot or past the channel count,
/// a point whose class does not match the board, and two points on one channel.
pub fn check_links(design: &IoDesign, links: &[ChannelLink]) -> Vec<LinkProblem> {
    let by_slot: HashMap<u8, &IoDesignModule> =
        design.modules.iter().map(|m| (m.slot, m)).collect();
    let mut problems = Vec::new();
    let mut seen: BTreeMap<(u8, u8), Vec<&str>> = BTreeMap::new();
    for link in links {
        seen.entry((link.slot, link.channel))
            .or_default()
            .push(&link.tag);
        let Some(module) = by_slot.get(&link.slot) else {
            problems.push(LinkProblem {
                slot: Some(link.slot),
                text: format!(
                    "{} 链到模件 {} 通道 {}，但该槽为空",
                    link.tag, link.slot, link.channel
                ),
            });
            continue;
        };
        if let Some(count) = module.channel_count() {
            if link.channel >= count {
                problems.push(LinkProblem {
                    slot: Some(link.slot),
                    text: format!(
                        "{} 链到模件 {} 通道 {}，但 {} 只有通道 0..{}",
                        link.tag,
                        link.slot,
                        link.channel,
                        module.board.unwrap_or("该板"),
                        count - 1
                    ),
                });
            }
        }
        let float = link.value_type == ProjectValueType::Float32;
        match module.io {
            BoardIo::Analog if !float => problems.push(LinkProblem {
                slot: Some(link.slot),
                text: format!(
                    "{} 是 {:?}，但模件 {} 是模拟量板",
                    link.tag, link.value_type, link.slot
                ),
            }),
            BoardIo::Digital { .. } if float => problems.push(LinkProblem {
                slot: Some(link.slot),
                text: format!("{} 是 float32，但模件 {} 是数字量板", link.tag, link.slot),
            }),
            _ => {}
        }
    }
    for ((slot, channel), tags) in seen {
        if tags.len() > 1 {
            problems.push(LinkProblem {
                slot: Some(slot),
                text: format!("模件 {slot} 通道 {channel} 被 {} 同时链接", tags.join("、")),
            });
        }
    }
    problems
}

/// One channel of a module, as the channel table shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelRow {
    pub channel: u8,
    /// `AI`, `AO`, `DI`, `DO`, or `?` for an unknown record.
    pub kind: &'static str,
    /// Range name, or the raw signal byte when unknown; empty for digital channels.
    pub signal: String,
    /// The analog record's signal byte (AI/AO), when the board has records.
    pub signal_type: Option<u8>,
    /// UW5231 channel-module code, when the record carries one.
    pub channel_module: Option<u8>,
    /// Linked tags, joined with ` / `.
    pub tag: String,
    /// Linked comments, joined with ` / `.
    pub comment: String,
    /// Engineering range of the linked point(s), e.g. `0..100`.
    pub range: String,
    /// Whether the channel has at least one linked point.
    pub linked: bool,
}

/// Every channel of a module: 16 analog records, or the digital inputs and outputs.
pub fn channel_rows(module: &IoDesignModule, links: &[ChannelLink]) -> Vec<ChannelRow> {
    let total = module.channel_count().unwrap_or(0);
    (0..total)
        .map(|channel| {
            let linked: Vec<&ChannelLink> = links
                .iter()
                .filter(|l| l.slot == module.slot && l.channel == channel)
                .collect();
            let (kind, signal, signal_type, channel_module) =
                match module.channels.get(usize::from(channel)) {
                    Some(record) => (
                        kind_label(record.kind),
                        record.signal.map_or_else(
                            || format!("类型 0x{:02X}", record.signal_type),
                            str::to_owned,
                        ),
                        Some(record.signal_type),
                        record.channel_module,
                    ),
                    None => match module.io {
                        BoardIo::Digital { inputs, .. } if channel < inputs => {
                            ("DI", String::new(), None, None)
                        }
                        BoardIo::Digital { .. } => ("DO", String::new(), None, None),
                        _ => ("", String::new(), None, None),
                    },
                };
            ChannelRow {
                channel,
                kind,
                signal,
                signal_type,
                channel_module,
                tag: join(linked.iter().map(|l| l.tag.clone())),
                comment: join(linked.iter().filter_map(|l| l.comment.clone())),
                range: join(
                    linked
                        .iter()
                        .filter_map(|l| l.range.map(|(lo, hi)| format!("{lo}..{hi}"))),
                ),
                linked: !linked.is_empty(),
            }
        })
        .collect()
}

fn join(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join(" / ")
}

/// Redundancy of a module from its `+0x2E` bits.
pub fn redundancy_of(module: &IoDesignModule) -> Redundancy {
    Redundancy::from_bits(module.redundancy).unwrap_or(Redundancy::Single)
}

/// Chinese name of a redundancy mode.
pub fn redundancy_label(redundancy: Redundancy) -> &'static str {
    match redundancy {
        Redundancy::Single => "单重",
        Redundancy::Double => "双重",
        Redundancy::Triple => "三重",
    }
}

/// Board name, or the raw code when the table does not name it.
pub fn board_name(code: u8) -> String {
    uw500_board(code).map_or_else(|| format!("板型 0x{code:02X}"), str::to_owned)
}

/// Terminal name, or the raw code when the table does not name it.
pub fn terminal_name(code: u8) -> String {
    uw500_terminal(code).map_or_else(|| format!("端子 0x{code:02X}"), str::to_owned)
}

/// Short content of a rack cell: `模拟 16 路`, `DI 32`, `DI 16 DO 16`, `DO 16`, or `—`.
pub fn cell_summary(module: &IoDesignModule) -> String {
    match module.io {
        BoardIo::Analog => format!("模拟 {} 路", module.channel_count().unwrap_or(0)),
        BoardIo::Digital { inputs, outputs } => match (inputs, outputs) {
            (i, 0) => format!("DI {i}"),
            (0, o) => format!("DO {o}"),
            (i, o) => format!("DI {i} DO {o}"),
        },
        BoardIo::Other => "—".into(),
    }
}

/// Whether the design marks `slot` as a redundant member (`+0x2E & 0x0C`).
pub fn is_redundant(module: &IoDesignModule) -> bool {
    module.redundancy & 0x0C != 0
}

/// Which slots carry a problem (for the rack markers).
pub fn problem_slots(problems: &[LinkProblem]) -> Vec<u8> {
    let mut slots: Vec<u8> = problems.iter().filter_map(|p| p.slot).collect();
    slots.sort_unstable();
    slots.dedup();
    slots
}

/// Whether the library can verify an operation against a vendor save, and the caveat if not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verification {
    /// Byte-for-byte against the vendor save of the sample projects.
    Verified(&'static str),
    /// File-format analysis only; the text says what is missing.
    Unverified(&'static str),
}

/// Boards whose single-module add is reproduced byte for byte (the sample projects, 34 blocks).
const VERIFIED_ADD_BOARDS: [u8; 5] = [0x02, 0x04, 0x06, 0x41, 0x46];

pub fn verification(op: &HardwareOp) -> Verification {
    match op {
        HardwareOp::AddModule {
            board_type,
            redundancy: Redundancy::Single,
            ..
        } if VERIFIED_ADD_BOARDS.contains(board_type) => Verification::Verified(
            "单重新增：与厂商存盘的模件块逐字节一致（样本工程，UW5212/5214/5231/5311/5322）",
        ),
        HardwareOp::AddModule { .. } => Verification::Unverified(
            "冗余新增，或此板型没有厂商存盘样本：据样本推断，未与厂商存盘对照",
        ),
        HardwareOp::SetChannelSignal { .. } => {
            Verification::Verified("AI/AO 量程改动：与厂商存盘逐字节一致（样本工程）")
        }
        HardwareOp::SetChannelBlk { .. } => Verification::Unverified(
            "UW5231 通道模块码与型号的对应未确认，按输入原样写入，未与厂商存盘核对",
        ),
        HardwareOp::DeleteModule { .. } => Verification::Unverified(
            "删除模件：据样本推断，未与厂商存盘对照；指向该槽的点链接留作悬空",
        ),
        HardwareOp::ChangeBoard { .. } => {
            Verification::Unverified("改板型按删除再添加实现，未与厂商存盘对照")
        }
        HardwareOp::SetRedundancy { .. } => {
            Verification::Unverified("改冗余按删除再添加实现，未与厂商存盘对照")
        }
        HardwareOp::SetTerminal { .. } => {
            Verification::Unverified("终端座白名单据样本推断，未与厂商存盘对照")
        }
        HardwareOp::SetPollTime { .. } => {
            Verification::Unverified("巡检周期写入位置据样本推断，单位未确认，未与厂商存盘对照")
        }
    }
}

/// The operation a form builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    AddModule,
    DeleteModule,
    ChangeBoard,
    SetRedundancy,
    SetTerminal,
    SetPollTime,
    SetChannelSignal,
    SetChannelBlk,
}

impl OpKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AddModule => "新增模件",
            Self::DeleteModule => "删除模件",
            Self::ChangeBoard => "改板型",
            Self::SetRedundancy => "改冗余",
            Self::SetTerminal => "改终端座",
            Self::SetPollTime => "改巡检周期",
            Self::SetChannelSignal => "改通道量程",
            Self::SetChannelBlk => "UW5231 通道块",
        }
    }

    /// The change-set entry kind shown by the shell.
    pub fn change_kind(self) -> ChangeKind {
        match self {
            Self::AddModule => ChangeKind::Add,
            Self::DeleteModule => ChangeKind::Remove,
            _ => ChangeKind::Edit,
        }
    }

    /// Whether the operation needs a channel selected.
    pub fn needs_channel(self) -> bool {
        matches!(self, Self::SetChannelSignal | Self::SetChannelBlk)
    }
}

/// The fields of the operation form the operator is filling in. Numeric text fields are kept
/// apart (see [`FormText`]) so that the page can read them from its inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpForm {
    pub kind: OpKind,
    pub slot: u8,
    pub channel: u8,
    pub board: u8,
    pub terminal: u8,
    pub redundancy: Redundancy,
    /// Range index: the low five bits of the analog signal byte.
    pub range: u8,
    /// Output (AO) channel; input (AI) otherwise.
    pub output: bool,
}

impl OpForm {
    /// A form for `kind` on `slot`, prefilled from the module now there (or the add defaults).
    pub fn new(kind: OpKind, slot: u8, channel: u8, module: Option<&IoDesignModule>) -> Self {
        let board = module.map_or(0x02, |m| m.board_type);
        let mut form = Self {
            kind,
            slot,
            channel,
            board,
            terminal: module.map_or(0x14, |m| m.terminal_type),
            redundancy: module.map_or(Redundancy::Single, redundancy_of),
            range: 0,
            output: false,
        };
        if let Some(record) = module.and_then(|m| m.channels.get(usize::from(channel))) {
            form.range = record.signal_type & 0x1F;
            form.output = record.kind == IoKind::Ao;
        }
        if kind == OpKind::AddModule {
            form.terminal = allowed_terminals(board, Redundancy::Single)
                .and_then(|list| list.first().copied())
                .unwrap_or(0x14);
        }
        form
    }
}

/// The numeric text fields of the form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormText {
    pub poll: String,
    pub cabinet: String,
    pub channel_module: String,
}

fn parse_u8(raw: &str, label: &str) -> Result<Option<u8>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    raw.parse::<u8>()
        .map(Some)
        .map_err(|_| format!("{label}须为 0 到 255 之间的整数"))
}

/// Turn the form into one library operation, or say which field is wrong.
pub fn build_op(form: &OpForm, text: &FormText) -> Result<HardwareOp, String> {
    let slot = form.slot;
    Ok(match form.kind {
        OpKind::AddModule => {
            check_board(form.board)?;
            let cabinet = match parse_u8(&text.cabinet, "机柜位置")? {
                None => None,
                Some(p) if p <= CABINET_POSITION_MAX => Some(p),
                Some(_) => {
                    return Err(format!(
                        "机柜位置须在 0 到 {CABINET_POSITION_MAX} 之间（留空则自动取最小空位）"
                    ))
                }
            };
            HardwareOp::AddModule {
                slot,
                board_type: form.board,
                terminal: form.terminal,
                redundancy: form.redundancy,
                cabinet_position: cabinet,
                poll_time: parse_u8(&text.poll, "巡检周期")?,
            }
        }
        OpKind::DeleteModule => HardwareOp::DeleteModule { slot },
        OpKind::ChangeBoard => {
            check_board(form.board)?;
            HardwareOp::ChangeBoard {
                slot,
                board_type: form.board,
                terminal: Some(form.terminal),
            }
        }
        OpKind::SetRedundancy => HardwareOp::SetRedundancy {
            slot,
            redundancy: form.redundancy,
            terminal: Some(form.terminal),
        },
        OpKind::SetTerminal => HardwareOp::SetTerminal {
            slot,
            terminal: form.terminal,
        },
        OpKind::SetPollTime => {
            let poll = parse_u8(&text.poll, "巡检周期")?
                .filter(|p| *p > 0)
                .ok_or("请填写巡检周期（1 到 255）")?;
            HardwareOp::SetPollTime {
                slot,
                poll_time: poll,
            }
        }
        OpKind::SetChannelSignal => {
            check_range(form.range, form.output)?;
            HardwareOp::SetChannelSignal {
                slot,
                channel: form.channel,
                signal_type: form.range,
            }
        }
        OpKind::SetChannelBlk => {
            check_range(form.range, form.output)?;
            let channel_module = parse_u8(&text.channel_module, "通道模块码")?
                .ok_or("请填写通道模块码（样本 AO 4～20mA 为 6）")?;
            HardwareOp::SetChannelBlk {
                slot,
                channel: form.channel,
                signal_type: if form.output { 0x40 } else { 0x20 } | form.range,
                channel_module,
            }
        }
    })
}

fn check_board(board: u8) -> Result<(), String> {
    if supported_board(board) {
        Ok(())
    } else {
        Err(format!(
            "{} 暂不支持增删改：需要先有厂商存盘样本",
            board_name(board)
        ))
    }
}

fn check_range(range: u8, output: bool) -> Result<(), String> {
    let kind = if output { IoKind::Ao } else { IoKind::Ai };
    if analog_format(kind, range, 0).is_some() {
        Ok(())
    } else {
        Err(format!(
            "量程编号 {range} 不是{}量程",
            if output { "AO" } else { "AI" }
        ))
    }
}

/// Board choices of the add and change-board forms (the boards `supported_board` accepts).
pub fn board_options() -> Vec<(u8, String)> {
    (0..=u8::MAX)
        .filter(|&code| supported_board(code))
        .filter_map(|code| uw500_board(code).map(|name| (code, name.to_owned())))
        .collect()
}

/// Terminal-base choices for a board and redundancy: the dialog's list when it has one,
/// otherwise every terminal the table names.
pub fn terminal_options(board: u8, redundancy: Redundancy) -> Vec<(u8, String)> {
    let codes: Vec<u8> = match allowed_terminals(board, redundancy) {
        Some(list) => list.to_vec(),
        None => (0..=u8::MAX)
            .filter(|&code| uw500_terminal(code).is_some())
            .collect(),
    };
    codes
        .into_iter()
        .filter_map(|code| uw500_terminal(code).map(|name| (code, name.to_owned())))
        .collect()
}

/// Range choices for an AI (`output == false`) or AO channel: `(range index, name)`.
pub fn range_options(output: bool) -> Vec<(u8, String)> {
    let kind = if output { IoKind::Ao } else { IoKind::Ai };
    (0..32u8)
        .filter_map(|range| {
            analog_format(kind, range, 0).map(|(name, _, _)| (range, format!("{name}（{range}）")))
        })
        .collect()
}

/// Default poll time the add dialog would write for a board.
pub fn default_poll(board: u8) -> u8 {
    default_poll_time(board)
}

/// Redundancy choices in dialog order.
pub const REDUNDANCY_OPTIONS: [Redundancy; 3] =
    [Redundancy::Single, Redundancy::Double, Redundancy::Triple];

/// One line for an operation, as the change set and the preview name it.
pub fn describe_op(op: &HardwareOp) -> String {
    match op {
        HardwareOp::AddModule {
            slot,
            board_type,
            terminal,
            redundancy,
            ..
        } => format!(
            "新增 槽 {slot}：{} {}，端子座 {}",
            board_name(*board_type),
            redundancy_label(*redundancy),
            terminal_name(*terminal)
        ),
        HardwareOp::DeleteModule { slot } => format!("删除 槽 {slot} 所在的冗余组"),
        HardwareOp::ChangeBoard {
            slot, board_type, ..
        } => format!("改板型 槽 {slot} → {}", board_name(*board_type)),
        HardwareOp::SetRedundancy {
            slot, redundancy, ..
        } => format!("改冗余 槽 {slot} → {}", redundancy_label(*redundancy)),
        HardwareOp::SetTerminal { slot, terminal } => {
            format!("改终端座 槽 {slot} → {}", terminal_name(*terminal))
        }
        HardwareOp::SetPollTime { slot, poll_time } => {
            format!("改巡检周期 槽 {slot} → {poll_time}")
        }
        HardwareOp::SetChannelSignal {
            slot,
            channel,
            signal_type,
        } => format!("改量程 槽 {slot} 通道 {channel} → 编号 {signal_type}"),
        HardwareOp::SetChannelBlk {
            slot,
            channel,
            signal_type,
            channel_module,
        } => format!(
            "UW5231 通道块 槽 {slot} 通道 {channel}：信号字节 0x{signal_type:02X}，模块码 {channel_module}"
        ),
    }
}

/// One queued operation of the change set (not written yet).
#[derive(Clone, Debug, PartialEq)]
pub struct DraftOp {
    /// Page-local id.
    pub id: u64,
    pub op: HardwareOp,
    /// The id the shared change set gave this entry, so that a discard can remove it there.
    pub change_id: Option<u64>,
}

/// A scratch folder for one run, under the system temp directory (never inside a project).
pub fn scratch_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "snet-engineering-hardware-{}-{nanos}",
        std::process::id()
    ))
}

/// A default name for the copy: `<project>_hw_<time>` next to the project.
pub fn suggested_target(project: &Path) -> PathBuf {
    let name = project
        .file_name()
        .map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned());
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    project
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!("{name}_hw_{stamp}"))
}

/// Check the chosen copy folder before the library is asked: it must not exist, must have an
/// existing parent, and must lie outside the project.
pub fn check_target(source: &Path, target: &Path) -> Result<(), String> {
    if target.as_os_str().is_empty() {
        return Err("请填写新目录的路径".into());
    }
    if target.exists() {
        return Err(format!("{} 已存在：写入只接受新目录", target.display()));
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or("新目录需要一个已存在的父目录")?;
    if !parent.is_dir() {
        return Err(format!("父目录 {} 不存在", parent.display()));
    }
    let source = fs::canonicalize(source).map_err(|e| format!("工程目录：{e}"))?;
    let parent = fs::canonicalize(parent).map_err(|e| format!("父目录：{e}"))?;
    if parent.starts_with(&source) {
        return Err("新目录不能放在工程目录里面".into());
    }
    Ok(())
}

/// Run `ops` against `data_directory` of the project at `source`, in order. With `output` set
/// the last step is written there; without it the run is a dry preview (nothing is written
/// outside `scratch`). `scratch` is removed when the run ends.
pub fn run_chain(
    source: &Path,
    data_directory: &str,
    ops: &[HardwareOp],
    output: Option<&Path>,
    scratch: &Path,
) -> Result<Vec<HardwareEditReport>, String> {
    if ops.is_empty() {
        return Err("变更集是空的".into());
    }
    fs::create_dir(scratch).map_err(|e| format!("无法创建临时目录：{e}"))?;
    let result = chain_steps(source, data_directory, ops, output, scratch);
    let _ = fs::remove_dir_all(scratch);
    result
}

fn chain_steps(
    source: &Path,
    data_directory: &str,
    ops: &[HardwareOp],
    output: Option<&Path>,
    scratch: &Path,
) -> Result<Vec<HardwareEditReport>, String> {
    let last = ops.len() - 1;
    let mut current = source.to_path_buf();
    let mut reports = Vec::with_capacity(ops.len());
    for (n, op) in ops.iter().enumerate() {
        let target = if n < last {
            Some(scratch.join(format!("step{}", n + 1)))
        } else {
            output.map(Path::to_path_buf)
        };
        let report = edit_station_hardware(&current, data_directory, op, target.as_deref())
            .map_err(|error| format!("第 {} 步（{}）：{error:#}", n + 1, describe_op(op)))?;
        if n < last {
            current = report
                .output
                .clone()
                .ok_or_else(|| format!("第 {} 步没有产生中间副本", n + 1))?;
        }
        reports.push(report);
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::io_config::DesignIoImage;

    /// A blank `DesignIO.cfg` of a UW500 station (type 5), as bytes.
    pub(super) fn blank_design() -> Vec<u8> {
        let mut bytes = vec![0u8; snet_protocol::io_design::DESIGN_IO_LEN];
        bytes[0x08..0x0B].copy_from_slice(b"SY1");
        bytes[0x70] = 5;
        bytes
    }

    pub(super) fn design_with(ops: &[HardwareOp]) -> IoDesign {
        let mut image = DesignIoImage::parse(&blank_design()).expect("blank design");
        for op in ops {
            image.apply(op).expect("apply");
        }
        IoDesign::parse(&image.to_bytes()).expect("parse design")
    }

    pub(super) fn add(slot: u8, board: u8, terminal: u8) -> HardwareOp {
        HardwareOp::AddModule {
            slot,
            board_type: board,
            terminal,
            redundancy: Redundancy::Single,
            cabinet_position: None,
            poll_time: None,
        }
    }

    fn link(slot: u8, channel: u8, tag: &str, value_type: ProjectValueType) -> ChannelLink {
        ChannelLink {
            slot,
            channel,
            tag: tag.into(),
            comment: None,
            value_type,
            range: Some((0.0, 100.0)),
        }
    }

    #[test]
    fn link_checks_flag_empty_slot_channel_range_class_and_duplicates() {
        let design = design_with(&[add(2, 0x02, 0x14)]);
        let links = vec![
            link(5, 0, "EMPTY", ProjectValueType::Float32),
            link(2, 16, "PAST", ProjectValueType::Float32),
            link(2, 1, "INT", ProjectValueType::Int32),
            link(2, 3, "A", ProjectValueType::Float32),
            link(2, 3, "B", ProjectValueType::Float32),
        ];
        let problems = check_links(&design, &links);
        let text: Vec<&str> = problems.iter().map(|p| p.text.as_str()).collect();
        assert!(text
            .iter()
            .any(|t| t.contains("EMPTY") && t.contains("为空")));
        assert!(text
            .iter()
            .any(|t| t.contains("PAST") && t.contains("0..15")));
        assert!(text
            .iter()
            .any(|t| t.contains("INT") && t.contains("模拟量板")));
        assert!(text
            .iter()
            .any(|t| t.contains("A、B") && t.contains("同时链接")));
        assert_eq!(problem_slots(&problems), vec![2, 5]);
    }

    #[test]
    fn float_point_on_a_digital_board_is_a_problem() {
        let design = design_with(&[add(8, 0x41, 0x31)]);
        let problems = check_links(&design, &[link(8, 0, "F", ProjectValueType::Float32)]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].text.contains("数字量板"));
    }

    #[test]
    fn channel_rows_list_analog_records_and_digital_points() {
        let design = design_with(&[add(3, 0x02, 0x14), add(9, 0x41, 0x31)]);
        let links = vec![ChannelLink {
            comment: Some("进料温度".into()),
            ..link(3, 2, "TI0101", ProjectValueType::Float32)
        }];
        let analog = design.modules.iter().find(|m| m.slot == 3).unwrap();
        let rows = channel_rows(analog, &links);
        assert_eq!(rows.len(), 16);
        assert_eq!(rows[2].tag, "TI0101");
        assert_eq!(rows[2].comment, "进料温度");
        assert_eq!(rows[2].range, "0..100");
        assert!(rows[2].linked);
        assert!(!rows[3].linked);
        assert_eq!(rows[0].kind, "AI");

        let digital = design.modules.iter().find(|m| m.slot == 9).unwrap();
        let rows = channel_rows(digital, &[]);
        assert_eq!(rows.len(), 32);
        assert!(rows.iter().all(|r| r.kind == "DI"));
    }

    #[test]
    fn verification_labels_follow_the_reproduced_operations() {
        assert!(matches!(
            verification(&add(0, 0x02, 0x14)),
            Verification::Verified(_)
        ));
        assert!(matches!(
            verification(&add(0, 0x01, 0x14)),
            Verification::Unverified(_)
        ));
        let double = HardwareOp::AddModule {
            slot: 0,
            board_type: 0x02,
            terminal: 0x15,
            redundancy: Redundancy::Double,
            cabinet_position: None,
            poll_time: None,
        };
        assert!(matches!(verification(&double), Verification::Unverified(_)));
        assert!(matches!(
            verification(&HardwareOp::SetChannelSignal {
                slot: 0,
                channel: 0,
                signal_type: 9
            }),
            Verification::Verified(_)
        ));
        assert!(matches!(
            verification(&HardwareOp::DeleteModule { slot: 0 }),
            Verification::Unverified(_)
        ));
        assert!(matches!(
            verification(&HardwareOp::SetChannelBlk {
                slot: 0,
                channel: 0,
                signal_type: 0x20,
                channel_module: 6
            }),
            Verification::Unverified(_)
        ));
    }

    #[test]
    fn form_rules_reject_bad_fields_and_unsupported_boards() {
        let form = OpForm::new(OpKind::AddModule, 4, 0, None);
        let ok = build_op(&form, &FormText::default()).expect("defaults build");
        assert!(matches!(
            ok,
            HardwareOp::AddModule {
                slot: 4,
                board_type: 0x02,
                cabinet_position: None,
                poll_time: None,
                ..
            }
        ));

        let bad_cabinet = FormText {
            cabinet: "40".into(),
            ..FormText::default()
        };
        assert!(build_op(&form, &bad_cabinet).is_err());
        let bad_poll = FormText {
            poll: "x".into(),
            ..FormText::default()
        };
        assert!(build_op(&form, &bad_poll).is_err());

        let mut unsupported = form.clone();
        unsupported.board = 0x35;
        assert!(build_op(&unsupported, &FormText::default()).is_err());

        let mut poll = OpForm::new(OpKind::SetPollTime, 4, 0, None);
        assert!(build_op(&poll, &FormText::default()).is_err());
        poll = OpForm {
            kind: OpKind::SetPollTime,
            ..poll
        };
        let text = FormText {
            poll: "80".into(),
            ..FormText::default()
        };
        assert_eq!(
            build_op(&poll, &text).unwrap(),
            HardwareOp::SetPollTime {
                slot: 4,
                poll_time: 80
            }
        );
    }

    #[test]
    fn channel_block_builds_the_full_signal_byte() {
        let form = OpForm {
            kind: OpKind::SetChannelBlk,
            slot: 1,
            channel: 2,
            board: 0x04,
            terminal: 0x11,
            redundancy: Redundancy::Single,
            range: 9,
            output: true,
        };
        let text = FormText {
            channel_module: "6".into(),
            ..FormText::default()
        };
        assert_eq!(
            build_op(&form, &text).unwrap(),
            HardwareOp::SetChannelBlk {
                slot: 1,
                channel: 2,
                signal_type: 0x40 | 9,
                channel_module: 6
            }
        );
    }

    #[test]
    fn options_come_from_the_library_tables() {
        let boards = board_options();
        assert!(boards
            .iter()
            .any(|(code, name)| *code == 0x02 && name == "UW5212"));
        assert!(boards.iter().all(|(code, _)| supported_board(*code)));
        let terminals = terminal_options(0x02, Redundancy::Single);
        assert_eq!(terminals, vec![(0x14, "UW5274".to_owned())]);
        assert!(!range_options(false).is_empty());
        assert!(range_options(true)
            .iter()
            .any(|(_, name)| name.contains("4～20mA")));
    }

    #[test]
    fn target_must_be_new_and_outside_the_project() {
        let project = std::env::temp_dir().join(format!("hw-target-test-{}", std::process::id()));
        fs::create_dir_all(project.join("Data01")).unwrap();
        let inside = project.join("copy");
        assert!(check_target(&project, &inside).is_err());
        let outside = project.with_extension("copy-target");
        assert!(check_target(&project, &outside).is_ok());
        fs::create_dir_all(&outside).unwrap();
        assert!(check_target(&project, &outside).is_err());
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn describe_names_the_operation() {
        let text = describe_op(&add(3, 0x02, 0x14));
        assert!(text.contains("槽 3") && text.contains("UW5212") && text.contains("UW5274"));
        assert!(describe_op(&HardwareOp::DeleteModule { slot: 2 }).contains("删除"));
    }
}
