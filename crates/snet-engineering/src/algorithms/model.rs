//! Data of the algorithms page: a loaded project, the program list, the facts shown
//! for a selected block, and the offline edit operations the page queues.
//!
//! Everything here is read-only except [`edit_spec`] / [`structure_spec`], which only describe an
//! operation. The page hands them to `snet_apu` with `--to`-style output directories.

use super::scene::{self, pin_labels, pin_text};
use serde_json::Value;
use snet_apu::analysis::{self, LintFinding, TagInfo, TagMap};
use snet_apu::crud::{StructureOp, StructureSpec};
use snet_apu::modify::{EditOp, EditScope, EditSpec, InRef};
use snet_apu::render::TagEntry;
use snet_apu::sim::UnitOrder;
use snet_apu::{ApuBlock, ApuCheck, ApuDocument, ApuOptions, ApuPou, ApuPouKind};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Environment variable naming the UWin `System` directory (block library) to use by default.
pub const SYSTEM_DIR_ENV: &str = "SNET_UWIN_SYSTEM";

/// The vendor block library, relative to the repository / an unpacked release.
const RELATIVE_SYSTEM_DIR: &str = "ref/UWinTechPro1.07a/System";

/// Base-cycle multipliers the editor offers for a program (`apu edit` `set_cycle`).
pub const CYCLE_CHOICES: [u32; 7] = [1, 2, 5, 10, 20, 50, 100];

/// The default block library directory, when one exists: `$SNET_UWIN_SYSTEM`, else
/// `ref/UWinTechPro1.07a/System` next to the executable (or one of its parents, which covers
/// `target/debug` in a checkout), else the same path under the source tree this was built from.
pub fn default_system_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(SYSTEM_DIR_ENV).map(PathBuf::from) {
        if path.is_dir() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(
            exe.ancestors()
                .skip(1)
                .take(4)
                .map(|dir| dir.join(RELATIVE_SYSTEM_DIR)),
        );
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(RELATIVE_SYSTEM_DIR),
    );
    candidates.into_iter().find(|path| path.is_dir())
}

/// One APU dataset (`Data01/apu`, or the subprogram library `Cfg/apu`) with the analysis the page
/// shows for it. Everything is computed once, when the project is loaded.
pub struct Dataset {
    /// Path relative to the project root, e.g. `Data01/apu`.
    pub directory: String,
    /// The directory name `snet_apu` takes: `Data01` for a station, `Cfg` for the library.
    pub data_directory: String,
    pub document: ApuDocument,
    /// Run order from `ArithID.def`; `None` when the file is missing or unreadable.
    pub units: Option<UnitOrder>,
    pub lint: Vec<LintFinding>,
    pub checks: Vec<ApuCheck>,
}

impl Dataset {
    /// The subprogram library (`Cfg/apu`): its FUNCTION_BLOCKs are edited with `scope: library`.
    pub fn is_library(&self) -> bool {
        self.data_directory == "Cfg"
    }

    /// Indices into `document.pous`: programs first (in run order), then subprograms.
    pub fn pou_order(&self) -> Vec<usize> {
        let mut programs = Vec::new();
        let mut subprograms = Vec::new();
        for (index, pou) in self.document.pous.iter().enumerate() {
            match pou.kind {
                ApuPouKind::Program => programs.push(index),
                ApuPouKind::FunctionBlock => subprograms.push(index),
            }
        }
        programs.extend(subprograms);
        programs
    }

    /// The POU with this exact name.
    pub fn pou_index(&self, name: &str) -> Option<usize> {
        self.document.pous.iter().position(|pou| pou.name == name)
    }

    /// Lint findings of one POU.
    pub fn lint_for(&self, pou: &str) -> Vec<&LintFinding> {
        self.lint.iter().filter(|f| f.pou == pou).collect()
    }
}

