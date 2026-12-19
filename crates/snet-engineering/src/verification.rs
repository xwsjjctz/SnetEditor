//! Read-only post-edit checks. Select by the files actually changed, never by a requested operation.
use crate::{batch, comparison, index::ProjectIndex, integrity};
use serde_json::{json, Value};
use snet_apu::{analysis, ApuCheck, ApuReport};
use snet_protocol::project::parse_station_directory;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Scope {
    stations: BTreeSet<String>,
    all: bool,
    config: bool,
    audit: bool,
    sources: BTreeSet<String>,
}

impl Scope {
    fn from_files(files: &[Value]) -> Self {
        let mut scope = Self::default();
        for file in files {
            let path = file["path"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if path.ends_with(".hash") || path.ends_with("_c.db") {
                continue; // Always checked by integrity, no change to control logic.
            }
            if path == "projectcfg.cfg" {
                scope.config = true;
                scope.audit = true;
            }
            let Some((station, name)) = path.split_once('/') else {
                continue;
            };
            let apu = name.starts_with("apu/");
            let points = name.starts_with("rdb/");
            let hardware = matches!(name, "cfg/designio.cfg" | "cfg/stnlinksf.cfg");
            scope.audit |=
                apu || points || hardware || name.starts_with("pic/") || name.starts_with("his/");
            if apu || points || hardware {
                if matches!(name, "apu/ctrlprjsrc.iec" | "apu/arithid.def")
                    && file["change"] != "removed"
                {
                    scope.sources.insert(station.into());
                }
                scope.all |= station == "cfg";
                scope.stations.insert(station.into());
            }
        }
        scope
    }
}

#[derive(Default)]
struct Checks {
    rows: Vec<Value>,
}

impl Checks {
    fn add(&mut self, kind: &str, status: &str, detail: impl serde::Serialize) {
        self.rows
            .push(json!({"kind":kind,"status":status,"detail":detail}));
    }

