//! Reading a project for the project page: its configuration and its health checks. This is file
//! work and runs on the background executor, never in `render`.

use super::ops::display_path;
use snet_apu::{ApuCheck, ApuCheckStatus, ApuFile, ApuOptions, ApuReport};
use snet_protocol::{
    project_config::ProjectConfig,
    project_files::plain_of,
    project_station::{scan_project_id, ProjectIdScanReport},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// One health check, as the page lists it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct HealthRow {
    pub name: String,
    pub status: ApuCheckStatus,
    pub detail: String,
}

/// Everything the project page shows about one project folder.
#[derive(Clone, Debug)]
pub struct ProjectSnapshot {
    /// Canonical folder.
    pub root: PathBuf,
    pub config: ProjectConfig,
    pub health: Vec<HealthRow>,
}

impl ProjectSnapshot {
    /// The folder as the operator sees it.
    pub fn root_text(&self) -> String {
        display_path(&self.root)
    }

    /// Worst status of the health checks: the one line that answers "is it fine?".
    pub fn overall(&self) -> ApuCheckStatus {
        overall(&self.health)
    }
}

/// Read `root`. A folder without `ProjectCfg.cfg`, or one whose configuration cannot be read, is
/// an error; a failing check is a row, not an error.
pub fn load_snapshot(root: &Path) -> Result<ProjectSnapshot, String> {
    let root = root
        .canonicalize()
        .map_err(|error| format!("打不开 {}：{error}", root.display()))?;
    let cfg_path = root.join("ProjectCfg.cfg");
    if !cfg_path.is_file() {
        return Err(format!(
            "{} 不是 UWin 工程目录：找不到 ProjectCfg.cfg",
            display_path(&root)
        ));
    }
    let raw = fs::read(&cfg_path).map_err(|error| format!("读取 ProjectCfg.cfg 失败：{error}"))?;
    let plain = plain_of(&raw).map_err(|error| format!("ProjectCfg.cfg 无法解密：{error}"))?;
    let config = ProjectConfig::parse(&plain)
        .map_err(|error| format!("ProjectCfg.cfg 无法解析：{error}"))?;

    let mut health = Vec::new();
    match snet_apu::inspect_project(&root, &ApuOptions::default()) {
        Ok(report) => health.extend(apu_rows(&report)),
        Err(error) => health.push(HealthRow {
            name: "APU 检查".to_owned(),
            status: ApuCheckStatus::Skipped,
            detail: format!("没有可检查的算法程序：{error}"),
        }),
    }
    match scan_project_id(&root) {
        Ok(scan) => health.push(project_id_row(&scan)),
        Err(error) => health.push(HealthRow {
            name: "工程 ID 一致性".to_owned(),
            status: ApuCheckStatus::Fail,
            detail: format!("扫描失败：{error}"),
        }),
    }
    Ok(ProjectSnapshot {
        root,
        config,
        health,
    })
}

/// The rows of an APU inspection: its project-level checks, each dataset's checks, and one CRC
/// row per dataset (failures named, passes counted).
pub fn apu_rows(report: &ApuReport) -> Vec<HealthRow> {
    let mut rows: Vec<HealthRow> = report.checks.iter().map(row_of_check).collect();
    for dataset in &report.datasets {
        for check in &dataset.checks {
            rows.push(HealthRow {
                name: format!("{}：{}", dataset.directory, check.name),
                status: check.status,
                detail: check.detail.clone(),
            });
        }
        let crc: Vec<&ApuFile> = dataset
            .files
            .iter()
            .filter(|file| file.crc32_ok.is_some())
            .collect();
        if !crc.is_empty() {
            rows.push(crc_row(&dataset.directory, &crc));
        }
    }
    rows
}

fn row_of_check(check: &ApuCheck) -> HealthRow {
    HealthRow {
        name: check.name.clone(),
        status: check.status,
        detail: check.detail.clone(),
    }
}

/// CRC32 of the files that have a companion: pass when every one matches its record.
pub fn crc_row(directory: &str, files: &[&ApuFile]) -> HealthRow {
    let bad: Vec<&str> = files
        .iter()
        .filter(|file| file.crc32_ok == Some(false))
        .map(|file| file.name.as_str())
        .collect();
    let good = files.len() - bad.len();
    if bad.is_empty() {
        HealthRow {
            name: format!("{directory}：CRC32"),
            status: ApuCheckStatus::Pass,
            detail: format!("{good} 个文件的 CRC32 与记录一致"),
        }
    } else {
        HealthRow {
            name: format!("{directory}：CRC32"),
            status: ApuCheckStatus::Fail,
            detail: format!("与记录不一致：{}", bad.join("、")),
        }
    }
}