/// A project as the page holds it. Built off the UI thread by [`load`].
pub struct Loaded {
    pub root: PathBuf,
    pub project_id_hex: Option<String>,
    /// One line on the block library: how many definitions, or that there is none.
    pub library_note: String,
    /// Record points by packed index (what the simulator and xref use).
    pub tags: TagMap,
    /// The same record points, for drawing (`TAG.AV` labels) and the inspector.
    pub tag_entries: HashMap<u32, TagEntry>,
    pub datasets: Vec<Dataset>,
    /// Project-level checks (project ID, block library, platform whitelist).
    pub checks: Vec<ApuCheck>,
    /// Problems that do not stop the load (for example an unreadable point table).
    pub notes: Vec<String>,
}

/// Parse a project's APU datasets and point names. This reads files; call it off the UI thread.
pub fn load(root: &Path, system_dir: Option<&Path>) -> Result<Loaded, String> {
    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: None,
    };
    let report = snet_apu::inspect_project(root, &options).map_err(|error| error.to_string())?;

    let mut notes = Vec::new();
    let (tags, tag_entries) = match snet_protocol::parse_project_directory(root, None) {
        Ok(catalog) => {
            let mut tags = TagMap::new();
            let mut entries = HashMap::new();
            for point in &catalog.points {
                let reference = u32::from(point.packed_index);
                tags.insert(
                    reference,
                    TagInfo {
                        tag: point.tag.clone(),
                        comment: point.comment.clone().unwrap_or_default(),
                        engineering_low: point.engineering_low,
                        engineering_high: point.engineering_high,
                    },
                );
                entries.insert(
                    reference,
                    TagEntry {
                        tag: point.tag.clone(),
                        comment: point.comment.clone().unwrap_or_default(),
                    },
                );
            }
            (tags, entries)
        }
        Err(error) => {
            notes.push(format!(
                "点表不可读（{error}），引脚显示为 点#编号，仿真与引用按编号"
            ));
            (TagMap::new(), HashMap::new())
        }
    };

    let datasets = report
        .datasets
        .into_iter()
        .map(|dataset| {
            let units = fs::read(root.join(&dataset.directory).join("ArithID.def"))
                .ok()
                .and_then(|bytes| UnitOrder::parse(&bytes).ok());
            let lint = analysis::lint(&dataset.document, Some(&tags));
            let data_directory = dataset
                .directory
                .split('/')
                .next()
                .unwrap_or_default()
                .to_owned();
            Dataset {
                directory: dataset.directory,
                data_directory,
                document: dataset.document,
                units,
                lint,
                checks: dataset.checks,
            }
        })
        .collect();

    let library_note = match &report.library {
        Some(library) => format!("块库 {} 个定义", library.block_types),
        None => "未指定 System 目录：块类型只显示编号".to_owned(),
    };
    Ok(Loaded {
        root: root.to_path_buf(),
        project_id_hex: report.project_id_hex,
        library_note,
        tags,
        tag_entries,
        datasets,
        checks: report.checks,
        notes,
    })
}

/// Facts about one block for the inspector.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BlockFacts {
    pub title: String,
    pub type_line: String,
    pub run_line: String,
    pub inputs: Vec<PinFact>,
    pub outputs: Vec<PinFact>,
}

/// One pin in the inspector: its name, what it is bound to, and where it goes.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct PinFact {
    pub label: String,
    pub binding: String,
    pub negated: bool,
    /// Inputs: the source (`#5 Q1`). Outputs: every consumer (`#9 IN2`).
    pub links: Vec<String>,
}

