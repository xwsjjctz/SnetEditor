//! `snet pic props` / `snet pic project`: explain a picture's properties with the vendor names,
//! and list the operator-station picture project files (read-only).

use crate::output::{print_json, print_text_details, print_text_table, OutputFormat};
use anyhow::{bail, Context, Result};
use serde_json::json;
use snet_protocol::decode_project_file;
use snet_protocol::picture::{decode_picture_text, parse_picture, PictureObject};
use snet_protocol::picture_names::{all_objects, is_rendered, usage, PictureNames};
use snet_protocol::picture_project::{
    gallery_items, ini_entries, parse_pic_groups, parse_wtx, PicProject,
};
use snet_protocol::picture_runtime::{
    Action, ActionOp, AssignMethod, Event, Link, LinkRule, Param, ScriptType,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn read_picture(path: &Path) -> Result<snet_protocol::picture::Picture> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let text = decode_picture_text(&bytes).with_context(|| path.display().to_string())?;
    parse_picture(&text).with_context(|| path.display().to_string())
}

fn param_text(param: &Param) -> String {
    match param {
        Param::Text(text) => format!("{text:?}"),
        Param::Unknown { raw, .. } => raw.clone(),
        other => other.as_f64().map(|v| format!("{v}")).unwrap_or_default(),
    }
}

/// What an assignment writes, in words (`预设值 1`, `开关量对话框(清零/退出)` …).
fn assign_text(method: &AssignMethod) -> String {
    match method {
        AssignMethod::AnalogDialog {
            prompt,
            use_target_limits,
            low,
            high,
        } => {
            if *use_target_limits {
                format!("模拟量对话框({prompt}, 点量程)")
            } else {
                format!("模拟量对话框({prompt}, {low}~{high})")
            }
        }
        AssignMethod::DigitalDialog { text_on, text_off } => {
            format!("开关量对话框({text_on}=1 / {text_off}=0)")
        }
        AssignMethod::LegacySlider => "旧版滑杆".into(),
        AssignMethod::TextDialog { prompt } => format!("文本对话框({prompt})"),
        AssignMethod::Preset(v) => format!("预设值 {}", param_text(v)),
        AssignMethod::Add(v) => format!("加 {}", param_text(v)),
        AssignMethod::Sub(v) => format!("减 {}", param_text(v)),
        AssignMethod::Mul(v) => format!("乘 {}", param_text(v)),
        AssignMethod::Div(v) => format!("除 {}", param_text(v)),
        AssignMethod::And(v) => format!("与 {}", param_text(v)),
        AssignMethod::Or(v) => format!("或 {}", param_text(v)),
        AssignMethod::Xor(v) => format!("异或 {}", param_text(v)),
        AssignMethod::Not => "取反".into(),
        AssignMethod::Cycle { low, high } => format!("循环 {low}~{high}"),
        AssignMethod::EditBox { .. } => "编辑框直接赋值".into(),
        AssignMethod::SliderBlock { .. } => "滑动块赋值".into(),
    }
}

/// One action in words, without its delay or condition.
fn action_text(action: &Action) -> String {
    match &action.op {
        ActionOp::Assign {
            target,
            method,
            confirm,
        } => format!(
            "赋值 {target} ← {}{}",
            assign_text(method),
            if *confirm { "，二次确认" } else { "" }
        ),
        ActionOp::OpenPicture { name } => format!("打开画面 {name}"),
        ActionOp::ClosePicture { name, current } => {
            if *current {
                "关闭当前画面".into()
            } else {
                format!("关闭画面 {name}")
            }
        }
        ActionOp::OpenGalleryWindow { name, .. } => format!("打开图库实例窗口 {name}"),
        ActionOp::Logon { logoff, .. } => if *logoff { "退出登录" } else { "登录" }.into(),
        ActionOp::ExecProgram { file, args, .. } => format!("执行程序 {file} {args}"),
        ActionOp::RunScript { .. } => "执行脚本".into(),
        ActionOp::RunExpression { expression } => format!("执行简单表达式 {expression}"),
        ActionOp::PopupMessage { text, .. } => format!("提示框 {text}"),
        ActionOp::PopupVariable { .. } => "变量信息框".into(),
        ActionOp::Sound { code, .. } => format!("报警声音 ({code})"),
        ActionOp::Exit { mode } => format!("退出系统 (方式 {mode})"),
        ActionOp::SafetyOperation { .. } => "安全操作".into(),
        ActionOp::Other { code, .. } => format!("动作 {code}"),
    }
}

