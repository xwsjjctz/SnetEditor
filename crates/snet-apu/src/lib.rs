//! The UWin **algorithm manager** (APU) toolkit, split out of `snet-protocol`.
//!
//! It builds on `snet-protocol` (BlackBox decoding, CRC32, project directory
//! parsing, the staged-copy publisher) and nothing depends on it except the CLI,
//! so changing the simulator or the editor no longer rebuilds the collector, the
//! store or the web console.
//!
//! Inspection, analysis, diff, rendering and simulation ([`analysis`],
//! [`diff`], [`render`], [`sim`]) are read-only. The offline editors
//! ([`edit`], [`modify`], [`subprogram`]) write only to a new copy of the
//! project and recompute the `.hash` sidecars; the source is never touched.
//!
//! `CtrlPrjSrc.iec` is the FBD/LD/SFC/ST/IL source edited by the vendor
//! algorithm manager; it lives next to the compiled APU program (`eng0000*.prj`)
//! and the block-id table (`ArithID.def`). Until now the toolkit only parsed the
//! real-time database and station configuration, so every control-algorithm
//! question ("which PID drives this AO?", "what does the controller actually
//! run?") had to be answered by opening the vendor editor.
//!
//! The inspector answers them offline:
//!
//! * it decodes `CtrlPrjSrc.iec` with the existing pure-Rust BlackBox decoder and
//!   parses the plaintext record stream ([`iec`]);
//! * it validates the APU sidecar `.hash` files (CRC32 of the on-disk bytes) and
//!   the cross-file invariants described in [`artifacts`];
//! * when a UWin `System` directory is supplied it resolves block type ids to
//!   names through the shipped `Dodef_*.sfb` library and checks the controller
//!   platform whitelist `FBDPlat_<n>.cnf` ([`library`]).
//!
//! Inspection writes nothing, and no vendor binary is ever executed.

pub mod analysis;
mod arith;
pub mod arithdef;
pub mod artifacts;
pub mod compiled;
pub mod crud;
pub mod diff;
pub mod edit;
pub mod faceplate;
pub mod iec;
pub mod library;
pub mod modify;
pub mod regression;
pub mod render;
pub mod sim;
pub mod spec;
pub mod subprogram;

// Re-export the record model so callers do not need the `iec` submodule path.
pub use artifacts::{ArithDefHeader, CompiledHead, CompiledKind, StructCtlHeader};
pub use iec::{
    ApuBlock, ApuConfiguration, ApuDocument, ApuLabel, ApuLink, ApuPin, ApuPinDirection,
    ApuPinKind, ApuPoint, ApuPou, ApuPouKind, ApuVariable, ApuVariableSection, ApuVariableSlot,
    ApuVariableSlots,
};
pub use library::{ApuBlockLibrary, ApuBlockType, ApuPlatformBlocks};
pub use render::{
    block_box, pou_canvas_size, render_pou_pages, render_pou_sheet, render_pou_svg, row_y, Page,
    Paper, RenderOptions, TagEntry,
};