/// Build the inspector facts of one block.
pub fn block_facts(
    dataset: &Dataset,
    pou: &ApuPou,
    block: &ApuBlock,
    tags: &HashMap<u32, TagEntry>,
) -> BlockFacts {
    let document = &dataset.document;
    let (input_names, output_names) = pin_labels(block, Some(document));
    let title = block
        .type_name
        .clone()
        .or_else(|| block.instance_of.clone())
        .unwrap_or_else(|| format!("类型 {}", block.type_id));
    let mut type_line = format!("类型编号 {}", block.type_id);
    if let Some(zh) = &block.type_name_zh {
        type_line.push_str(&format!(" · {zh}"));
    }
    if let Some(instance) = &block.instance_of {
        type_line.push_str(&format!(" · 功能块实例 {instance}"));
    }
    type_line.push_str(&format!(" · 网络 {}", block.network));
    if let Some(condition) = block.condition {
        type_line.push_str(&format!(" · 受条件块 #{condition} 控制"));
    }

    let run_line = if let Some(units) = &dataset.units {
        let program = units
            .programs
            .get(&pou.number)
            .map(|unit| format!("程序运行单元 {unit}"));
        let block_unit = units
            .blocks
            .get(&pou.number)
            .and_then(|by_block| by_block.get(&block.index))
            .map(|unit| format!("块运行单元 {unit}"));
        match (program, block_unit) {
            (Some(p), Some(b)) => format!("{p} · {b}"),
            (None, Some(b)) => b,
            (Some(p), None) => p,
            (None, None) => "运行单元未知".to_owned(),
        }
    } else {
        "运行单元未知（无 ArithID.def）".to_owned()
    };
    let run_line = match pou
        .execution_order
        .iter()
        .position(|index| *index == block.index)
    {
        Some(position) => format!("{run_line} · ST 执行次序第 {} 位", position + 1),
        None => run_line,
    };

    let inputs = block
        .inputs
        .iter()
        .enumerate()
        .map(|(index, pin)| {
            let binding = pin_text(pin, pou, tags).unwrap_or_else(|| "未接".to_owned());
            let mut links = Vec::new();
            if let Some((source, output)) = pin.block_output() {
                links.push(format!("#{source} Q{}", output + 1));
            }
            for link in pou.links.iter().filter(|link| {
                link.target_block == block.index && usize::from(link.target_pin) == index
            }) {
                let source_name = pou
                    .blocks
                    .iter()
                    .find(|b| b.index == link.source_block)
                    .map(|source| {
                        let row = scene::output_row(source, link.points.first().map_or(0, |p| p.y));
                        let (_, outputs) = pin_labels(source, Some(document));
                        outputs
                            .get(row - 1)
                            .cloned()
                            .unwrap_or_else(|| format!("Q{row}"))
                    })
                    .unwrap_or_else(|| "?".to_owned());
                links.push(format!("#{} {source_name}", link.source_block));
            }
            PinFact {
                label: input_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("IN{index}")),
                binding,
                negated: pin.negated,
                links,
            }
        })
        .collect();

    let outputs = block
        .outputs
        .iter()
        .enumerate()
        .map(|(index, pin)| {
            let binding = pin_text(pin, pou, tags).unwrap_or_else(|| "未接".to_owned());
            let consumers = pou
                .links
                .iter()
                .filter(|link| {
                    link.source_block == block.index
                        && scene::output_row(block, link.points.first().map_or(0, |p| p.y))
                            == index + 1
                })
                .map(|link| {
                    let target = pou.blocks.iter().find(|b| b.index == link.target_block);
                    let name = target
                        .and_then(|target| {
                            pin_labels(target, Some(document))
                                .0
                                .get(usize::from(link.target_pin))
                                .cloned()
                        })
                        .unwrap_or_else(|| format!("IN{}", link.target_pin));
                    format!("#{} {name}", link.target_block)
                })
                .collect();
            PinFact {
                label: output_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("Q{}", index + 1)),
                binding,
                negated: pin.negated,
                links: consumers,
            }
        })
        .collect();

    BlockFacts {
        title: format!("{title} · #{}", block.index),
        type_line,
        run_line,
        inputs,
        outputs,
    }
}

/// One line describing a POU, for the header and the tree.
pub fn pou_summary(pou: &ApuPou) -> String {
    let kind = match pou.kind {
        ApuPouKind::Program => "程序",
        ApuPouKind::FunctionBlock => "子程序",
    };
    let language = pou.language.clone().unwrap_or_else(|| "FBD".to_owned());
    let cycle = pou
        .cycle
        .map(|cycle| format!(" · 周期 ×{cycle}"))
        .unwrap_or_default();
    let labels = pou
        .labels
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .count();
    format!(
        "{kind} · {language}{cycle} · {} 块 / {} 连线 / {labels} 注释",
        pou.blocks.len(),
        pou.links.len()
    )
}