    fn finish(self, files: &[Value]) -> Value {
        let status = ["fail", "pending", "warn", "skipped"]
            .into_iter()
            .find(|status| self.rows.iter().any(|row| row["status"] == *status))
            .unwrap_or("pass");
        json!({"schema_version":1,"status":status,"changed_files":files.len(),"checks":self.rows})
    }
}

/// Recheck a copy against its original. Without a baseline all files are treated as new.
pub fn verify(before: Option<&Path>, root: &Path, system: Option<&Path>) -> Result<Value, String> {
    let original = before.map(batch::snapshot).transpose()?.unwrap_or_default();
    let updated = batch::snapshot(root)?;
    let files = batch::file_changes(&original, &updated);
    let prior = before
        .map(|p| integrity::inspect(p, system, &original))
        .transpose()?;
    let after = integrity::inspect(root, system, &updated)?;
    let diff = if root.join("ProjectCfg.cfg").is_file() {
        comparison::compare_loaded(
            before.filter(|p| p.join("ProjectCfg.cfg").is_file()),
            root,
            system,
            prior.as_ref().and_then(|p| p.algorithms.as_ref().ok()),
            after.algorithms.as_ref().ok(),
        )?
    } else {
        Value::Null
    };
    Ok(check_changes(
        root,
        system,
        &files,
        prior.as_ref(),
        &after,
        &diff,
    ))
}

pub(crate) fn check_changes(
    root: &Path,
    system: Option<&Path>,
    files: &[Value],
    before: Option<&integrity::Inspection>,
    after: &integrity::Inspection,
    diff: &Value,
) -> Value {
    let mut checks = Checks::default();
    let scope = Scope::from_files(files);
    let mut checked = 0;
    let mut invalid = 0;
    for row in after.summary["checks"].as_array().into_iter().flatten() {
        if row["kind"] == "compiled_source" {
            continue;
        }
        if row["status"] == "pass" {
            checked += 1;
        }
        if row["status"] == "fail" {
            invalid += 1;
            let existed = before
                .and_then(|b| b.summary["issues"].as_array())
                .is_some_and(|v| v.contains(row));
            checks.add("checksum", if existed { "warn" } else { "fail" }, row);
        }
    }
    checks.add(
        "integrity",
        if invalid > 0 {
            "warn"
        } else if checked == 0 {
            "skipped"
        } else {
            "pass"
        },
        json!({"matched":checked,"invalid":invalid}),
    );
    if diff["new_unreadable"]
        .as_array()
        .is_some_and(|v| !v.is_empty())
    {
        checks.add(
            "parse",
            "fail",
            json!({"unreadable":diff["new_unreadable"],"warnings":diff["warnings"]}),
        );
    } else if !diff.is_null() {
        checks.add("parse", "pass", "no new unreadable project sections");
    }
    if diff["counts"].is_null() {
        checks.add("diff", "skipped", "no comparable baseline");
    } else {
        let warnings = &diff["warnings"];
        let status = if warnings.as_array().is_some_and(|v| !v.is_empty()) {
            "warn"
        } else {
            "pass"
        };
        checks.add(
            "diff",
            status,
            json!({"counts":diff["counts"],"warnings":warnings}),
        );
    }
    if files.is_empty() {
        checks.add("changes", "skipped", "no changed files");
    }
    if scope.config {
        if diff.is_null() {
            checks.add("configuration", "fail", "missing ProjectCfg.cfg");
        } else if snet_protocol::parse_project_directory(root, None).is_err() {
            checks.add(
                "project_id",
                "skipped",
                "no readable, populated point table for ID scan",
            );
        } else {
            match snet_protocol::project_station::scan_project_id(root) {
                Ok(scan) => {
                    let id = crate::project::load::project_id_row(&scan);
                    checks.add("project_id", id.status.label(), id.detail);
                }
                Err(e) => checks.add("project_id", "fail", e.to_string()),
            }
        }
    }
    if scope.audit {
        match ProjectIndex::build(root, system).and_then(|index| index.audit(None, None)) {
            Ok(report) => {
                let incomplete = report["coverage"]["warnings"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty());
                let status = if incomplete || report["issue_count"] != 0 {
                    "warn"
                } else {
                    "pass"
                };
                checks.add("audit", status, report);
            }
            Err(e) => checks.add(
                "audit",
                "skipped",
                e.replace(&*root.to_string_lossy(), "<project>"),
            ),
        }
    }
    if !scope.stations.is_empty() {
        let tests = std::env::var_os("SNET_APU_TEST_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from);
        if comparison::has_apu(root) {
            match &after.algorithms {
                Ok(report) => check_algorithms(
                    root,
                    report,
                    before.and_then(|b| b.algorithms.as_ref().ok()),
                    &scope,
                    tests.as_deref(),
                    &mut checks,
                ),
                Err(e) => checks.add(
                    "apu",
                    "fail",
                    e.replace(&*root.to_string_lossy(), "<project>"),
                ),
            }
        } else {
            checks.add("apu", "skipped", "no algorithm source");
        }
    }
    if before.is_some() && !scope.sources.is_empty() {
        checks.add(
            "vendor_compile",
            "pending",
            "Source changed. Compile and review in the UWin editor.",
        );
    }
    checks.finish(files)
}

fn check_status(c: &ApuCheck, previous: &[ApuCheck]) -> &'static str {
    if c.status.label() == "fail"
        && previous
            .iter()
            .any(|p| p.name == c.name && p.status == c.status && p.detail == c.detail)
    {
        "warn"
    } else {
        c.status.label()
    }
}

/// Packed indices are local to each station, even when the same tag occurs elsewhere.
pub fn station_tags(root: &Path, station: &str) -> anyhow::Result<analysis::TagMap> {
    let number = station
        .strip_prefix("Data")
        .and_then(|v| v.parse::<u8>().ok())
        .and_then(|n| n.checked_sub(1))
        .ok_or_else(|| anyhow::anyhow!("invalid station {station}"))?;
    let catalog = parse_station_directory(root, number, None)?;
    let mut tags = analysis::TagMap::new();
    for p in catalog.points {
        let id = u32::from(p.packed_index);
        let old = tags.insert(
            id,
            analysis::TagInfo {
                tag: p.tag,
                comment: p.comment.unwrap_or_default(),
                engineering_low: p.engineering_low,
                engineering_high: p.engineering_high,
            },
        );
        anyhow::ensure!(old.is_none(), "duplicate station point index #{id}");
    }
    Ok(tags)
}

fn check_algorithms(
    root: &Path,
    report: &ApuReport,
    prior: Option<&ApuReport>,
    scope: &Scope,
    tests: Option<&Path>,
    checks: &mut Checks,
) {
    for c in &report.checks {
        checks.add(
            &c.name,
            check_status(c, prior.map_or(&[], |p| &p.checks)),
            &c.detail,
        );
    }
    let mut selected = 0;
    for d in &report.datasets {
        let station = d.directory.split('/').next().unwrap_or_default();
        if !scope.all && !scope.stations.contains(&station.to_ascii_lowercase()) {
            continue;
        }
        selected += 1;
        let previous =
            prior.and_then(|p| p.datasets.iter().find(|old| old.directory == d.directory));
        for c in &d.checks {
            if c.name.starts_with("hash:") {
                continue;
            }
            let status = match (
                c.name.as_str(),
                check_status(c, previous.map_or(&[], |p| &p.checks)),
            ) {
                ("compiled_source", "fail")
                    if prior.is_some() && scope.sources.contains(&station.to_ascii_lowercase()) =>
                {
                    "pending"
                }
                (_, s) => s,
            };
            let detail = c.detail.replace(&*root.to_string_lossy(), "<project>");
            checks.add(
                &c.name,
                status,
                json!({
                    "station":station, "detail":detail, "observed":c.status
                }),
            );
        }
        let tags = station_tags(root, station).ok();
        let lint = analysis::lint(&d.document, tags.as_ref());
        let warned = lint.iter().any(|l| l.severity == analysis::Severity::Warn);
        checks.add(
            "apu_lint",
            if warned { "warn" } else { "pass" },
            json!({"station":station,"with_points":tags.is_some(),"findings":lint}),
        );
        let Some(tests) = tests else {
            checks.add(
                "apu_test",
                "skipped",
                format!("{station}: SNET_APU_TEST_DIR not set"),
            );
            continue;
        };
        match suites(tests, station) {
            Err(e) => checks.add("apu_test", "fail", format!("{station}: {e}")),
            Ok(paths) if paths.is_empty() => {
                checks.add("apu_test", "skipped", format!("{station}: no test specs"))
            }
            Ok(paths) => {
                let tags = tags.unwrap_or_default();
                for path in paths {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    match snet_apu::spec::run_file(d, &tags, &path, None) {
                        Ok(mut outcomes) => {
                            for outcome in &mut outcomes {
                                if outcome.passed && outcome.checks == 0 {
                                    outcome.passed = false;
                                    outcome.failures.push("no assertions evaluated".into());
                                }
                            }
                            let pass = outcomes.iter().all(|o| o.passed);
                            checks.add(
                                "apu_test",
                                if pass { "pass" } else { "fail" },
                                json!({"station":station,"spec":name,"results":outcomes}),
                            );
                        }
                        Err(e) => {
                            let error = e.to_string().replace(&*path.to_string_lossy(), &name);
                            checks.add(
                                "apu_test",
                                "fail",
                                json!({
                                    "station":station, "spec":name, "error":error
                                }),
                            );
                        }
                    }
                }
            }
        }
    }
    if selected == 0 {
        checks.add("apu", "skipped", "no affected algorithm dataset");
    }
}

// Only read declarative scenarios from a trusted external suite directory.
fn suites(dir: &Path, station: &str) -> std::io::Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Err(std::io::Error::other("test directory not found"));
    }
    let subdir = dir.join(station);
    if !subdir.try_exists()? {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for file in fs::read_dir(subdir)? {
        let file = file?;
        let path = file.path();
        if file.file_type()?.is_file()
            && path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("json"))
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_history_and_sidecars_do_not_run_controller_tests() {
        for name in ["Data63/pic/Main.pic", "Data63/his/hdb.cfg"] {
            let scope = Scope::from_files(&[json!({"path":name})]);
            assert!(scope.audit && scope.stations.is_empty());
        }
        let scope = Scope::from_files(&[
            json!({"path":"Cfg/apu/CtrlPrjSrc.iec.hash"}),
            json!({"path":"Data01/rdb/base_c.db"}),
        ]);
        assert!(scope.stations.is_empty() && scope.sources.is_empty() && !scope.all);
    }

    #[test]
    fn local_changes_select_stations_and_shared_code_selects_all() {
        let scope = Scope::from_files(&[
            json!({"path":"Data01/Cfg/DesignIO.cfg"}),
            json!({"path":"Data01/rdb/base.db"}),
            json!({"path":"Data02/APU/CtrlPrjSrc.iec"}),
        ]);
        assert_eq!(
            scope.stations,
            BTreeSet::from(["data01".into(), "data02".into()])
        );
        assert_eq!(scope.sources, BTreeSet::from(["data02".into()]));
        assert!(!scope.all);
        let shared = Scope::from_files(&[json!({"path":"Cfg/apu/CtrlPrjSrc.iec"})]);
        assert!(shared.all && shared.audit);
    }
}
