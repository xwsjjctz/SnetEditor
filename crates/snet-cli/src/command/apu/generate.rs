//! Build external, immutable-by-default suites. Only the caller selects output paths.
use super::*;
use anyhow::{ensure, Context};
use snet_apu::{sim::UnitOrder, spec::SpecContext, ApuPouKind};
use snet_engineering::verification::station_tags;
use std::collections::BTreeMap;

pub(super) fn generate_tests(
    directory: &Path,
    selected: Option<&str>,
    name: Option<&str>,
    system: Option<PathBuf>,
    max_cases: usize,
    out: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    ensure!((3..=128).contains(&max_cases), "--max-cases must be 3..128");
    let root = directory.canonicalize()?;
    let options = ApuOptions {
        system_dir: system.or_else(snet_engineering::algorithms::model::default_system_dir),
        platform: None,
    };
    let project = inspect_apu_project(&root, &options)?;
    let mut entries = vec![];
    let mut cases = 0;
    let mut suites = BTreeMap::new();
    for d in &project.datasets {
        let station = d.directory.split('/').next().unwrap_or_default();
        if station == "Cfg" || selected.is_some_and(|s| !s.eq_ignore_ascii_case(station)) {
            continue;
        }
        let tags = match station_tags(&root, station) {
            Ok(t) => t,
            Err(e) => {
                entries.push(json!({"station":station,"skipped":e.to_string()}));
                continue;
            }
        };
        let units = fs::read(d.source.join("ArithID.def"))
            .ok()
            .and_then(|b| UnitOrder::parse(&b).ok());
        let ctx = SpecContext {
            document: &d.document,
            tags: &tags,
            units: units.as_ref(),
            base_cycle_ms: d
                .document
                .configuration
                .as_ref()
                .map_or(0, |c| c.base_cycle_ms),
            defaults: vec![],
        };
        for (i, pou) in d.document.pous.iter().enumerate() {
            if pou.kind != ApuPouKind::Program
                || name.is_some_and(|n| !pou.name.eq_ignore_ascii_case(n))
            {
                continue;
            }
            match snet_apu::regression::generate(&ctx, station, pou, max_cases) {
                Ok(generated) => {
                    let path = format!("{station}/program-{:04}.json", i + 1);
                    let count = generated.spec["tests"].as_array().unwrap().len();
                    cases += count;
                    entries.push(json!({"station":station,"program":pou.name,"file":path,
                        "cases":count,"omitted":generated.omitted,"notes":generated.notes}));
                    suites.insert(path, serde_json::to_vec_pretty(&generated.spec)?);
                }
                Err(e) => entries
                    .push(json!({"station":station,"program":pou.name,"skipped":e.to_string()})),
            }
        }
    }
    let report = json!({"schema_version":1,"mode":if out.is_some() && cases>0 {"written"} else {"preview"},
        "scope":"isolated_program","max_cases_per_program":max_cases,
        "suites":suites.len(),"cases":cases,"programs":entries,"output":out});
    if let Some(out) = out.filter(|_| cases > 0) {
        suites.insert(
            "generation.json".to_string(),
            serde_json::to_vec_pretty(&report)?,
        );
        publish(&root, out, &suites)?;
    }
    diagnostics::emit(Ok(report), output)?;
    ensure!(
        cases > 0,
        "no eligible program; inspect station, program, point table and simulation notes"
    );
    Ok(())
}

fn publish(root: &Path, dir: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    let parent = dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .context("test directory parent must exist")?;
    ensure!(
        !parent.ancestors().any(|p| p == root
            || (cfg!(windows)
                && p.to_string_lossy()
                    .eq_ignore_ascii_case(&root.to_string_lossy()))),
        "test directory must be outside the project"
    );
    let dest = parent.join(dir.file_name().context("expected a new test directory")?);
    ensure!(
        !dest.try_exists()?,
        "test directory already exists; preserve the baseline and use a new name"
    );
    let stage = parent.join(format!(".snet-regression-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&stage)?;
    let result = (|| -> Result<()> {
        for (name, bytes) in files {
            let path = stage.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, bytes)?;
        }
        ensure!(!dest.try_exists()?, "test directory already exists");
        fs::rename(&stage, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}