/// A queued `apu edit` operation.
#[derive(Clone, Debug)]
pub struct PendingEdit {
    pub label: String,
    pub op: EditOp,
    pub unverified: bool,
}

/// A queued structure operation (`apu structure`).
#[derive(Clone, Debug)]
pub struct PendingStructure {
    pub label: String,
    pub op: StructureOp,
}

/// Whether an `apu edit` operation is one the vendor editor has not confirmed (the same list the
/// CLI prints as `UNVERIFIED`).
pub fn edit_op_unverified(op: &EditOp) -> bool {
    matches!(
        op,
        EditOp::DeleteBlock { .. }
            | EditOp::Unlink { .. }
            | EditOp::DeleteLabel { .. }
            | EditOp::SetCycle { .. }
            | EditOp::SetManualOrder { .. }
            | EditOp::SetBlockOrder { .. }
            | EditOp::SetProgramTags { .. }
    ) || matches!(op, EditOp::SetOutput { var: Some(_), .. })
        || matches!(op, EditOp::SetInput { value, .. } if value.get("var").is_some())
}

/// Parse the value typed for a pin: empty or `空` clears it, `@TAG` binds a record point, a number is
/// a constant.
pub fn parse_pin_value(text: &str) -> Result<Value, String> {
    let text = text.trim();
    if text.is_empty() || text == "空" || text.eq_ignore_ascii_case("null") {
        return Ok(Value::Null);
    }
    if let Some(tag) = text.strip_prefix('@') {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err("@ 后面要写位号名".to_owned());
        }
        return Ok(Value::String(format!("@{tag}")));
    }
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Value::from)
        .ok_or_else(|| format!("{text:?} 不是数字、@位号 或 空"))
}

/// Parse a pin number as the CLI takes it: 1-based, EN is pin 1.
pub fn parse_pin_number(text: &str) -> Result<u32, String> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|pin| *pin >= 1)
        .ok_or_else(|| format!("{text:?} 不是引脚号（从 1 起，EN 为 1）"))
}

/// Build the `apu edit` spec for one POU from the queued operations.
pub fn edit_spec(dataset: &Dataset, pou: &str, ops: &[PendingEdit]) -> EditSpec {
    EditSpec {
        pou: pou.to_owned(),
        ops: ops.iter().map(|pending| pending.op.clone()).collect(),
        scope: if dataset.is_library() {
            EditScope::Library
        } else {
            EditScope::Program
        },
        bump_pin_edits: false,
    }
}

/// Build the `apu structure` spec from the queued operations.
pub fn structure_spec(ops: &[PendingStructure]) -> StructureSpec {
    StructureSpec {
        ops: ops.iter().map(|pending| pending.op.clone()).collect(),
    }
}

/// A `set_input` edit for `block`'s pin.
pub fn set_input_op(block: u32, pin: u32, value: Value) -> PendingEdit {
    let label = match value.as_str() {
        Some(tag) if tag.starts_with('@') => format!("#{block} 引脚 {pin} 绑定 {tag}"),
        _ if value.is_null() => format!("#{block} 引脚 {pin} 清空"),
        _ => format!("#{block} 引脚 {pin} 设为 {value}"),
    };
    PendingEdit {
        label,
        op: EditOp::SetInput { block, pin, value },
        unverified: false,
    }
}

/// Negate or un-negate an input pin.
pub fn negate_op(block: u32, pin: u32, negate: bool) -> PendingEdit {
    PendingEdit {
        label: format!(
            "#{block} 输入 {pin} {}",
            if negate { "取反" } else { "取消取反" }
        ),
        op: EditOp::SetNegate {
            block,
            pin,
            output: false,
            negate,
        },
        unverified: false,
    }
}