/// The project-ID check: every copy of the ID in the project must equal the project's own.
pub fn project_id_row(scan: &ProjectIdScanReport) -> HealthRow {
    let status = if scan.mismatches > 0 {
        ApuCheckStatus::Fail
    } else if scan.unclassified > 0 || !scan.unreadable.is_empty() {
        ApuCheckStatus::Warn
    } else {
        ApuCheckStatus::Pass
    };
    HealthRow {
        name: "工程 ID 一致性".to_owned(),
        status,
        detail: format!(
            "工程 ID {}；扫描 {} 个文件，{} 处 ID，不一致 {}，未识别 {}，不可读 {}",
            scan.project_id,
            scan.files_scanned,
            scan.occurrences.len(),
            scan.mismatches,
            scan.unclassified,
            scan.unreadable.len()
        ),
    }
}

/// Worst status of a list: fail beats warn, warn beats pass; skipped only when nothing ran.
pub fn overall(rows: &[HealthRow]) -> ApuCheckStatus {
    if rows.iter().any(|row| row.status == ApuCheckStatus::Fail) {
        ApuCheckStatus::Fail
    } else if rows.iter().any(|row| row.status == ApuCheckStatus::Warn) {
        ApuCheckStatus::Warn
    } else if rows.iter().any(|row| row.status == ApuCheckStatus::Pass) {
        ApuCheckStatus::Pass
    } else {
        ApuCheckStatus::Skipped
    }
}

/// Chinese label of a check status.
pub fn status_label(status: ApuCheckStatus) -> &'static str {
    match status {
        ApuCheckStatus::Pass => "通过",
        ApuCheckStatus::Warn => "警告",
        ApuCheckStatus::Fail => "失败",
        ApuCheckStatus::Skipped => "跳过",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::project_station::ProjectIdScanReport;

    fn scan(
        mismatches: usize,
        unclassified: usize,
        unreadable: Vec<String>,
    ) -> ProjectIdScanReport {
        ProjectIdScanReport {
            source: PathBuf::from("synthetic"),
            project_name: "synthetic".to_owned(),
            project_id: "0x0000000000000001".to_owned(),
            files_scanned: 12,
            occurrences: Vec::new(),
            mismatches,
            unclassified,
            unreadable,
        }
    }

    #[test]
    fn a_project_id_mismatch_fails_and_unknown_copies_only_warn() {
        assert_eq!(
            project_id_row(&scan(0, 0, Vec::new())).status,
            ApuCheckStatus::Pass
        );
        assert_eq!(
            project_id_row(&scan(0, 2, Vec::new())).status,
            ApuCheckStatus::Warn
        );
        assert_eq!(
            project_id_row(&scan(0, 0, vec!["x.bin".into()])).status,
            ApuCheckStatus::Warn
        );
        assert_eq!(
            project_id_row(&scan(1, 0, Vec::new())).status,
            ApuCheckStatus::Fail
        );
    }

    #[test]
    fn overall_is_the_worst_row() {
        let row = |status| HealthRow {
            name: String::new(),
            status,
            detail: String::new(),
        };
        assert_eq!(overall(&[]), ApuCheckStatus::Skipped);
        assert_eq!(
            overall(&[row(ApuCheckStatus::Pass), row(ApuCheckStatus::Skipped)]),
            ApuCheckStatus::Pass
        );
        assert_eq!(
            overall(&[row(ApuCheckStatus::Pass), row(ApuCheckStatus::Warn)]),
            ApuCheckStatus::Warn
        );
        assert_eq!(
            overall(&[row(ApuCheckStatus::Warn), row(ApuCheckStatus::Fail)]),
            ApuCheckStatus::Fail
        );
    }

    #[test]
    fn crc_row_names_only_the_failures() {
        let file = |name: &str, ok: Option<bool>| ApuFile {
            name: name.to_owned(),
            bytes: 1,
            encrypted: false,
            crc32: 0,
            expected_crc32: None,
            crc32_ok: ok,
        };
        let good = file("a.hash", Some(true));
        let bad = file("b.hash", Some(false));
        let pass = crc_row("Data01/apu", &[&good]);
        assert_eq!(pass.status, ApuCheckStatus::Pass);
        let fail = crc_row("Data01/apu", &[&good, &bad]);
        assert_eq!(fail.status, ApuCheckStatus::Fail);
        assert!(fail.detail.contains("b.hash") && !fail.detail.contains("a.hash"));
    }
}
