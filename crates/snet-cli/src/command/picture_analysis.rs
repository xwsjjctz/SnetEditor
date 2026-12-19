//! Cross-picture surveys are local to one project. Only explicit report exports write a file.
use super::*;
use crate::args::picture_analysis::AnalysisCommand as Cmd;
use anyhow::{ensure, Context};
use serde_json::Value;
use snet_engineering::{
    index::ProjectIndex,
    picture_analysis::{self as analysis, Snapshot},
};

pub(super) fn save(path: &Path, ext: &str, report: &str) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|s| s.eq_ignore_ascii_case(ext)),
        "--out requires a new .{ext} file"
    );
    fs::File::create_new(path)
        .with_context(|| format!("cannot create {}", path.display()))?
        .write_all(report.as_bytes())?;
    Ok(())
}

fn emit(
    mut value: Value,
    scenes: &[Snapshot],
    warnings: Vec<String>,
    output: OutputFormat,
) -> Result<()> {
    ensure!(
        value.is_object(),
        "expected a structured picture analysis report"
    );
    value["schema_version"] = json!(1);
    value["coverage"] = json!({"pictures":scenes.len(),"objects":scenes.iter().map(|s|s.objects.len()).sum::<usize>(),
        "objects_with_warnings":scenes.iter().flat_map(|s|&s.objects).filter(|o|!o.warnings.is_empty()).count(),
        "warnings":warnings});
    diagnostics::emit(Ok(value), output)
}

pub(super) fn profile(project: &Path, system: Option<PathBuf>, output: OutputFormat) -> Result<()> {
    let (scenes, mut warnings) = analysis::survey(project, None)?;
    let system = system.or_else(snet_engineering::algorithms::model::default_system_dir);
    let tags: Vec<_> = match ProjectIndex::catalogs(project, system.as_deref()) {
        Ok(index) => {
            warnings.extend(index.warnings().iter().cloned());
            index.point_names().map(str::to_owned).collect()
        }
        Err(e) => {
            warnings.push(format!("point catalog unavailable: {e}"));
            Vec::new()
        }
    };
    emit(analysis::profile(&scenes, &tags), &scenes, warnings, output)
}

pub(super) fn run(command: Cmd, output: OutputFormat) -> Result<()> {
    let (root, key, parts) = match &command {
        Cmd::Layout {
            source,
            objects,
            mode,
        } => {
            use crate::args::picture_analysis::LayoutMode::*;
            use analysis::Arrangement::*;
            let vertical = matches!(mode, Top | CenterY | Bottom | DistributeY);
            let arrangement = match mode {
                Left | Top => Start,
                CenterX | CenterY => Center,
                Right | Bottom => End,
                DistributeX | DistributeY => Distribute,
            };
            let snapshot = Snapshot::load(&source.project, &source.picture)?;
            let plan = analysis::layout(&snapshot, objects, vertical, arrangement)?;
            return emit(plan, &[snapshot], Vec::new(), output);
        }
        Cmd::Diff {
            baseline,
            project,
            picture,
            out,
        } => {
            let before = Snapshot::load(baseline, picture)?;
            let after = Snapshot::load(project, picture)?;
            let (mut changes, html) = analysis::diff(&before, &after, out.is_some())?;
            if let Some(path) = out {
                save(path, "html", &html.context("missing visual diff")?)?;
                changes["output"] = json!(path);
            }
            changes["schema_version"] = json!(1);
            changes["picture"] = json!(picture);
            return diagnostics::emit(Ok(changes), output);
        }
        Cmd::Similar {
            project,
            picture,
            same_picture,
            ..
        } => (project, same_picture.then_some(picture.as_str()), true),
        Cmd::Patterns { templates, .. } | Cmd::Atlas { templates, .. } => (
            &templates.scope.project,
            templates.scope.picture.as_deref(),
            templates.include_parts,
        ),
        Cmd::Bindings {
            scope,
            include_parts,
            ..
        } => (&scope.project, scope.picture.as_deref(), *include_parts),
        Cmd::Conventions(scope) | Cmd::Devices(scope) => {
            (&scope.project, scope.picture.as_deref(), false)
        }
    };
    let (scenes, mut warnings) = analysis::survey(root, key)?;
    if matches!(command, Cmd::Conventions(_)) {
        return emit(analysis::conventions(&scenes), &scenes, warnings, output);
    }
    let mut patterns = analysis::patterns(&scenes, parts, &mut warnings)?;
    let mut report = match command {
        Cmd::Patterns {
            templates,
            examples,
        } => {
            let rows: Vec<_> = patterns
                .iter()
                .filter(|p| p.instances.len() >= templates.min_count.get())
                .map(|p| p.describe(&scenes, examples.get()))
                .collect();
            json!({"patterns":rows,"min_count":templates.min_count.get()})
        }
        Cmd::Atlas {
            templates,
            limit,
            out,
        } => {
            patterns.retain(|p| p.instances.len() >= templates.min_count.get());
            ensure!(
                !patterns.is_empty(),
                "no patterns in scope; try --min-count 1"
            );
            let count = patterns.len();
            patterns.truncate(limit.get());
            let svg = analysis::atlas(&scenes, &patterns)?;
            save(&out, "svg", &svg)?;
            let rows: Vec<_> = patterns.iter().map(|p| p.describe(&scenes, 1)).collect();
            json!({"patterns":rows,"omitted_patterns":count-patterns.len(),"output":out})
        }
        Cmd::Similar {
            picture, object, ..
        } => {
            let scene = scenes
                .iter()
                .position(|s| s.key == picture)
                .context("source picture not found or unreadable; use exact DataNN/name key")?;
            let mut matches = scenes[scene]
                .objects
                .iter()
                .enumerate()
                .filter(|(_, o)| o.id == Some(object));
            let (start, _) = matches.next().context("source instance ID not found")?;
            ensure!(
                matches.next().is_none(),
                "ambiguous source instance ID {object}"
            );
            let is_source = |i: &analysis::Instance| i.scene == scene && i.start == start;
            let pattern = patterns
                .iter()
                .find(|p| p.instances.iter().any(is_source))
                .context("source has no comparable geometry")?;
            let others: Vec<_> = pattern
                .instances
                .iter()
                .filter(|i| !is_source(i))
                .map(|i| i.describe(&scenes))
                .collect();
            json!({"pattern":pattern.id,"source":{"picture":picture,"id":object},"matches":others})
        }
        Cmd::Bindings { pattern, .. } => {
            let p = patterns
                .iter()
                .find(|p| p.id.eq_ignore_ascii_case(&pattern))
                .context("pattern not found; check --picture and --include-parts")?;
            analysis::bindings(&scenes, p)
        }
        Cmd::Devices(_) => analysis::devices(&scenes, &patterns),
        Cmd::Diff { .. } | Cmd::Layout { .. } | Cmd::Conventions(_) => unreachable!(),
    };
    report["match_basis"] = json!("normalized_geometry_only");
    report["include_parts"] = json!(parts);
    emit(report, &scenes, warnings, output)
}