/// Remove the wire into an input pin.
pub fn unlink_op(block: u32, pin: u32) -> PendingEdit {
    PendingEdit {
        label: format!("#{block} 引脚 {pin} 断开连线"),
        op: EditOp::Unlink {
            to: Some(InRef { block, pin }),
            from: None,
        },
        unverified: true,
    }
}

/// Delete a block with its wires.
pub fn delete_block_op(block: u32) -> PendingEdit {
    PendingEdit {
        label: format!("删除块 #{block}"),
        op: EditOp::DeleteBlock { block },
        unverified: true,
    }
}

/// Program cycle, in base cycles.
pub fn cycle_op(cycles: u32) -> PendingEdit {
    PendingEdit {
        label: format!("周期改为 ×{cycles}"),
        op: EditOp::SetCycle { cycles },
        unverified: true,
    }
}

/// Default output directory for a copy of `root`: a sibling folder with a time stamp, never inside
/// the source. The page shows it and lets the operator change it.
pub fn default_output(root: &Path, stamp: &str) -> PathBuf {
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".to_owned());
    root.parent()
        .unwrap_or(root)
        .join(format!("{name}_算法副本_{stamp}"))
}

#[cfg(test)]
pub mod fixture {
    //! A small synthetic program: an AND6 fed by a constant and a record point, and a second block
    //! that reads the first one's output and writes a record point. No real project data.

    use super::*;
    use snet_apu::iec::{ApuConfiguration, ApuLink, ApuPin, ApuPinDirection, ApuPinKind, ApuPoint};

    pub const TAG_SV: u32 = 0x10;

    pub fn pin(
        direction: ApuPinDirection,
        kind: ApuPinKind,
        reference: i64,
        value: Option<f64>,
    ) -> ApuPin {
        ApuPin {
            direction,
            negated: false,
            kind,
            kind_code: match kind {
                ApuPinKind::Constant => 1,
                ApuPinKind::RecordPoint => 2,
                ApuPinKind::BlockOutput => 11,
                _ => 3,
            },
            reference,
            info_id: None,
            type_code: 0,
            value,
            comment: String::new(),
        }
    }

    fn block(
        index: u32,
        type_id: u32,
        type_name: &str,
        x: i32,
        y: i32,
        inputs: Vec<ApuPin>,
        outputs: Vec<ApuPin>,
    ) -> ApuBlock {
        ApuBlock {
            index,
            network: 0,
            type_id,
            type_name: Some(type_name.to_owned()),
            type_name_zh: None,
            instance_of: None,
            instance_number: None,
            label: String::new(),
            x,
            y,
            inputs,
            outputs,
            condition: None,
        }
    }

    /// Block 1: AND6 of EN=1, IN1=1, IN2=set point, IN3..IN6=1; output Q is open.
    /// Block 2: AND6 of EN=1, IN1 linked from block 1's Q, IN2..IN6=1; output writes `TAG 0x20`.
    pub fn program(name: &str) -> ApuPou {
        let constant =
            |value: f64| pin(ApuPinDirection::Input, ApuPinKind::Constant, 0, Some(value));
        let linked = pin(ApuPinDirection::Input, ApuPinKind::Unconnected, 0, None);
        let first_inputs = vec![
            constant(1.0),
            constant(1.0),
            pin(
                ApuPinDirection::Input,
                ApuPinKind::RecordPoint,
                i64::from(TAG_SV),
                None,
            ),
            constant(1.0),
            constant(1.0),
            constant(1.0),
            constant(1.0),
        ];
        let first_outputs = vec![pin(
            ApuPinDirection::Output,
            ApuPinKind::Unconnected,
            0,
            None,
        )];
        let second_inputs = vec![
            constant(1.0),
            linked,
            constant(1.0),
            constant(1.0),
            constant(1.0),
            constant(1.0),
            constant(1.0),
        ];
        let second_outputs = vec![pin(
            ApuPinDirection::Output,
            ApuPinKind::RecordPoint,
            0x20,
            None,
        )];
        ApuPou {
            kind: ApuPouKind::Program,
            name: name.to_owned(),
            number: 9,
            header_id: 0x10001,
            version: None,
            cycle: Some(10),
            attribute_id: None,
            description: "合成测试程序".to_owned(),
            blocks: vec![
                block(1, 1, "AND6", 200, 100, first_inputs, first_outputs),
                block(2, 1, "AND6", 400, 100, second_inputs, second_outputs),
            ],
            links: vec![ApuLink {
                id: 512,
                source_block: 1,
                target_block: 2,
                // Input 1 (IN1) of block 2: `target_pin` counts from EN = 0.
                target_pin: 1,
                kind_code: 0,
                points: vec![
                    ApuPoint { x: 231, y: 100 + 9 },
                    ApuPoint { x: 369, y: 100 + 9 },
                ],
            }],
            labels: Vec::new(),
            variable_slots: None,
            variables: Vec::new(),
            language: Some("FBD".to_owned()),
            st_source: None,
            execution_order: Vec::new(),
        }
    }

