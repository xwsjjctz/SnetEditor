//! Read-only engineering views. Exports are explicit, local and create-only.
use super::*;
use crate::{
    args::process::{
        KnowledgeCommand as K, PictureTools as P, ProcessCommand as C, TemplateCommand as T,
    },
    lifecycle::read_spec,
};
use anyhow::{ensure, Context};
use serde_json::Value;
use snet_engineering::{
    index::ProjectIndex,
    picture_analysis::{self as analysis, Snapshot},
};

fn export(project: &Path, path: &Path, extension: &str, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let root = project.canonicalize()?;
    // Check all ancestors using canonical filesystem paths (also covers directory links).
    ensure!(
        !parent.canonicalize()?.ancestors().any(|p| p == root),
        "--out must be outside the source project"
    );
    picture_analysis::save(path, extension, content)
}

fn emit(mut report: Value, output: OutputFormat) -> Result<()> {
    ensure!(report.is_object(), "invalid analysis report");
    report["schema_version"] = json!(1);
    diagnostics::emit(Ok(report), output)
}

pub(super) fn picture(cmd: P, output: OutputFormat) -> Result<()> {
    let mut report = match cmd {
        P::Topology { source, pipes } => {
            let scene = Snapshot::load(&source.project, &source.picture)?;
            analysis::topology(&scene, pipes.tolerance, pipes.include_plain)?
        }
        P::Clusters { source, radius } => {
            let scene = Snapshot::load(&source.project, &source.picture)?;
            analysis::clusters(&scene, radius)?
        }
        P::Preview {
            source,
            scenarios,
            out,
        } => {
            let scene = Snapshot::load(&source.project, &source.picture)?;
            let (mut report, html) = analysis::preview(&scene, &read_spec(&scenarios)?)?;
            if let Some(path) = out {
                export(&source.project, &path, "html", &html)?;
                report["output"] = json!(path);
            }
            report
        }
        P::Template(T::Extract {
            source,
            object,
            out,
        }) => {
            let scene = Snapshot::load(&source.project, &source.picture)?;
            let template = analysis::extract_template(&source.project, &scene, object)?;
            if let Some(path) = out {
                export(
                    &source.project,
                    &path,
                    "json",
                    &serde_json::to_string_pretty(&template)?,
                )?;
            }
            return diagnostics::emit(Ok(template), output);
        }
        P::Template(T::Plan {
            project,
            template,
            params,
        }) => {
            let template: Value = read_spec(&template)?;
            let picture = template["picture"]
                .as_str()
                .context("template has no picture key")?;
            let scene = Snapshot::load(&project, picture)?;
            analysis::plan_template(&project, &scene, &template, &read_spec(&params)?)?
        }
    };
    report["live_verified"] = json!(false);
    emit(report, output)
}

pub(super) fn run(command: C, output: OutputFormat) -> Result<()> {
    match command {
        C::Knowledge(K::Init { project, out }) => {
            let (scenes, warnings) = analysis::survey(&project, None)?;
            ensure!(
                warnings.is_empty(),
                "cannot initialize from an incomplete project: {}",
                warnings.join("; ")
            );
            let document = analysis::knowledge_seed(&project, &scenes)?;
            export(
                &project,
                &out,
                "json",
                &serde_json::to_string_pretty(&document)?,
            )?;
            emit(
                json!({"output":out,"pictures":scenes.len(),"confirmations":0}),
                output,
            )
        }
        C::Knowledge(K::Check { project, knowledge }) => {
            let (scenes, warnings) = analysis::survey(&project, None)?;
            let mut report = analysis::check_knowledge(&project, &scenes, &read_spec(&knowledge)?)?;
            let ok = report["rejected"].as_array().is_some_and(Vec::is_empty)
                && warnings.is_empty()
                && report["project"]["root_matches"] == true
                && report["project"]["project_cfg_matches"] == true;
            report["survey_warnings"] = json!(warnings);
            emit(report, output)?;
            ensure!(ok, "incomplete picture coverage or rejected confirmations");
            Ok(())
        }
        C::Graph {
            project,
            system_dir,
            picture,
            object,
            depth,
            no_candidates,
            pipes,
            radius,
            knowledge,
            out,
        } => {
            let (scenes, mut warnings) = analysis::survey(&project, None)?;
            let system =
                system_dir.or_else(snet_engineering::algorithms::model::default_system_dir);
            let index = ProjectIndex::build(&project, system.as_deref())
                .map_err(|e| warnings.push(format!("project index unavailable: {e}")))
                .ok();
            let document = knowledge.as_deref().map(read_spec::<Value>).transpose()?;
            let spatial = (!no_candidates).then_some(analysis::SpatialOptions {
                tolerance: pipes.tolerance,
                include_plain: pipes.include_plain,
                radius,
            });
            let focus = picture.as_deref().zip(object).map(|(p, id)| (p, id, depth));
            let mut report = analysis::graph(
                &scenes,
                index.as_ref(),
                spatial,
                document.as_ref().map(|d| (project.as_path(), d)),
                focus,
            )?;
            report["warnings"]
                .as_array_mut()
                .context("missing graph warnings")?
                .extend(warnings.into_iter().map(Value::String));
            if let Some(path) = out {
                export(&project, &path, "dot", &analysis::dot(&report)?)?;
                report["output"] = json!(path);
            }
            emit(report, output)
        }
    }
}