use serde::Serialize;
use snet_protocol::{crc32, decode_project_file, Error, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const IEC_FILE: &str = "CtrlPrjSrc.iec";
const ARITH_FILE: &str = "ArithID.def";
const COMPILED_FILES: [&str; 3] = ["eng00001.prj", "eng00002.prj", "eng00002.prj.ext"];
const PROJECT_ID_OFFSET: usize = 0x14;
const DEFAULT_PLATFORM: u16 = 100;

#[derive(Clone, Debug, Default)]
pub struct ApuOptions {
    /// UWin `System` directory holding `Dodef_0.sfb` and `FBDPlat_<n>.cnf`.
    pub system_dir: Option<PathBuf>,
    /// Controller platform used to pick `FBDPlat_<platform>.cnf` (default 100).
    pub platform: Option<u16>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApuCheckStatus {
    Pass,
    Warn,
    Fail,
    Skipped,
}

impl ApuCheckStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuCheck {
    pub name: String,
    pub status: ApuCheckStatus,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuFile {
    pub name: String,
    pub bytes: u64,
    pub encrypted: bool,
    pub crc32: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_crc32: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc32_ok: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuArithDef {
    pub file: ApuFile,
    pub header: ArithDefHeader,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuCompiledFile {
    pub file: ApuFile,
    pub head: CompiledHead,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuBlockTypeCount {
    pub id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_zh: Option<String>,
    pub count: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuSummary {
    pub pous: usize,
    pub programs: usize,
    pub function_blocks: usize,
    pub blocks: usize,
    pub links: usize,
    pub labels: usize,
    pub variables: usize,
    pub block_types: Vec<ApuBlockTypeCount>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuDataset {
    /// Path relative to the project root, e.g. `Data01/apu` or `Cfg/apu`.
    pub directory: String,
    pub source: PathBuf,
    pub document: ApuDocument,
    pub files: Vec<ApuFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arith: Option<ApuArithDef>,
    pub compiled: Vec<ApuCompiledFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_structures: Option<StructCtlHeader>,
    /// Source blocks compared with `rdb/structctl.db` (the `compiled_source` check).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compiled_comparison: Option<compiled::CompiledComparison>,
    pub summary: ApuSummary,
    pub checks: Vec<ApuCheck>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuLibrary {
    pub system_dir: PathBuf,
    pub dodef_file: String,
    pub block_types: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_blocks: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuReport {
    pub project_root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library: Option<ApuLibrary>,
    pub datasets: Vec<ApuDataset>,
    pub checks: Vec<ApuCheck>,
}

/// Parse every APU dataset of an engineering project without modifying it.
pub fn inspect_project(root: &Path, options: &ApuOptions) -> Result<ApuReport> {
    let project_id = read_project_id(root)?;
    let directories = find_apu_directories(root)?;
    if directories.is_empty() {
        return Err(invalid(format!(
            "no DataNN/apu/{IEC_FILE} or Cfg/apu/{IEC_FILE} found under {}",
            root.display()
        )));
    }

    let mut checks = Vec::new();
    checks.push(match project_id {
        Some(_) => ApuCheck {
            name: "project_id_source".into(),
            status: ApuCheckStatus::Pass,
            detail: format!("ProjectCfg.cfg plaintext 0x{PROJECT_ID_OFFSET:X}"),
        },
        None => ApuCheck {
            name: "project_id_source".into(),
            status: ApuCheckStatus::Skipped,
            detail: "ProjectCfg.cfg missing or too short; project ID checks skipped".into(),
        },
    });

    let loaded = load_library(options)?;
    let mut datasets = Vec::with_capacity(directories.len());
    for directory in directories {
        datasets.push(inspect_dataset(root, &directory, project_id)?);
    }

    if let Some(loaded) = &loaded {
        checks.push(ApuCheck {
            name: "block_library".into(),
            status: ApuCheckStatus::Pass,
            detail: format!(
                "{} definitions from {}",
                loaded.report.block_types, loaded.report.dodef_file
            ),
        });
        match &loaded.platform {
            Some(platform) => checks.push(ApuCheck {
                name: "block_platform".into(),
                status: ApuCheckStatus::Pass,
                detail: format!(
                    "{} block types allowed on platform {}",
                    platform.blocks.len(),
                    platform.platform
                ),
            }),
            None => checks.push(ApuCheck {
                name: "block_platform".into(),
                status: ApuCheckStatus::Skipped,
                detail: format!(
                    "{} has no FBDPlat_{}.cnf; platform whitelist not checked",
                    loaded.report.system_dir.display(),
                    options.platform.unwrap_or(DEFAULT_PLATFORM)
                ),
            }),
        }
    } else {
        checks.push(ApuCheck {
            name: "block_library".into(),
            status: ApuCheckStatus::Skipped,
            detail: "no --system-dir given; block type ids are reported numerically".into(),
        });
    }
    // FUNCTION_BLOCK instances (type id 0) are named from the document itself,
    // so they resolve with or without a block library.
    for dataset in &mut datasets {
        resolve_block_types(
            dataset,
            loaded.as_ref().map(|loaded| &loaded.blocks),
            loaded.as_ref().and_then(|loaded| loaded.platform.as_ref()),
        );
    }

    // Summaries and the compiled-vs-source messages use block names: run them after resolution.
    for dataset in &mut datasets {
        dataset.summary = summarise(&dataset.document);
        let (check, comparison) = check_compiled_source(&dataset.source, &dataset.document);
        dataset.checks.push(check);
        dataset.compiled_comparison = comparison;
    }
    if let Some(check) = project_id_consistency(&datasets, project_id) {
        checks.push(check);
    }

    Ok(ApuReport {
        project_root: root.to_path_buf(),
        project_id,
        project_id_hex: project_id.map(|id| format!("0x{id:016X}")),
        library: loaded.map(|loaded| loaded.report),
        datasets,
        checks,
    })
}

fn find_apu_directories(root: &Path) -> Result<Vec<PathBuf>> {
    let mut data = Vec::new();
    let mut other = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(number) = name
            .strip_prefix("Data")
            .and_then(|number| number.parse::<u8>().ok())
        {
            let apu = entry.path().join("apu");
            if apu.join(IEC_FILE).is_file() {
                data.push((number, apu));
            }
        } else if name == "Cfg" {
            let apu = entry.path().join("apu");
            if apu.join(IEC_FILE).is_file() {
                other.push(apu);
            }
        }
    }
    data.sort_by_key(|(number, _)| *number);
    let mut directories: Vec<PathBuf> = data.into_iter().map(|(_, path)| path).collect();
    directories.extend(other);
    Ok(directories)
}

fn read_project_id(root: &Path) -> Result<Option<u64>> {
    let path = root.join("ProjectCfg.cfg");
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = read_maybe_encrypted(&path)?;
    if bytes.len() < PROJECT_ID_OFFSET + 8 {
        return Ok(None);
    }
    Ok(Some(u64::from_le_bytes(
        bytes[PROJECT_ID_OFFSET..PROJECT_ID_OFFSET + 8]
            .try_into()
            .expect("checked length"),
    )))
}

fn read_maybe_encrypted(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        decode_project_file(&bytes)
    } else {
        Ok(bytes)
    }
}

fn inspect_dataset(root: &Path, directory: &Path, project_id: Option<u64>) -> Result<ApuDataset> {
    let label = relative_label(root, directory);
    let mut checks = Vec::new();

    let document = iec::parse_document(&read_maybe_encrypted(&directory.join(IEC_FILE))?)
        .map_err(|error| context(&label, error))?;

    let mut files = Vec::new();
    for name in known_files(directory) {
        let file = inspect_file(directory, &name)?;
        checks.push(hash_check(&file));
        files.push(file);
    }

    let arith = match files.iter().find(|file| file.name == ARITH_FILE).cloned() {
        Some(file) => {
            let plain = read_maybe_encrypted(&directory.join(ARITH_FILE))?;
            match artifacts::parse_arith_def(&plain) {
                Ok(header) => {
                    checks.push(ApuCheck {
                        name: "arith_header".into(),
                        status: if header.id_count == 0 {
                            ApuCheckStatus::Warn
                        } else {
                            ApuCheckStatus::Pass
                        },
                        detail: if header.id_count == 0 {
                            format!("{} · empty ArithID.def (stub project)", header.version)
                        } else {
                            format!(
                                "{} · {} ids · {} entries",
                                header.version, header.id_count, header.entry_count
                            )
                        },
                    });
                    Some(ApuArithDef { file, header })
                }
                Err(error) => {
                    checks.push(ApuCheck {
                        name: "arith_header".into(),
                        status: ApuCheckStatus::Fail,
                        detail: error.to_string(),
                    });
                    None
                }
            }
        }
        None => {
            checks.push(ApuCheck {
                name: "arith_header".into(),
                status: ApuCheckStatus::Skipped,
                detail: "ArithID.def is missing".into(),
            });
            None
        }
    };

    let mut compiled = Vec::new();
    for name in COMPILED_FILES {
        let Some(file) = files.iter().find(|file| file.name == name).cloned() else {
            continue;
        };
        match read_maybe_encrypted(&directory.join(name))
            .and_then(|plain| artifacts::parse_compiled_head(&plain))
        {
            Ok(head) => {
                checks.push(ApuCheck {
                    name: format!("head:{name}"),
                    status: ApuCheckStatus::Pass,
                    detail: describe_head(&head),
                });
                compiled.push(ApuCompiledFile { file, head });
            }
            Err(error) => checks.push(ApuCheck {
                name: format!("head:{name}"),
                status: ApuCheckStatus::Fail,
                detail: error.to_string(),
            }),
        }
    }

    let control_structures = read_control_structures(directory, &mut checks);
    checks.extend(check_arith_counts(&document, arith.as_ref()));
    checks.extend(check_dataset_internals(
        &document,
        &compiled,
        control_structures.as_ref(),
    ));
    checks.extend(check_project_id(&document, &compiled, project_id));

    let mut dataset = ApuDataset {
        directory: label,
        source: directory.to_path_buf(),
        document,
        files,
        arith,
        compiled,
        control_structures,
        compiled_comparison: None,
        summary: ApuSummary {
            pous: 0,
            programs: 0,
            function_blocks: 0,
            blocks: 0,
            links: 0,
            labels: 0,
            variables: 0,
            block_types: Vec::new(),
        },
        checks,
    };
    dataset.summary = summarise(&dataset.document);
    Ok(dataset)
}

fn hash_check(file: &ApuFile) -> ApuCheck {
    match file.expected_crc32 {
        Some(expected) => ApuCheck {
            name: format!("hash:{}", file.name),
            status: if file.crc32 == expected {
                ApuCheckStatus::Pass
            } else {
                ApuCheckStatus::Fail
            },
            detail: format!("CRC32 0x{:08X} vs .hash 0x{expected:08X}", file.crc32),
        },
        None => ApuCheck {
            name: format!("hash:{}", file.name),
            status: ApuCheckStatus::Skipped,
            detail: "no .hash sidecar".into(),
        },
    }
}

fn check_arith_counts(document: &ApuDocument, arith: Option<&ApuArithDef>) -> Vec<ApuCheck> {
    let Some(arith) = arith else {
        return vec![ApuCheck {
            name: "arith_counts".into(),
            status: ApuCheckStatus::Skipped,
            detail: "ArithID.def is missing".into(),
        }];
    };
    let Some(configuration) = &document.configuration else {
        return vec![ApuCheck {
            name: "arith_counts".into(),
            status: ApuCheckStatus::Skipped,
            detail: "configuration record is missing".into(),
        }];
    };
    let matches = configuration.arith_id_count == arith.header.id_count
        && configuration.arith_entry_count == arith.header.entry_count;
    vec![ApuCheck {
        name: "arith_counts".into(),
        status: if matches {
            ApuCheckStatus::Pass
        } else {
            ApuCheckStatus::Fail
        },
        detail: format!(
            "CtrlPrjSrc {} / {} vs ArithID {} / {}",
            configuration.arith_id_count,
            configuration.arith_entry_count,
            arith.header.id_count,
            arith.header.entry_count
        ),
    }]
}

fn check_dataset_internals(
    document: &ApuDocument,
    compiled: &[ApuCompiledFile],
    control_structures: Option<&StructCtlHeader>,
) -> Vec<ApuCheck> {
    let mut checks = Vec::new();

    // Every link must resolve to an existing block and a real 1-based input pin.
    let mut broken = Vec::new();
    for pou in &document.pous {
        let blocks: BTreeMap<u32, &iec::ApuBlock> = pou
            .blocks
            .iter()
            .map(|block| (block.index, block))
            .collect();
        for link in &pou.links {
            if !blocks.contains_key(&link.source_block) {
                broken.push(format!(
                    "{} link {} source block {}",
                    pou.name, link.id, link.source_block
                ));
                continue;
            }
            let Some(target) = blocks.get(&link.target_block) else {
                broken.push(format!(
                    "{} link {} target block {}",
                    pou.name, link.id, link.target_block
                ));
                continue;
            };
            if link.target_pin == 0 || usize::from(link.target_pin) > target.inputs.len() {
                broken.push(format!(
                    "{} link {} target pin {} of block {} ({} inputs)",
                    pou.name,
                    link.id,
                    link.target_pin,
                    target.index,
                    target.inputs.len()
                ));
            }
        }
    }
    checks.push(ApuCheck {
        name: "links".into(),
        status: if broken.is_empty() {
            ApuCheckStatus::Pass
        } else {
            ApuCheckStatus::Fail
        },
        detail: if broken.is_empty() {
            "every link resolves to an existing block and input pin".into()
        } else {
            broken.join("; ")
        },
    });

    // Record 15 must describe exactly the blocks of its POU.
    let mut slot_problems = Vec::new();
    for pou in &document.pous {
        let Some(slots) = &pou.variable_slots else {
            continue;
        };
        let indices: BTreeSet<u32> = pou.blocks.iter().map(|block| block.index).collect();
        if slots.count as usize != pou.blocks.len() {
            slot_problems.push(format!(
                "{} slots {} vs blocks {}",
                pou.name,
                slots.count,
                pou.blocks.len()
            ));
        }
        for entry in &slots.entries {
            if !indices.contains(&entry.block_index) {
                slot_problems.push(format!(
                    "{} slot references missing block {}",
                    pou.name, entry.block_index
                ));
            }
        }
    }
    checks.push(ApuCheck {
        name: "block_slots".into(),
        status: if slot_problems.is_empty() {
            ApuCheckStatus::Pass
        } else {
            ApuCheckStatus::Fail
        },
        detail: if slot_problems.is_empty() {
            "record-15 slot tables match the POU block lists".into()
        } else {
            slot_problems.join("; ")
        },
    });

    // Base cycle agreement between the source and the controller program table.
    if let (Some(configuration), Some(table)) = (
        document.configuration.as_ref(),
        compiled
            .iter()
            .find(|file| file.head.kind == artifacts::CompiledKind::ProgramTable),
    ) {
        if let Some(cycle) = table.head.base_cycle_ms {
            let matches = cycle == configuration.base_cycle_ms;
            checks.push(ApuCheck {
                name: "base_cycle".into(),
                status: if matches {
                    ApuCheckStatus::Pass
                } else {
                    ApuCheckStatus::Warn
                },
                detail: format!(
                    "CtrlPrjSrc {} ms vs {} {cycle} ms",
                    configuration.base_cycle_ms, table.file.name
                ),
            });
        }
    }

    let declared: Vec<(&str, u32, u64)> = compiled
        .iter()
        .filter_map(|file| {
            file.head
                .declared_len
                .map(|declared| (file.file.name.as_str(), declared, file.file.bytes))
        })
        .collect();
    if !declared.is_empty() {
        let problems: Vec<String> = declared
            .iter()
            .filter(|(_, declared, actual)| u64::from(*declared) != *actual)
            .map(|(name, declared, actual)| format!("{name}: header {declared} vs file {actual}"))
            .collect();
        checks.push(ApuCheck {
            name: "declared_length".into(),
            status: if problems.is_empty() {
                ApuCheckStatus::Pass
            } else {
                ApuCheckStatus::Fail
            },
            detail: if problems.is_empty() {
                "container length fields match the files on disk".into()
            } else {
                problems.join("; ")
            },
        });
    }

    // The controller program table, the workstation container and structctl.db
    // all carry the same control-structure count (1286 / 1323 in the samples).
    let counts: Vec<(&str, u32)> = compiled
        .iter()
        .filter_map(|file| {
            file.head
                .control_structures
                .map(|count| (file.file.name.as_str(), count))
        })
        .chain(control_structures.map(|header| ("structctl.db", header.count)))
        .collect();
    if counts.len() >= 2 {
        let distinct: BTreeSet<u32> = counts.iter().map(|(_, count)| *count).collect();
        checks.push(ApuCheck {
            name: "control_structures".into(),
            status: if distinct.len() == 1 {
                ApuCheckStatus::Pass
            } else {
                ApuCheckStatus::Fail
            },
            detail: counts
                .iter()
                .map(|(name, count)| format!("{name}={count}"))
                .collect::<Vec<_>>()
                .join(" · "),
        });
    }

    checks
}

fn check_project_id(
    document: &ApuDocument,
    compiled: &[ApuCompiledFile],
    project_id: Option<u64>,
) -> Vec<ApuCheck> {
    let Some(expected) = project_id else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    if let Some(configuration) = &document.configuration {
        match configuration.project_id {
            Some(actual) if actual == expected => {}
            Some(actual) => problems.push(format!("CtrlPrjSrc 0x{actual:016X}")),
            None => problems.push("CtrlPrjSrc has no project ID".into()),
        }
    }
    for file in compiled {
        match file.head.project_id {
            Some(actual) if actual == expected => {}
            Some(actual) => problems.push(format!("{} 0x{actual:016X}", file.file.name)),
            None => problems.push(format!("{} has no project ID", file.file.name)),
        }
    }
    vec![ApuCheck {
        name: "project_id".into(),
        status: if problems.is_empty() {
            ApuCheckStatus::Pass
        } else {
            ApuCheckStatus::Fail
        },
        detail: if problems.is_empty() {
            format!("every APU artifact reports 0x{expected:016X}")
        } else {
            problems.join("; ")
        },
    }]
}

fn project_id_consistency(datasets: &[ApuDataset], project_id: Option<u64>) -> Option<ApuCheck> {
    let expected = project_id?;
    let ids: BTreeSet<u64> = datasets
        .iter()
        .filter_map(|dataset| {
            dataset
                .document
                .configuration
                .as_ref()
                .and_then(|configuration| configuration.project_id)
        })
        .collect();
    if ids.is_empty() {
        return None;
    }
    let matches = ids.len() == 1 && ids.contains(&expected);
    Some(ApuCheck {
        name: "project_id_datasets".into(),
        status: if matches {
            ApuCheckStatus::Pass
        } else {
            ApuCheckStatus::Fail
        },
        detail: format!(
            "{} apu director{} report {}",
            datasets.len(),
            if datasets.len() == 1 { "y" } else { "ies" },
            ids.iter()
                .map(|id| format!("0x{id:016X}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

fn resolve_block_types(
    dataset: &mut ApuDataset,
    library: Option<&ApuBlockLibrary>,
    platform: Option<&ApuPlatformBlocks>,
) {
    // A type id of 0 marks an instance of a FUNCTION_BLOCK defined in this very
    // document. Its pin signature is the declared VAR_INPUT count plus the
    // implicit EN pin, and the declared VAR_OUTPUT count. CS02
    // has 42 such blocks and every one matches MotorA (18 + EN in, 6 out).
    let signatures: Vec<(usize, usize, String)> = dataset
        .document
        .pous
        .iter()
        .filter(|pou| pou.kind == ApuPouKind::FunctionBlock)
        .map(|pou| {
            let inputs = count_section(pou, "VAR_INPUT") + 1;
            let outputs = count_section(pou, "VAR_OUTPUT");
            (inputs, outputs, pou.name.clone())
        })
        .collect();

    let mut unknown = BTreeSet::new();
    let mut ambiguous = BTreeSet::new();
    let mut instance_counts: BTreeMap<String, usize> = BTreeMap::new();
    let numbered: BTreeMap<u32, String> = dataset
        .document
        .pous
        .iter()
        .filter(|pou| pou.kind == ApuPouKind::FunctionBlock)
        .map(|pou| (pou.number, pou.name.clone()))
        .collect();
    for pou in &mut dataset.document.pous {
        for block in &mut pou.blocks {
            // Field 5 names the instantiated FUNCTION_BLOCK by POU number; check it before the
            // library, whose ids overlap the POU numbers (ValveD = 1 = AND6).
            if let Some(name) = block.instance_number.and_then(|n| numbered.get(&n)) {
                block.instance_of = Some(name.clone());
                block.type_name = Some(name.clone());
                *instance_counts.entry(name.clone()).or_default() += 1;
                continue;
            }
            if let Some(definition) = library.and_then(|library| library.types.get(&block.type_id))
            {
                block.type_name = Some(definition.name.clone());
                if !definition.name_zh.is_empty() {
                    block.type_name_zh = Some(definition.name_zh.clone());
                }
                continue;
            }
            if block.type_id == 0 {
                let matches: Vec<&str> = signatures
                    .iter()
                    .filter(|(inputs, outputs, _)| {
                        *inputs == block.inputs.len() && *outputs == block.outputs.len()
                    })
                    .map(|(_, _, name)| name.as_str())
                    .collect();
                if let [only] = matches.as_slice() {
                    block.instance_of = Some((*only).to_owned());
                    block.type_name = Some((*only).to_owned());
                    *instance_counts.entry((*only).to_owned()).or_default() += 1;
                    continue;
                }
                if matches.len() > 1 {
                    ambiguous.insert(format!(
                        "{} block {} matches {}",
                        pou.name,
                        block.index,
                        matches.join("/")
                    ));
                }
            }
            unknown.insert(block.type_id);
        }
    }

    let mut not_allowed = BTreeSet::new();
    if let Some(platform) = platform {
        for pou in &dataset.document.pous {
            for block in &pou.blocks {
                if block.instance_of.is_some() || block.type_name.is_none() {
                    continue;
                }
                let id = u16::try_from(block.type_id).unwrap_or(u16::MAX);
                if !platform.blocks.contains_key(&id) {
                    not_allowed.insert(block.type_id);
                }
            }
        }
    }

    // Without a block library every numeric id would be "unresolved", which is
    // noise: `apu inspect` already reports that the library was skipped.
    if let Some(library) = library {
        dataset.checks.push(ApuCheck {
            name: "block_types".into(),
            status: if unknown.is_empty() {
                ApuCheckStatus::Pass
            } else {
                ApuCheckStatus::Warn
            },
            detail: if unknown.is_empty() {
                format!(
                    "all block type ids resolved against {} Dodef definitions and {} local function-block instances",
                    library.types.len(),
                    instance_counts.values().sum::<usize>()
                )
            } else {
                format!(
                    "unresolved block type ids: {}",
                    unknown
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
        });
    }
    if !instance_counts.is_empty() {
        dataset.checks.push(ApuCheck {
            name: "user_block_instances".into(),
            status: ApuCheckStatus::Pass,
            detail: instance_counts
                .iter()
                .map(|(name, count)| format!("{count} × {name}"))
                .collect::<Vec<_>>()
                .join(" · "),
        });
    }
    if !ambiguous.is_empty() {
        dataset.checks.push(ApuCheck {
            name: "user_block_instances".into(),
            status: ApuCheckStatus::Warn,
            detail: format!(
                "ambiguous pin signature: {}",
                ambiguous.iter().cloned().collect::<Vec<_>>().join("; ")
            ),
        });
    }
    if let Some(platform) = platform {
        dataset.checks.push(ApuCheck {
            name: "platform_blocks".into(),
            status: if not_allowed.is_empty() {
                ApuCheckStatus::Pass
            } else {
                ApuCheckStatus::Fail
            },
            detail: if not_allowed.is_empty() {
                format!(
                    "every block type is allowed on platform {}",
                    platform.platform
                )
            } else {
                format!(
                    "platform {} does not allow block type ids {}",
                    platform.platform,
                    not_allowed
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
        });
    }
}

fn count_section(pou: &ApuPou, kind: &str) -> usize {
    pou.variables
        .iter()
        .filter(|section| section.kind == kind)
        .map(|section| section.variables.len())
        .sum()
}

struct LoadedLibrary {
    report: ApuLibrary,
    blocks: ApuBlockLibrary,
    platform: Option<ApuPlatformBlocks>,
}

fn load_library(options: &ApuOptions) -> Result<Option<LoadedLibrary>> {
    let Some(system_dir) = options.system_dir.as_deref() else {
        return Ok(None);
    };
    let dodef_path = ["Dodef_0.sfb", "Dodef_1.sfb"]
        .iter()
        .map(|name| system_dir.join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            invalid(format!(
                "{} has no Dodef_0.sfb or Dodef_1.sfb",
                system_dir.display()
            ))
        })?;
    let blocks = library::parse_dodef(&fs::read(&dodef_path)?)?;
    let platform_number = options.platform.unwrap_or(DEFAULT_PLATFORM);
    let platform_file = format!("FBDPlat_{platform_number}.cnf");
    let platform_path = system_dir.join(&platform_file);
    let platform = if platform_path.is_file() {
        Some(library::parse_fbd_platform(&fs::read(&platform_path)?)?)
    } else {
        None
    };
    let report = ApuLibrary {
        system_dir: system_dir.to_path_buf(),
        dodef_file: dodef_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Dodef_0.sfb")
            .to_owned(),
        block_types: blocks.types.len(),
        platform: platform.as_ref().map(|platform| platform.platform),
        platform_file: platform.as_ref().map(|_| platform_file),
        platform_blocks: platform.as_ref().map(|platform| platform.blocks.len()),
    };
    Ok(Some(LoadedLibrary {
        report,
        blocks,
        platform,
    }))
}

/// Source blocks vs the compiled run-unit table: catches edits saved without a compile.
fn check_compiled_source(
    directory: &Path,
    document: &ApuDocument,
) -> (ApuCheck, Option<compiled::CompiledComparison>) {
    let skipped = |detail: &str| ApuCheck {
        name: "compiled_source".into(),
        status: ApuCheckStatus::Skipped,
        detail: detail.into(),
    };
    let Some(path) = directory
        .parent()
        .map(|p| p.join("rdb").join("structctl.db"))
        .filter(|p| p.is_file())
    else {
        return (skipped("no rdb/structctl.db next to this apu folder"), None);
    };
    if !document
        .pous
        .iter()
        .any(|p| p.kind == ApuPouKind::Program && !p.blocks.is_empty())
    {
        return (skipped("no program blocks"), None);
    }
    let compared = fs::read(&path).map_err(Error::from).and_then(|table| {
        let arith = read_maybe_encrypted(&directory.join(ARITH_FILE))?;
        compiled::compare(document, &arith, &table).map_err(|e| invalid(e.to_string()))
    });
    match compared {
        Ok(result) if result.differences.is_empty() => (
            ApuCheck {
                name: "compiled_source".into(),
                status: ApuCheckStatus::Pass,
                detail: format!(
                    "{} program blocks · {} constant/point pins · {} links match structctl.db",
                    result.blocks, result.pins, result.links
                ),
            },
            Some(result),
        ),
        Ok(result) => (
            ApuCheck {
                name: "compiled_source".into(),
                status: ApuCheckStatus::Fail,
                detail: format!(
                    "{} difference(s) between CtrlPrjSrc.iec and structctl.db — saved but not compiled? first: {}",
                    result.differences.len(),
                    result.differences.iter().take(3).cloned().collect::<Vec<_>>().join(" | ")
                ),
            },
            Some(result),
        ),
        Err(error) => (
            ApuCheck {
                name: "compiled_source".into(),
                status: ApuCheckStatus::Warn,
                detail: format!("not compared: {error}"),
            },
            None,
        ),
    }
}

fn read_control_structures(
    directory: &Path,
    checks: &mut Vec<ApuCheck>,
) -> Option<StructCtlHeader> {
    let path = directory.parent()?.join("rdb").join("structctl.db");
    if !path.is_file() {
        return None;
    }
    match fs::read(&path)
        .map_err(Error::from)
        .and_then(|bytes| artifacts::parse_structctl(&bytes))
    {
        Ok(header) => {
            checks.push(ApuCheck {
                name: "structctl".into(),
                status: ApuCheckStatus::Pass,
                detail: format!("{} records × {} bytes", header.count, header.record_bytes),
            });
            Some(header)
        }
        Err(error) => {
            checks.push(ApuCheck {
                name: "structctl".into(),
                status: ApuCheckStatus::Fail,
                detail: error.to_string(),
            });
            None
        }
    }
}

fn summarise(document: &ApuDocument) -> ApuSummary {
    let mut counts: BTreeMap<(u32, Option<String>, Option<String>), usize> = BTreeMap::new();
    let mut blocks = 0;
    let mut links = 0;
    let mut labels = 0;
    for pou in &document.pous {
        blocks += pou.blocks.len();
        links += pou.links.len();
        labels += pou.labels.len();
        for block in &pou.blocks {
            *counts
                .entry((
                    block.type_id,
                    block.type_name.clone(),
                    block.type_name_zh.clone(),
                ))
                .or_default() += 1;
        }
    }
    let mut block_types: Vec<ApuBlockTypeCount> = counts
        .into_iter()
        .map(|((id, name, name_zh), count)| ApuBlockTypeCount {
            id,
            name,
            name_zh,
            count,
        })
        .collect();
    block_types.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.id.cmp(&right.id))
            .then_with(|| left.name.cmp(&right.name))
    });
    ApuSummary {
        pous: document.pous.len(),
        programs: document
            .pous
            .iter()
            .filter(|pou| pou.kind == ApuPouKind::Program)
            .count(),
        function_blocks: document
            .pous
            .iter()
            .filter(|pou| pou.kind == ApuPouKind::FunctionBlock)
            .count(),
        blocks,
        links,
        labels,
        variables: document
            .pous
            .iter()
            .flat_map(|pou| pou.variables.iter())
            .map(|section| section.variables.len())
            .sum(),
        block_types,
    }
}

fn known_files(directory: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for name in std::iter::once(IEC_FILE)
        .chain(std::iter::once(ARITH_FILE))
        .chain(COMPILED_FILES)
    {
        if directory.join(name).is_file() {
            names.push(name.to_owned());
        }
    }
    if let Ok(entries) = fs::read_dir(directory) {
        let mut extra: Vec<String> = entries
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
            })
            .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
            .filter(|name| !names.contains(name) && !name.ends_with(".hash"))
            .collect();
        extra.sort();
        names.extend(extra);
    }
    names
}

fn inspect_file(directory: &Path, name: &str) -> Result<ApuFile> {
    let raw = fs::read(directory.join(name))?;
    let expected = read_sidecar(&directory.join(format!("{name}.hash")))?;
    let crc = crc32::ieee(&raw);
    Ok(ApuFile {
        name: name.to_owned(),
        bytes: raw.len() as u64,
        encrypted: raw.starts_with(&[0x43, 0x02]) || raw.starts_with(b"CRPTUWN1"),
        crc32: crc,
        expected_crc32: expected,
        crc32_ok: expected.map(|expected| crc == expected),
    })
}

fn read_sidecar(path: &Path) -> Result<Option<u32>> {
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(path)?;
    if bytes.len() != 4 {
        return Err(invalid(format!(
            "{} is {} bytes; a UWin APU hash sidecar is 4",
            path.display(),
            bytes.len()
        )));
    }
    Ok(Some(u32::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3],
    ])))
}

fn describe_head(head: &CompiledHead) -> String {
    let mut parts = Vec::new();
    if let Some(format) = &head.format {
        parts.push(format.clone());
    }
    if let Some(len) = head.declared_len {
        parts.push(format!("len {len}"));
    }
    if let Some(count) = head.arith_id_count {
        parts.push(format!("arith ids {count}"));
    }
    if let Some(count) = head.control_structures {
        parts.push(format!("control structures {count}"));
    }
    if let Some(cycle) = head.base_cycle_ms {
        parts.push(format!("base cycle {cycle} ms"));
    }
    if let Some(capacity) = head.fbd_capacity {
        parts.push(format!("FBD capacity 0x{capacity:X}"));
    }
    if parts.is_empty() {
        "recognised header".into()
    } else {
        parts.join(" · ")
    }
}

fn relative_label(root: &Path, directory: &Path) -> String {
    directory
        .strip_prefix(root)
        .unwrap_or(directory)
        .to_string_lossy()
        .replace('\\', "/")
}

fn context(label: &str, error: Error) -> Error {
    Error::InvalidArgument(format!("{label}: {error}"))
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidArgument(format!("invalid UWin APU project: {}", message.into()))
}