    pub fn document(pous: Vec<ApuPou>) -> ApuDocument {
        ApuDocument {
            format_version: "4.1.20220317".to_owned(),
            configuration: Some(ApuConfiguration {
                name: "synthetic".to_owned(),
                base_cycle_ms: 50,
                arith_id_count: 0,
                arith_entry_count: 0,
                saved_at: None,
                saved_at_unix: None,
                project_id: None,
                project_id_hex: None,
                options: Vec::new(),
                extra: Vec::new(),
            }),
            pous,
            unknown_records: Default::default(),
        }
    }

    pub fn dataset(directory: &str, document: ApuDocument) -> Dataset {
        let tags = tag_map();
        let lint = analysis::lint(&document, Some(&tags));
        Dataset {
            directory: directory.to_owned(),
            data_directory: directory.split('/').next().unwrap_or_default().to_owned(),
            document,
            units: None,
            lint,
            checks: Vec::new(),
        }
    }

    pub fn tag_map() -> TagMap {
        let mut tags = TagMap::new();
        tags.insert(
            TAG_SV,
            TagInfo {
                tag: "TAG0101_SV".to_owned(),
                comment: "合成设定值".to_owned(),
                engineering_low: Some(0.0),
                engineering_high: Some(100.0),
            },
        );
        tags.insert(
            0x20,
            TagInfo {
                tag: "TAG0101_OUT".to_owned(),
                comment: String::new(),
                engineering_low: None,
                engineering_high: None,
            },
        );
        tags
    }

    pub fn tag_entries() -> HashMap<u32, TagEntry> {
        tag_map()
            .into_iter()
            .map(|(reference, info)| {
                (
                    reference,
                    TagEntry {
                        tag: info.tag,
                        comment: info.comment,
                    },
                )
            })
            .collect()
    }

