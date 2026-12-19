use super::*;
use crate::args::{AnalysisArgs, IndexSource};
use anyhow::Context;
use serde_json::Value;
use snet_engineering::{
    algorithms::model::default_system_dir, history_analysis::Options, index::ProjectIndex,
};

/// A capability is a public leaf command, not an authorization or a data coverage guarantee.
/// Use the executable's own clap tree so nested and flattened commands cannot drift.
fn capabilities() -> Vec<String> {
    use clap::CommandFactory;

    fn visit(command: &clap::Command, prefix: &str, out: &mut Vec<String>) {
        for child in command.get_subcommands() {
            if child.is_hide_set() || child.get_name() == "help" {
                continue;
            }
            let name = format!("{prefix}{}", child.get_name());
            if child.has_subcommands() {
                visit(child, &format!("{name}."), out);
            } else {
                out.push(name);
            }
        }
    }

    let mut names = Vec::new();
    visit(&crate::args::Cli::command(), "", &mut names);
    names.sort_unstable();
    names
}

pub fn version(json: bool, output: OutputFormat) -> Result<()> {
    let build = env!("SNET_BUILT").parse::<i64>()?;
    let info = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "commit": env!("SNET_COMMIT"),
        "built_at": chrono::DateTime::from_timestamp(build, 0),
        "schema_version": 1,
        "capabilities": capabilities(),
    });
    emit(Ok(info), if json { OutputFormat::Json } else { output })
}

pub fn load(source: &IndexSource) -> Result<ProjectIndex> {
    let system = source.system_dir.clone().or_else(default_system_dir);
    ProjectIndex::build(&source.project, system.as_deref()).map_err(anyhow::Error::msg)
}

pub fn emit(result: Result<Value, String>, output: OutputFormat) -> Result<()> {
    let value = result.map_err(anyhow::Error::msg)?;
    if matches!(output, OutputFormat::Json) {
        return print_json(&value);
    }
    if let Some(map) = value.as_object() {
        for (name, v) in map {
            match v {
                Value::Array(rows) => {
                    println!("{name} ({})", rows.len());
                    for r in rows {
                        println!("  {r}")
                    }
                }
                Value::String(s) => println!("{name}  {s}"),
                _ => println!("{name}  {v}"),
            }
        }
    }
    Ok(())
}

pub fn find(
    source: IndexSource,
    tag: String,
    picture: Option<String>,
    out: Option<PathBuf>,
    output: OutputFormat,
) -> Result<()> {
    let index = load(&source)?;
    let mut report = index
        .picture_report(
            &source.project,
            &tag,
            source.station,
            picture.as_deref(),
            out.is_some(),
        )
        .map_err(anyhow::Error::msg)?;
    if let Some(file) = out {
        if !file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
        {
            anyhow::bail!("--out requires a new SVG file")
        }
        let svg = report["svg"].take();
        let text = svg.as_str().context("missing SVG")?;
        fs::File::create_new(file)?.write_all(text.as_bytes())?;
        if let Some(map) = report.as_object_mut() {
            map.remove("svg");
        }
    }
    emit(Ok(report), output)
}

pub fn analyze(mode: &str, a: AnalysisArgs, output: OutputFormat) -> Result<()> {
    let opts = Options {
        station: a.source.station,
        mode: mode.into(),
        data: a.data,
        from: a
            .from
            .as_deref()
            .map(crate::history::parse_time)
            .transpose()?,
        to: a
            .to
            .as_deref()
            .map(crate::history::parse_time)
            .transpose()?,
        last: a.last,
        days: a.days,
        ..Default::default()
    };
    let system = a.source.system_dir.or_else(default_system_dir);
    let index =
        ProjectIndex::catalogs(&a.source.project, system.as_deref()).map_err(anyhow::Error::msg)?;
    emit(
        index.history(&a.source.project, &a.points, a.module, opts),
        output,
    )
}

pub fn window(args: &crate::args::DiagnosticWindow) -> Result<Options> {
    Ok(Options {
        data: args.data.clone(),
        station: args.source.station,
        from: args
            .from
            .as_deref()
            .map(crate::history::parse_time)
            .transpose()?,
        to: args
            .to
            .as_deref()
            .map(crate::history::parse_time)
            .transpose()?,
        last: args
            .last
            .clone()
            .or_else(|| args.from.is_none().then(|| "30m".into())),
        ..Options::default()
    })
}

pub fn plot(
    args: crate::args::DiagnosticWindow,
    points: Vec<String>,
    out: Option<PathBuf>,
    output: OutputFormat,
) -> Result<()> {
    let options = window(&args)?;
    let system = args.source.system_dir.or_else(default_system_dir);
    let root = &args.source.project;
    let index = ProjectIndex::catalogs(root, system.as_deref()).map_err(anyhow::Error::msg)?;
    let mut report = index
        .plot(root, &points, &options)
        .map_err(anyhow::Error::msg)?;
    if let Some(file) = out {
        if !file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("html"))
        {
            anyhow::bail!("--out must be a new .html file")
        }
        let html = snet_engineering::trend::html(&report).map_err(anyhow::Error::msg)?;
        fs::File::create_new(&file)?.write_all(html.as_bytes())?;
        report["out"] = json!(file);
        if matches!(output, OutputFormat::Text) {
            for row in report["series"].as_array_mut().into_iter().flatten() {
                row["points"] = json!(row["points"].as_array().map_or(0, Vec::len));
            }
        }
    }
    emit(Ok(report), output)
}