/// Short name of an event kind (`LeftDown` …).
fn event_text(event: &Event) -> String {
    format!("{:?}", event.kind)
}

fn link_text(link: &Link) -> String {
    let source = match link.script_type {
        ScriptType::SinglePoint => "单点",
        ScriptType::Script => "脚本",
        ScriptType::SimpleExpression => "简单表达式",
        ScriptType::Unknown(_) => "?",
    };
    let rule = match &link.rule {
        LinkRule::Direct => "直接".to_owned(),
        LinkRule::Linear {
            src_min,
            src_max,
            dst_min,
            dst_max,
        } => format!("线性 {src_min}~{src_max} → {dst_min}~{dst_max}"),
        LinkRule::Table { entries, .. } => format!("查表 {} 行", entries.len()),
        LinkRule::Format { template, .. } if !template.is_empty() => format!("格式 {template:?}"),
        LinkRule::Format { .. } => "数值格式".into(),
        LinkRule::DateTime { format, .. } => format!("时间格式 {format}"),
        LinkRule::Other(code) => format!("规则 {code}"),
    };
    format!(
        "[{source}] {} → {rule}",
        link.expression.replace(['\r', '\n'], " ")
    )
}

fn short(values: &[String], names: Option<&PictureNames>, id: u32) -> String {
    values
        .iter()
        .map(|v| match names.and_then(|n| n.enum_value(id, v)) {
            Some(name) => format!("{v}={name}"),
            None if v.chars().count() > 24 => {
                format!("{}…", v.chars().take(24).collect::<String>())
            }
            None => v.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn pic_props(
    picture: &Path,
    system_dir: Option<&Path>,
    object: Option<&str>,
    output: OutputFormat,
) -> Result<()> {
    let parsed = read_picture(picture)?;
    let names = system_dir.map(PictureNames::load).transpose()?;
    let names = names.as_ref();
    if let Some(wanted) = object {
        return object_props(&parsed, wanted, names, output);
    }
    let usage = usage(&parsed);
    let prop_name = |class: u32, id: u32| {
        if class != 7 {
            return format!("class {class}");
        }
        names
            .and_then(|n| n.property(id))
            .map(str::to_owned)
            .unwrap_or_default()
    };
    match output {
        OutputFormat::Json => print_json(&json!({
            "actions": action_summary(&parsed).into_iter().map(|((event, action, delay), count)| json!({
                "event": event, "action": action, "delay": delay, "count": count,
            })).collect::<Vec<_>>(),
            "usage": usage,
            "property_names": usage.properties.iter().map(|p| prop_name(p.class, p.id)).collect::<Vec<_>>(),
        })),
        OutputFormat::Text => {
            print_text_details([
                ("objects", usage.objects.to_string()),
                ("properties in use", usage.properties.len().to_string()),
                (
                    "not drawn by snet pic render",
                    usage
                        .properties
                        .iter()
                        .filter(|p| p.class == 7 && !p.rendered)
                        .count()
                        .to_string(),
                ),
            ]);
            print_text_table(
                &["kind", "vendor name", "objects"],
                usage.kinds.iter().map(|(kind, count)| {
                    vec![
                        kind.to_string(),
                        names
                            .and_then(|n| n.kind(*kind))
                            .unwrap_or_default()
                            .to_owned(),
                        count.to_string(),
                    ]
                }),
            );
            // Vertex ids (≥1000) collapse into one row.
            let mut rows = Vec::new();
            let mut vertices = (0usize, 0usize);
            for p in &usage.properties {
                if p.class == 7 && p.id >= 1000 {
                    vertices.0 += 1;
                    vertices.1 += p.objects;
                    continue;
                }
                rows.push(vec![
                    format!("{}:{}", p.class, p.id),
                    p.group
                        .map(|g| {
                            names
                                .and_then(|n| n.group(g))
                                .map_or_else(|| g.to_string(), str::to_owned)
                        })
                        .unwrap_or_default(),
                    prop_name(p.class, p.id),
                    p.objects.to_string(),
                    if p.linked > 0 {
                        p.linked.to_string()
                    } else {
                        String::new()
                    },
                    short(&p.values, names, p.id),
                    if p.class != 7 {
                        String::new()
                    } else if p.rendered {
                        "yes".into()
                    } else {
                        "no".into()
                    },
                ]);
            }
            if vertices.0 > 0 {
                rows.push(vec![
                    "7:1000+".into(),
                    String::new(),
                    "顶点坐标（snet）".into(),
                    vertices.1.to_string(),
                    String::new(),
                    format!("{} distinct ids", vertices.0),
                    "yes".into(),
                ]);
            }
            print_text_table(
                &[
                    "prop", "group", "name", "objects", "linked", "values", "drawn",
                ],
                rows,
            );
            if !usage.actions.is_empty() {
                print_text_table(
                    &["action", "vendor name", "stored name", "count"],
                    usage.actions.iter().map(|(id, (stored, count))| {
                        vec![
                            id.to_string(),
                            names
                                .and_then(|n| n.action(*id))
                                .unwrap_or_default()
                                .to_owned(),
                            stored.clone(),
                            count.to_string(),
                        ]
                    }),
                );
            }
            if !usage.events.is_empty() {
                print_text_table(
                    &["event header (raw)", "count"],
                    usage
                        .events
                        .iter()
                        .map(|(k, v)| vec![k.clone(), v.to_string()]),
                );
            }
            let summary = action_summary(&parsed);
            if !summary.is_empty() {
                print_text_table(
                    &["event", "action (decoded)", "delay", "count"],
                    summary.into_iter().map(|((event, action, delay), count)| {
                        vec![event, action, delay, count.to_string()]
                    }),
                );
                println!("delay: 50 ms per unit, at most 100 (5 s); the first action's delay is ignored. Per object: --object <name>");
            }
            if names.is_none() {
                println!(
                    "names: pass --system-dir <UWin>\\System for the vendor property/type names"
                );
            }
            Ok(())
        }
    }
}

fn object_props(
    picture: &snet_protocol::picture::Picture,
    wanted: &str,
    names: Option<&PictureNames>,
    output: OutputFormat,
) -> Result<()> {
    let wanted_lower = wanted.to_lowercase();
    let matches: Vec<&PictureObject> = all_objects(picture)
        .into_iter()
        .filter(|o| {
            o.value(191)
                .is_some_and(|n| n.trim_matches('"').to_lowercase().contains(&wanted_lower))
                || o.instance_id().map(|id| id.to_string()).as_deref() == Some(wanted)
        })
        .collect();
    if matches.is_empty() {
        bail!("no object whose name (7:191) contains {wanted:?} or whose id (7:192) is {wanted}");
    }
    let rows: Vec<serde_json::Value> = matches
        .iter()
        .map(|o| {
            json!({
                "name": o.value(191).map(|n| n.trim_matches('"').to_owned()),
                "kind": o.kind,
                "kind_name": names.and_then(|n| n.kind(o.kind)),
                "events": o.typed_events().iter().map(|e| json!({
                    "event": event_text(e),
                    "actions": e.actions.iter().map(|a| json!({
                        "code": a.code,
                        "action": action_text(a),
                        "delay_ms": a.delay_ms(),
                        "condition": a.condition,
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "properties": o.props.iter().map(|p| {
                    let value = p.fields.last().cloned().unwrap_or_default();
                    json!({
                        "prop": format!("{}:{}", p.class, p.id),
                        "name": if p.class == 7 { names.and_then(|n| n.property(p.id)) } else { None },
                        "value": value,
                        "value_name": names.and_then(|n| n.enum_value(p.id, &value)),
                        "links": p.typed_links().iter().map(link_text).collect::<Vec<_>>(),
                        "drawn": p.class == 7 && is_rendered(p.id),
                    })
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    match output {
        OutputFormat::Json => print_json(&rows),
        OutputFormat::Text => {
            for row in &rows {
                println!(
                    "{} (kind {} {})",
                    row["name"].as_str().unwrap_or("?"),
                    row["kind"],
                    row["kind_name"].as_str().unwrap_or("")
                );
                print_text_table(
                    &["prop", "name", "value", "link", "drawn"],
                    row["properties"].as_array().into_iter().flatten().map(|p| {
                        let value = p["value"].as_str().unwrap_or("").to_owned();
                        vec![
                            p["prop"].as_str().unwrap_or("").to_owned(),
                            p["name"].as_str().unwrap_or("").to_owned(),
                            match p["value_name"].as_str() {
                                Some(name) => format!("{value} ({name})"),
                                None => value,
                            },
                            p["links"]
                                .as_array()
                                .map(|l| {
                                    l.iter()
                                        .filter_map(|x| x.as_str())
                                        .collect::<Vec<_>>()
                                        .join(" ; ")
                                })
                                .unwrap_or_default(),
                            if p["drawn"].as_bool() == Some(true) {
                                "yes".into()
                            } else {
                                String::new()
                            },
                        ]
                    }),
                );
                let events = row["events"].as_array().cloned().unwrap_or_default();
                if !events.is_empty() {
                    print_text_table(
                        &["event", "#", "action", "delay ms", "condition"],
                        events.iter().flat_map(|e| {
                            let event = e["event"].as_str().unwrap_or("").to_owned();
                            e["actions"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .enumerate()
                                .map(move |(i, a)| {
                                    vec![
                                        if i == 0 { event.clone() } else { String::new() },
                                        (i + 1).to_string(),
                                        a["action"].as_str().unwrap_or("").to_owned(),
                                        a["delay_ms"].to_string(),
                                        a["condition"].as_str().unwrap_or("").to_owned(),
                                    ]
                                })
                        }),
                    );
                }
            }
            Ok(())
        }
    }
}

/// Every action of every object, grouped by (event, decoded action, delay) with counts.
/// Targets are kept, so the table shows which points the buttons write.
fn action_summary(
    picture: &snet_protocol::picture::Picture,
) -> Vec<((String, String, String), usize)> {
    let mut counts: std::collections::BTreeMap<(String, String, String), usize> =
        std::collections::BTreeMap::new();
    for object in all_objects(picture) {
        for event in object.typed_events() {
            for (i, action) in event.actions.iter().enumerate() {
                let delay = if i == 0 || action.delay_ms() == 0 {
                    String::new()
                } else {
                    format!("{} ms", action.delay_ms())
                };
                *counts
                    .entry((event_text(&event), action_text(action), delay))
                    .or_default() += 1;
            }
        }
    }
    counts.into_iter().collect()
}

fn read_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let plain = if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        decode_project_file(&bytes)?
    } else {
        bytes
    };
    Ok(snet_protocol::picture_project::decode_gbk(&plain))
}

/// `DataNN/pic` folders of the project, or the one named by `--data`.
pub(crate) fn pic_dir(project: &Path, data: Option<&str>) -> Result<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(project).with_context(|| format!("reading {}", project.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = entry.path().join("pic");
        if name.starts_with("Data") && dir.join("PicProject.cfg").is_file() {
            found.push((name, dir));
        }
    }
    found.sort();
    match data {
        Some(wanted) => found
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .map(|(_, dir)| dir)
            .with_context(|| format!("{wanted}/pic/PicProject.cfg not found")),
        None => match found.len() {
            0 => bail!("no DataNN/pic/PicProject.cfg in {}", project.display()),
            1 => Ok(found.remove(0).1),
            _ => bail!(
                "several picture folders ({}); pick one with --data",
                found
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
    }
}

pub fn pic_project(
    project: &Path,
    data: Option<&str>,
    gallery: bool,
    output: OutputFormat,
) -> Result<()> {
    let dir = pic_dir(project, data)?;
    let pic_project = PicProject::parse(&read_text(&dir.join("PicProject.cfg"))?);
    let groups = match dir.join("PicGroup.cfg") {
        path if path.is_file() => parse_pic_groups(&read_text(&path)?),
        _ => Vec::new(),
    };
    let mut templates = Vec::new();
    let mut ini = Vec::new();
    let mut libraries = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if name.to_ascii_lowercase().ends_with(".wtx") {
            templates.push((name, parse_wtx(&fs::read(&path)?)));
        } else if [
            "keyboard.cfg",
            "AutoRunPrg.cfg",
            "MakerSetting.cfg",
            "PicScript.cfg",
        ]
        .iter()
        .any(|f| f.eq_ignore_ascii_case(&name))
        {
            let text = read_text(&path)?;
            ini.push((name, fs::metadata(&path)?.len(), ini_entries(&text)));
        }
    }
    templates.sort_by(|a, b| a.0.cmp(&b.0));
    ini.sort_by(|a, b| a.0.cmp(&b.0));
    let gallery_root = dir.join("Gallery");
    if gallery_root.is_dir() {
        for group in fs::read_dir(&gallery_root)? {
            let group = group?.path();
            if !group.is_dir() {
                continue;
            }
            for file in fs::read_dir(&group)? {
                let path = file?.path();
                if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("glr"))
                {
                    let text = read_text(&path)?;
                    let items = gallery_items(&text).unwrap_or_default();
                    libraries.push((
                        path.strip_prefix(&dir)
                            .unwrap_or(&path)
                            .display()
                            .to_string(),
                        items,
                    ));
                }
            }
        }
    }
    libraries.sort_by(|a, b| a.0.cmp(&b.0));

    match output {
        OutputFormat::Json => print_json(&json!({
            "directory": dir,
            "pic_project": pic_project,
            "groups": groups,
            "window_templates": templates.iter().map(|(n, t)| json!({"file": n, "template": t})).collect::<Vec<_>>(),
            "settings": ini.iter().map(|(n, len, e)| json!({"file": n, "bytes": len, "entries": e})).collect::<Vec<_>>(),
            "galleries": libraries.iter().map(|(n, items)| json!({"file": n, "items": items})).collect::<Vec<_>>(),
        })),
        OutputFormat::Text => {
            print_text_details([
                ("picture folder", dir.display().to_string()),
                (
                    "startup picture",
                    pic_project.startup_picture.clone().unwrap_or_default(),
                ),
                ("main picture order", pic_project.order.join(", ")),
                (
                    "pictures",
                    groups
                        .iter()
                        .map(|g| g.pictures.len())
                        .sum::<usize>()
                        .to_string(),
                ),
            ]);
            print_text_table(
                &["group", "picture", "kind", "size", "id", "serial"],
                groups.iter().flat_map(|g| {
                    g.pictures.iter().map(move |p| {
                        vec![
                            g.name.clone(),
                            p.name.clone(),
                            match p.kind {
                                Some(0) => "main".into(),
                                Some(1) => "popup".into(),
                                Some(k) => k.to_string(),
                                None => String::new(),
                            },
                            match (p.width, p.height) {
                                (Some(w), Some(h)) => format!("{w}×{h}"),
                                _ => String::new(),
                            },
                            p.id.map(|i| i.to_string()).unwrap_or_default(),
                            p.serial.map(|i| i.to_string()).unwrap_or_default(),
                        ]
                    })
                }),
            );
            print_text_table(
                &["window template", "bytes", "content"],
                templates.iter().map(|(n, t)| {
                    vec![
                        n.clone(),
                        t.bytes.to_string(),
                        if t.empty {
                            "empty".into()
                        } else {
                            t.names.join(", ")
                        },
                    ]
                }),
            );
            print_text_table(
                &["settings file", "section", "key", "value"],
                ini.iter().flat_map(|(n, len, entries)| {
                    let mut rows: Vec<Vec<String>> = entries
                        .iter()
                        .map(|(s, k, v)| vec![n.clone(), s.clone(), k.clone(), v.clone()])
                        .collect();
                    if rows.is_empty() {
                        rows.push(vec![
                            n.clone(),
                            String::new(),
                            String::new(),
                            format!("({len} bytes, no entries)"),
                        ]);
                    }
                    rows
                }),
            );
            print_text_table(
                &["gallery library", "items", "first items"],
                libraries.iter().map(|(n, items)| {
                    vec![
                        n.clone(),
                        items.len().to_string(),
                        items
                            .iter()
                            .take(4)
                            .map(|i| i.name.clone())
                            .collect::<Vec<_>>()
                            .join(", "),
                    ]
                }),
            );
            if gallery {
                print_text_table(
                    &["gallery library", "item", "group", "size", "objects"],
                    libraries.iter().flat_map(|(n, items)| {
                        items.iter().map(move |i| {
                            vec![
                                n.clone(),
                                i.name.clone(),
                                i.group.clone(),
                                format!("{}×{}", i.width, i.height),
                                i.objects.to_string(),
                            ]
                        })
                    }),
                );
            }
            Ok(())
        }
    }
}

/// Item values given on the command line, matched case-insensitively (`TAG.ATTR`).
struct GivenValues(std::collections::HashMap<String, snet_protocol::expression::Value>);

impl snet_protocol::expression::ItemSource for GivenValues {
    fn value(
        &self,
        item: &snet_protocol::expression::ItemRef,
    ) -> Option<snet_protocol::expression::Value> {
        self.0.get(&item.key().to_uppercase()).cloned()
    }
}

/// `snet pic expr`: parse (and optionally evaluate) a picture expression. Read-only:
/// assignments inside the expression are reported, never performed.
pub fn pic_expr(
    expression: &str,
    script: bool,
    instance: Option<&str>,
    values: &[String],
    output: OutputFormat,
) -> Result<()> {
    use snet_protocol::expression::{parse, Dialect, EvalContext, Value};
    let dialect = if script {
        Dialect::Script
    } else {
        Dialect::Simple
    };
    let parsed = parse(expression, dialect).map_err(|e| anyhow::anyhow!("{e}"))?;
    let ctx = match instance {
        Some(tag) => EvalContext::with_instance(tag),
        None => EvalContext::default(),
    };
    let items: Vec<String> = {
        let mut seen = Vec::new();
        for item in parsed.items() {
            let name = match item.resolve(&ctx) {
                Ok(resolved) => resolved.key(),
                Err(_) => item.display_name(),
            };
            if !seen.contains(&name) {
                seen.push(name);
            }
        }
        seen
    };
    let mut given = std::collections::HashMap::new();
    for entry in values {
        let (item, value) = entry
            .split_once('=')
            .with_context(|| format!("--set wants ITEM=VALUE, got {entry:?}"))?;
        let item = item.trim();
        let key = match item.rsplit_once('.') {
            Some((tag, attr)) if !tag.is_empty() => format!("{tag}.{attr}"),
            _ => format!("{item}.AV"),
        }
        .to_uppercase();
        let value = value.trim();
        let value = if let Ok(v) = value.parse::<i64>() {
            Value::Int(v)
        } else if let Ok(v) = value.parse::<f64>() {
            Value::Double(v)
        } else {
            Value::Str(value.trim_matches('"').to_owned())
        };
        given.insert(key, value);
    }
    let evaluation = if values.is_empty() {
        None
    } else {
        Some(parsed.evaluate(&GivenValues(given), &ctx))
    };
    match output {
        OutputFormat::Json => print_json(&json!({
            "expression": expression,
            "dialect": if script { "script" } else { "simple" },
            "nodes": parsed.node_count(),
            "items": items,
            "value": evaluation.as_ref().and_then(|e| e.as_ref().ok()).map(|e| e.value.to_string()),
            "assignments": evaluation.as_ref().and_then(|e| e.as_ref().ok()).map(|e| e.assignments.iter().map(|a| json!({
                "item": a.item.key(), "value": a.value.to_string(),
            })).collect::<Vec<_>>()),
            "error": evaluation.as_ref().and_then(|e| e.as_ref().err()).map(|e| e.to_string()),
        })),
        OutputFormat::Text => {
            let mut details = vec![
                ("parse", format!("ok ({} nodes)", parsed.node_count())),
                ("items", items.join(", ")),
            ];
            match &evaluation {
                None => details.push(("value", "(give --set ITEM=VALUE to evaluate)".to_owned())),
                Some(Ok(result)) => {
                    details.push(("value", result.value.to_string()));
                    for assignment in &result.assignments {
                        details.push((
                            "would assign",
                            format!(
                                "{} = {} (not written)",
                                assignment.item.key(),
                                assignment.value
                            ),
                        ));
                    }
                }
                Some(Err(error)) => details.push(("error", error.to_string())),
            }
            print_text_details(details);
            Ok(())
        }
    }
}