    /// A loaded project with one station dataset (one program) and one library dataset (one FB).
    pub fn loaded() -> Loaded {
        let station = dataset("Data01/apu", document(vec![program("TEST_PRG")]));
        let library = dataset("Cfg/apu", document(vec![program("LPF")]));
        Loaded {
            root: PathBuf::from("synthetic-project"),
            project_id_hex: None,
            library_note: "块库 0 个定义".to_owned(),
            tags: tag_map(),
            tag_entries: tag_entries(),
            datasets: vec![station, library],
            checks: Vec::new(),
            notes: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;
    use snet_apu::iec::ApuPinDirection;

    #[test]
    fn programs_come_before_subprograms() {
        let document = document(vec![program("LPF"), program("TEST_PRG")]);
        let mut dataset = dataset("Cfg/apu", document);
        dataset.document.pous[0].kind = ApuPouKind::FunctionBlock;
        assert_eq!(dataset.pou_order(), vec![1, 0]);
        assert!(dataset.is_library());
    }

    #[test]
    fn value_parsing_accepts_numbers_tags_and_clears() {
        assert_eq!(parse_pin_value("2.5").unwrap(), Value::from(2.5));
        assert_eq!(
            parse_pin_value(" @TAG0101_SV ").unwrap(),
            Value::String("@TAG0101_SV".to_owned())
        );
        assert_eq!(parse_pin_value("").unwrap(), Value::Null);
        assert_eq!(parse_pin_value("空").unwrap(), Value::Null);
        assert!(parse_pin_value("abc").is_err());
        assert!(parse_pin_value("@").is_err());
        assert!(parse_pin_value("NaN").is_err());
    }

    #[test]
    fn pin_numbers_start_at_one() {
        assert_eq!(parse_pin_number("2").unwrap(), 2);
        assert!(parse_pin_number("0").is_err());
        assert!(parse_pin_number("x").is_err());
    }

    #[test]
    fn unverified_operations_match_the_cli_list() {
        assert!(edit_op_unverified(&EditOp::DeleteBlock { block: 1 }));
        assert!(edit_op_unverified(&EditOp::SetCycle { cycles: 10 }));
        assert!(!edit_op_unverified(&EditOp::SetInput {
            block: 1,
            pin: 2,
            value: Value::from(1.0),
        }));
        assert!(!edit_op_unverified(&EditOp::SetNegate {
            block: 1,
            pin: 2,
            output: false,
            negate: true,
        }));
        assert!(delete_block_op(3).unverified);
        assert!(!set_input_op(1, 2, Value::from(1.0)).unverified);
    }

    #[test]
    fn library_datasets_are_edited_with_scope_library() {
        let dataset = dataset("Cfg/apu", document(vec![program("LPF")]));
        let spec = edit_spec(&dataset, "LPF", &[delete_block_op(1)]);
        assert_eq!(spec.scope, EditScope::Library);
        assert_eq!(spec.ops.len(), 1);
        let station = super::fixture::dataset("Data01/apu", document(vec![program("CS")]));
        assert_eq!(edit_spec(&station, "CS", &[]).scope, EditScope::Program);
    }

    #[test]
    fn default_output_is_a_sibling_folder() {
        let out = default_output(
            Path::new("C:/projects/CS01"),
            "20261119-120000",
        );
        assert_eq!(out.parent(), Some(Path::new("C:/projects")));
        assert!(out
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("CS01_算法副本_"));
    }

    #[test]
    fn block_facts_show_constants_tags_and_links() {
        let loaded = loaded();
        let dataset = &loaded.datasets[0];
        let pou = &dataset.document.pous[0];
        let facts = block_facts(dataset, pou, &pou.blocks[0], &loaded.tag_entries);
        assert_eq!(facts.title, "AND6 · #1");
        assert_eq!(facts.inputs[0].binding, "1.000");
        assert_eq!(facts.inputs[2].binding, "TAG0101_SV.AV");
        assert_eq!(facts.inputs[3].binding, "1.000");
        // Block 2 reads block 1's output on IN1 through the link. AND6's output is named `Q`.
        let target = &pou.blocks[1];
        let facts = block_facts(dataset, pou, target, &loaded.tag_entries);
        assert_eq!(facts.inputs[1].links, vec!["#1 Q".to_owned()]);
        assert_eq!(facts.inputs[1].binding, "未接");
        assert_eq!(facts.outputs[0].binding, "TAG0101_OUT.AV");
        // Block 1's output feeds block 2 (its consumer is listed on the output).
        let source = block_facts(dataset, pou, &pou.blocks[0], &loaded.tag_entries);
        assert_eq!(source.outputs[0].links, vec!["#2 IN1".to_owned()]);
    }

    #[test]
    fn pou_summary_names_kind_language_and_counts() {
        let pou = program("TEST_PRG");
        let text = pou_summary(&pou);
        assert!(text.starts_with("程序 · FBD · 周期 ×10"));
        assert!(text.contains("2 块 / 1 连线"));
        let _ = ApuPinDirection::Input;
    }
}
