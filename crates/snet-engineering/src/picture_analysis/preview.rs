//! Offline point-value preview for one picture. Nothing is measured or executed:
//! events, external programs, writes and arbitrary scripts are never run.

use super::{without_titles, Snapshot};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use snet_protocol::{
    picture::{kind_name, render_svg, PictureObject, PictureProp},
    picture_runtime::{Link, LinkRule, Param, ScriptType},
};
use std::collections::{HashMap, HashSet};

const MAX_SCENARIOS: usize = 32;
const MAX_POINTS: usize = 256;
const MAX_NAME_CHARS: usize = 80;
const MAX_POINT_KEY_CHARS: usize = 128;

struct ScenarioSpec {
    name: String,
    points: HashMap<String, f64>,
}

pub fn preview(scene: &Snapshot, spec: &Value) -> Result<(Value, String)> {
    let specs = parse_spec(spec)?;
    let (base_limitations, base_placeholders) = static_notes(scene);
    let mut scenarios = Vec::with_capacity(specs.len());
    let mut svgs = Vec::with_capacity(specs.len());
    for spec in specs {
        // Every scenario starts from its own clone of the source picture.
        let mut picture = scene.picture.clone();
        let mut applied = Vec::new();
        let mut unknown = Vec::new();
        for (index, root) in picture.roots.iter_mut().enumerate() {
            apply_links(
                root,
                &index.to_string(),
                &spec.points,
                &mut applied,
                &mut unknown,
            );
        }
        let svg = render_svg(&picture, &scene.dtx, None, &HashMap::new());
        svgs.push(without_titles(&svg));
        scenarios.push(json!({
            "name": spec.name,
            "simulated": true,
            "measured": false,
            "applied": applied,
            "unknown": unknown,
            "limitations": base_limitations.clone(),
            "placeholders": base_placeholders.clone(),
        }));
    }
    let report = json!({
        "picture": scene.key,
        "mode": "offline_simulation",
        "simulated": true,
        "measured": false,
        "notice": "离线推演，非现场实测；未执行事件、外部程序、写值或任意脚本",
        "scenarios": scenarios,
    });
    let html = render_html(&report, &svgs);
    Ok((report, html))
}

fn parse_spec(spec: &Value) -> Result<Vec<ScenarioSpec>> {
    let root = spec
        .as_object()
        .ok_or_else(|| anyhow!("spec must be a JSON object"))?;
    if let Some(key) = root.keys().find(|key| key.as_str() != "scenarios") {
        bail!("spec: unsupported field {key}");
    }
    let list = root
        .get("scenarios")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("spec.scenarios must be an array"))?;
    if list.is_empty() {
        bail!("spec.scenarios must not be empty");
    }
    if list.len() > MAX_SCENARIOS {
        bail!("spec.scenarios: at most {MAX_SCENARIOS} scenarios allowed");
    }
    let mut names = HashSet::new();
    let mut out = Vec::with_capacity(list.len());
    for (index, item) in list.iter().enumerate() {
        let object = item
            .as_object()
            .ok_or_else(|| anyhow!("scenarios[{index}] must be an object"))?;
        if let Some(key) = object
            .keys()
            .find(|key| !matches!(key.as_str(), "name" | "points"))
        {
            bail!("scenarios[{index}]: unsupported field {key}");
        }
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("scenarios[{index}].name must be a string"))?;
        if name.trim().is_empty() {
            bail!("scenarios[{index}].name must not be empty");
        }
        if name.chars().count() > MAX_NAME_CHARS {
            bail!("scenarios[{index}].name: at most {MAX_NAME_CHARS} characters allowed");
        }
        if name.chars().any(char::is_control) {
            bail!("scenarios[{index}].name must not contain control characters");
        }
        if !names.insert(name.to_owned()) {
            bail!("duplicate scenario name {name:?}");
        }
        let mut points = HashMap::new();
        match object.get("points") {
            None => {}
            Some(Value::Object(map)) => {
                if map.len() > MAX_POINTS {
                    bail!("scenarios[{index}].points: at most {MAX_POINTS} points allowed");
                }
                for (key, value) in map {
                    if key.trim().is_empty() {
                        bail!("scenarios[{index}].points: empty point name");
                    }
                    if key.chars().count() > MAX_POINT_KEY_CHARS {
                        bail!(
                            "scenarios[{index}].points: point name at most {MAX_POINT_KEY_CHARS} characters allowed"
                        );
                    }
                    if key.chars().any(char::is_control) {
                        bail!(
                            "scenarios[{index}].points: point name must not contain control characters"
                        );
                    }
                    let number = value.as_f64().ok_or_else(|| {
                        anyhow!("scenarios[{index}].points[{key:?}] must be a number")
                    })?;
                    if !number.is_finite() {
                        bail!("scenarios[{index}].points[{key:?}] must be finite");
                    }
                    points.insert(key.clone(), number);
                }
            }
            Some(_) => bail!("scenarios[{index}].points must be an object"),
        }
        out.push(ScenarioSpec {
            name: name.to_owned(),
            points,
        });
    }
    Ok(out)
}

fn static_notes(scene: &Snapshot) -> (Vec<Value>, Vec<Value>) {
    let mut limitations = Vec::new();
    let mut placeholders = Vec::new();
    for object in &scene.objects {
        if !object.events.is_empty() {
            limitations.push(json!({
                "path": object.path,
                "feature": "events",
                "count": object.events.len(),
                "reason": "events_not_executed",
            }));
        }
        for warning in &object.warnings {
            limitations.push(json!({
                "path": object.path,
                "feature": "scene_warning",
                "detail": warning,
            }));
        }
        match object.kind {
            104 => {
                let record_len = object.id.and_then(|id| scene.dtx.get(&id)).map(Vec::len);
                match record_len {
                    Some(208) => placeholders.push(json!({
                        "path": object.path,
                        "feature": "numeric_value_box",
                        "id": object.id,
                        "reason": "value_box_drawn_as_88.8_placeholder",
                    })),
                    Some(132) => limitations.push(json!({
                        "path": object.path,
                        "feature": "button",
                        "id": object.id,
                        "reason": "button_dtx_rendered_statically",
                    })),
                    Some(len) => placeholders.push(json!({
                        "path": object.path,
                        "feature": "special_widget",
                        "id": object.id,
                        "record_len": len,
                        "reason": "special_widget_placeholder",
                    })),
                    None => placeholders.push(json!({
                        "path": object.path,
                        "feature": "special_widget",
                        "id": object.id,
                        "reason": "special_widget_placeholder",
                    })),
                }
            }
            201 => placeholders.push(json!({
                "path": object.path,
                "feature": "system_control",
                "id": object.id,
                "reason": "system_control_placeholder",
            })),
            41 => limitations.push(json!({
                "path": object.path,
                "feature": "image",
                "reason": "external_gallery_not_loaded",
            })),
            kind if matches!(kind, 3 | 4) || kind_name(kind) == "other" => {
                limitations.push(json!({
                    "path": object.path,
                    "feature": "shape",
                    "shape": kind_name(kind),
                    "reason": "shape_not_rendered",
                }));
            }
            _ => {}
        }
    }
    (limitations, placeholders)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Number,
    Text,
}

enum Outcome {
    Number(f64),
    Text(String),
}

fn apply_links(
    object: &mut PictureObject,
    path: &str,
    points: &HashMap<String, f64>,
    applied: &mut Vec<Value>,
    unknown: &mut Vec<Value>,
) {
    let kind = object.kind;
    for prop in &mut object.props {
        if prop.links.is_empty() {
            continue;
        }
        let property = format!("{}:{}", prop.class, prop.id);
        let meaning = property_meaning(kind, prop.id);
        let links: Vec<Link> = prop.links.iter().map(|lines| Link::parse(lines)).collect();
        // Never substitute a supplied value for a script, even if its source
        // happens to be a key in the scenario. Multiple links have no known priority.
        let target = target(kind, prop);
        for link in &links {
            let reason = match link.script_type {
                ScriptType::Script => Some("script_not_executed"),
                ScriptType::SimpleExpression => Some("simple_expression_not_evaluated"),
                ScriptType::Unknown(_) => Some("unsupported_script_type"),
                _ if links.len() != 1 => Some("multiple_links"),
                _ if prop.class != 7 => Some("unsupported_property_class"),
                _ if target.is_none() => Some("unsupported_property"),
                _ if link.source_type != 0 => Some("source_type_not_supported"),
                _ if link.expression.trim().is_empty() => Some("empty_expression"),
                _ if !points.contains_key(link.expression.trim()) => Some("missing_point"),
                _ => None,
            };
            if let Some(reason) = reason {
                unknown.push(json!({"path":path,"property":property,"meaning":meaning,"reason":reason,
                    "expression":matches!(link.script_type,ScriptType::SinglePoint).then(||link.expression.trim())}));
                continue;
            }
            let first = link;
            let expression = first.expression.trim();
            let source = points[expression];
            let target = target.expect("checked property target");
            match eval_link(first, source, target) {
                Ok(Outcome::Number(value)) => {
                    set_prop_value(prop, number_field(value));
                    applied.push(json!({
                        "path": path,
                        "property": property,
                        "meaning": meaning,
                        "value": json_number(value),
                        "expression": expression,
                        "rule": rule_name(&first.rule),
                        "point_value": json_number(source),
                    }));
                }
                Ok(Outcome::Text(value)) => {
                    let quoted = format!("\"{value}\"");
                    set_prop_value(prop, quoted);
                    applied.push(json!({
                        "path": path,
                        "property": property,
                        "meaning": meaning,
                        "value": value,
                        "expression": expression,
                        "rule": rule_name(&first.rule),
                        "point_value": json_number(source),
                    }));
                }
                Err(reason) => unknown.push(json!({
                    "path": path,
                    "property": property,
                    "meaning": meaning,
                    "expression": expression,
                    "rule": rule_name(&first.rule),
                    "reason": reason,
                })),
            }
        }
    }
    for (index, child) in object.children.iter_mut().enumerate() {
        apply_links(child, &format!("{path}/{index}"), points, applied, unknown);
    }
}

fn target(kind: u32, prop: &PictureProp) -> Option<Target> {
    if kind == 31 && prop.id == 100 {
        return Some(Target::Text);
    }
    if matches!(prop.id, 71 | 72 | 100 | 101 | 191 | 192 | 310) {
        return None;
    }
    let known = matches!(
        prop.id,
        1 | 2
            | 3
            | 4
            | 5
            | 6
            | 16
            | 21
            | 22
            | 23
            | 24
            | 25
            | 28
            | 29
            | 40
            | 41
            | 42
            | 80
            | 81
            | 82
            | 83
            | 84
            | 85
            | 103
            | 105
            | 107
            | 108
            | 110
            | 117
            | 120
            | 135
            | 136
            | 138
    ) || (1000..=1510).contains(&prop.id);
    known.then_some(Target::Number)
}

fn eval_link(link: &Link, source: f64, target: Target) -> std::result::Result<Outcome, String> {
    match (&link.rule, target) {
        (LinkRule::Direct, Target::Number) => Ok(Outcome::Number(finite(source)?)),
        (LinkRule::Direct, Target::Text) => Ok(Outcome::Text(link.apply_text(source))),
        (
            LinkRule::Linear {
                src_min,
                src_max,
                dst_min,
                dst_max,
            },
            Target::Number,
        ) => {
            if src_min == src_max {
                return Err("zero_input_span".into());
            }
            if [src_min, src_max, dst_min, dst_max]
                .iter()
                .any(|value| !value.is_finite())
            {
                return Err("non_finite_rule".into());
            }
            let value = link
                .apply_number(source)
                .ok_or_else(|| "rule_not_numeric".to_owned())?;
            Ok(Outcome::Number(finite(value)?))
        }
        (LinkRule::Linear { .. }, Target::Text) => Err("rule_not_text".into()),
        (LinkRule::Table { entries, .. }, target) => {
            if entries.is_empty() {
                return Err("empty_table".into());
            }
            if entries
                .iter()
                .any(|entry| !entry.min.is_finite() || !entry.max.is_finite())
            {
                return Err("non_finite_rule".into());
            }
            let Some(entry) = link.matched_entry(source) else {
                return Err("no_matching_table_row".into());
            };
            if matches!(&entry.value, Param::Unknown { .. }) {
                return Err("unknown_table_value".into());
            }
            match target {
                Target::Number => {
                    let value = link
                        .apply_number(source)
                        .ok_or_else(|| "table_value_not_numeric".to_owned())?;
                    Ok(Outcome::Number(finite(value)?))
                }
                Target::Text => Ok(Outcome::Text(link.apply_text(source))),
            }
        }
        (LinkRule::Format { .. }, Target::Text) => Ok(Outcome::Text(link.apply_text(source))),
        (LinkRule::Format { .. }, Target::Number) => Err("rule_not_numeric".into()),
        (LinkRule::DateTime { .. }, _) => Err("datetime_not_evaluated".into()),
        (LinkRule::Other(_), _) => Err("unsupported_rule".into()),
    }
}

fn finite(value: f64) -> std::result::Result<f64, String> {
    value
        .is_finite()
        .then_some(value)
        .ok_or_else(|| "non_finite_result".into())
}

fn rule_name(rule: &LinkRule) -> &'static str {
    match rule {
        LinkRule::Direct => "direct",
        LinkRule::Linear { .. } => "linear",
        LinkRule::Table { .. } => "table",
        LinkRule::Format { .. } => "format",
        LinkRule::DateTime { .. } => "datetime",
        LinkRule::Other(_) => "other",
    }
}

fn property_meaning(kind: u32, id: u32) -> &'static str {
    match id {
        1 => "x",
        2 => "y",
        3 => "width",
        4 => "height",
        24 => "level_bar_ratio",
        25 => "level_bar_ratio_h",
        28 => "fill_color",
        29 => "bar_color",
        41 => "gradient_light",
        42 => "gradient_dark",
        80 => "line_style",
        81 => "line_width",
        84 => "line_color",
        85 => "line_highlight_color",
        100 if kind == 31 => "text",
        103 => "font_size",
        107 => "text_color",
        108 => "text_background",
        120 => "visible",
        138 => "border_shadow_color",
        _ => "property",
    }
}

fn set_prop_value(prop: &mut PictureProp, value: String) {
    if let Some(last) = prop.fields.last_mut() {
        *last = value;
    } else {
        prop.fields.push(value);
    }
}

fn number_field(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        (value as i64).to_string()
    } else {
        value.to_string()
    }
}

fn json_number(value: f64) -> Value {
    if value == 0.0 {
        return json!(0);
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

fn esc(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = "body{margin:0;background:#f2f6fa;color:#172d42;font:14px system-ui,sans-serif;padding:20px}\
h1{font-size:22px}h2{font-size:17px;margin:0 0 8px}.badge{display:inline-block;margin-left:8px;padding:2px 8px;\
border-radius:10px;background:#fff1d6;color:#8a5200;font-size:12px;font-weight:600;vertical-align:middle}\
.scenario{background:#fff;border:1px solid #dce7ef;border-radius:8px;padding:16px;margin:16px 0}\
iframe{width:100%;height:52vh;border:1px solid #dce7ef;background:#000;display:block;margin:8px 0}\
.cols{display:grid;grid-template-columns:repeat(auto-fit,minmax(240px,1fr));gap:12px}\
h3{font-size:14px;margin:10px 0 4px}ul{margin:0;padding-left:18px}li{overflow-wrap:anywhere}";

fn render_html(report: &Value, svgs: &[String]) -> String {
    let mut sections = String::new();
    for (index, scenario) in report["scenarios"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let name = scenario["name"].as_str().unwrap_or("");
        let frame = svgs.get(index).map_or_else(String::new, |svg| {
            let inner = format!(
                "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\"><style>body{{margin:0;background:#000}}svg{{width:100%;height:auto;display:block}}</style>{svg}"
            );
            esc(&inner)
        });
        let applied = list_items(scenario["applied"].as_array(), |item| {
            format!(
                "{} {} ({}) = {}",
                text_field(item, "path"),
                text_field(item, "property"),
                text_field(item, "meaning"),
                display_value(&item["value"])
            )
        });
        let unknown = list_items(scenario["unknown"].as_array(), |item| {
            format!(
                "{} {} expr={} : {}",
                text_field(item, "path"),
                text_field(item, "property"),
                text_field(item, "expression"),
                text_field(item, "reason")
            )
        });
        let limitations = list_items(scenario["limitations"].as_array(), |item| {
            format!(
                "{} {} : {}{}",
                text_field(item, "path"),
                text_field(item, "feature"),
                text_field(item, "reason"),
                optional_detail(item)
            )
        });
        let placeholders = list_items(scenario["placeholders"].as_array(), |item| {
            let id = item["id"]
                .as_u64()
                .map_or_else(|| "-".into(), |id| id.to_string());
            format!(
                "{} {} id={} : {}",
                text_field(item, "path"),
                text_field(item, "feature"),
                id,
                text_field(item, "reason")
            )
        });
        sections.push_str(&format!(
            r#"<section class="scenario"><h2>{} <span class="badge">离线推演 · 非实测</span></h2>
<iframe sandbox="" referrerpolicy="no-referrer" title="{}" srcdoc="{}"></iframe>
<div class="cols"><div><h3>已应用 ({})</h3>{}</div><div><h3>未知 / 未求值 ({})</h3>{}</div><div><h3>限制 ({})</h3>{}</div><div><h3>占位 ({})</h3>{}</div></div>
</section>"#,
            esc(name),
            esc(&format!("离线推演 {}", name)),
            frame,
            scenario["applied"].as_array().map_or(0, Vec::len),
            applied,
            scenario["unknown"].as_array().map_or(0, Vec::len),
            unknown,
            scenario["limitations"].as_array().map_or(0, Vec::len),
            limitations,
            scenario["placeholders"].as_array().map_or(0, Vec::len),
            placeholders,
        ));
    }
    format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>离线画面推演 · {key}</title><style>{STYLE}</style></head><body><h1>离线画面推演 <span class="badge">非实测</span></h1><p>画面 {key} · 离线推演，非现场实测；不执行事件、外部程序、写值或任意脚本。未求值的属性保留设计值，不能据此判断状态。</p>{sections}</body></html>"#,
        key = esc(report["picture"].as_str().unwrap_or("")),
    )
}

fn list_items(items: Option<&Vec<Value>>, render: impl Fn(&Value) -> String) -> String {
    let mut out = String::from("<ul>");
    match items {
        Some(items) if !items.is_empty() => {
            for item in items {
                out.push_str("<li>");
                out.push_str(&esc(&render(item)));
                out.push_str("</li>");
            }
        }
        _ => out.push_str("<li>无</li>"),
    }
    out.push_str("</ul>");
    out
}

fn text_field(item: &Value, key: &str) -> String {
    item[key].as_str().unwrap_or("").to_owned()
}

fn display_value(value: &Value) -> String {
    match value {
        Value::String(text) => format!("\"{text}\""),
        other => other.to_string(),
    }
}

fn optional_detail(item: &Value) -> String {
    let detail = item["detail"].as_str().unwrap_or("");
    if detail.is_empty() {
        String::new()
    } else {
        format!(" ({detail})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::picture::{parse_picture, Picture};

    fn prop(id: u32, value: &str) -> String {
        format!("<P>\n7  \n{id}\n1\n0\n0\n30\n0\n{value}\n</P>\n")
    }

    fn prop_link(id: u32, value: &str, link: &str) -> String {
        format!("<P>\n7  \n{id}\n1\n0\n0\n30\n0\n{value}\n{link}</P>\n")
    }

    fn object(kind: u32, props: &[String], children: &str, events: &str) -> String {
        let props = props.concat();
        let events = if events.is_empty() {
            String::new()
        } else {
            format!("{events}\n")
        };
        format!("<O>\n{kind}\n<Ps>\n{props}</Ps>\n<Es>\n{events}</Es>\n{children}</O>\n")
    }

    fn direct(expr: &str) -> String {
        format!("<L>\n5\n\"{expr}\"\n0\n0\n\"\"\n0\n</L>\n")
    }

    fn linear(expr: &str) -> String {
        format!("<L>\n5\n\"{expr}\"\n1\n0\n\"\"\n0\n<r_l>\n4\n0\n100\n10\n20\n</r_l>\n</L>\n")
    }

    fn number_table(expr: &str, rows: &[(i64, i64)]) -> String {
        let mut entries = String::new();
        for (key, value) in rows {
            entries.push_str(&format!("{key}\n{key}\n{value}\n"));
        }
        format!(
            "<L>\n5\n\"{expr}\"\n2\n0\n\"\"\n0\n<r_st>\n9\n1\n3\n{}\n{entries}</r_st>\n</L>\n",
            rows.len()
        )
    }

    fn text_table(expr: &str, rows: &[(i64, &str)]) -> String {
        let mut entries = String::new();
        for (key, value) in rows {
            entries.push_str(&format!("{key}\n{key}\n\"{value}\"\n"));
        }
        format!(
            "<L>\n5\n\"{expr}\"\n2\n0\n\"\"\n0\n<r_st>\n9\n1\n4\n{}\n{entries}</r_st>\n</L>\n",
            rows.len()
        )
    }

    fn scene() -> Snapshot {
        let color = object(
            11,
            &[
                prop(1, "10"),
                prop(2, "10"),
                prop(3, "40"),
                prop(4, "20"),
                prop_link(
                    28,
                    "16776960",
                    &number_table("M.AV", &[(0, 255), (1, 16711680)]),
                ),
            ],
            "",
            "<E>\n3\n1\n0\n0\n<As>\n<A>\n12\n9\n40\n\"login\"\n\"\"\n\"\"\n\"\"\n\"\"\n1\n3\n1\n0\n1\n</A>\n</As>\n</E>",
        );
        let label = object(
            31,
            &[
                prop(1, "10"),
                prop(2, "40"),
                prop(3, "120"),
                prop(4, "30"),
                prop_link(
                    100,
                    "\"设计\"",
                    &text_table("LANG.AV", &[(0, "中文"), (1, "English")]),
                ),
            ],
            "",
            "",
        );
        let hidden = object(
            11,
            &[
                prop(1, "10"),
                prop(2, "80"),
                prop(3, "40"),
                prop(4, "20"),
                prop(28, "65280"),
                prop_link(120, "0", &direct("VIS.P")),
            ],
            "",
            "",
        );
        let linear_text = object(
            31,
            &[
                prop(1, "10"),
                prop(2, "120"),
                prop(3, "120"),
                prop(4, "30"),
                prop(100, "\"线性\""),
                prop_link(103, "10", &linear("X.AV")),
            ],
            "",
            "",
        );
        let value_box = object(
            104,
            &[
                prop(1, "10"),
                prop(2, "160"),
                prop(3, "80"),
                prop(4, "30"),
                prop(192, "9"),
                prop(310, "11201"),
            ],
            "",
            "",
        );
        let root = object(
            1001,
            &[prop(3, "400"), prop(4, "300")],
            &object(
                101,
                &[prop(3, "400"), prop(4, "300")],
                &format!("{color}{label}{hidden}{linear_text}{value_box}"),
                "",
            ),
            "",
        );
        let picture: Picture = parse_picture(&root).unwrap();
        let mut dtx = HashMap::new();
        dtx.insert(9, vec![0u8; 208]);
        let objects = crate::picture_scene::extract(&picture, &dtx);
        Snapshot {
            key: "CS01".into(),
            picture,
            objects,
            dtx,
        }
    }

    fn applied<'a>(report: &'a Value, scenario: usize, property: &str) -> Vec<&'a Value> {
        report["scenarios"][scenario]["applied"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["property"] == property)
            .collect()
    }

    #[test]
    fn evaluates_colors_text_linear_and_visibility_without_mutating_source() {
        let source = scene();
        let source_picture = source.picture.clone();
        let source_objects = serde_json::to_value(&source.objects).unwrap();
        let spec = json!({"scenarios":[
            {"name":"Case A","points":{"M.AV":1.0,"LANG.AV":1.0,"VIS.P":1.0,"X.AV":50.0}},
            {"name":"Case B","points":{"M.AV":0.0,"LANG.AV":0.0,"VIS.P":0.0,"X.AV":0.0}}
        ]});
        let (report, html) = preview(&source, &spec).unwrap();

        assert_eq!(source.picture, source_picture);
        assert_eq!(
            serde_json::to_value(&source.objects).unwrap(),
            source_objects
        );
        assert_eq!(report["measured"], false);
        assert_eq!(report["simulated"], true);
        assert_eq!(report["scenarios"].as_array().unwrap().len(), 2);

        let a_fill = applied(&report, 0, "7:28");
        assert_eq!(a_fill.len(), 1);
        assert_eq!(a_fill[0]["value"], 16711680);
        let b_fill = applied(&report, 1, "7:28");
        assert_eq!(b_fill[0]["value"], 255);
        assert_eq!(applied(&report, 0, "7:100")[0]["value"], "English");
        assert_eq!(applied(&report, 1, "7:100")[0]["value"], "中文");
        assert_eq!(applied(&report, 0, "7:103")[0]["value"], 15);
        assert_eq!(applied(&report, 1, "7:103")[0]["value"], 10);
        assert_eq!(applied(&report, 0, "7:120")[0]["value"], 1);
        assert_eq!(applied(&report, 1, "7:120")[0]["value"], 0);

        assert!(report["scenarios"][0]["unknown"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(report["scenarios"][0]["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["reason"] == "events_not_executed"));
        assert!(report["scenarios"][0]["placeholders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["feature"] == "numeric_value_box"));

        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("sandbox=\"\"") && html.contains("srcdoc=\""));
        assert_eq!(html.matches("<iframe").count(), 2);
        assert!(html.contains("Case A") && html.contains("Case B"));
        assert!(html.contains("非实测"));
        assert!(!html.contains("<script") && !html.contains("<img"));
        assert!(
            html.contains("#0000ff"),
            "scenario A should use the inverted colour"
        );
        assert!(
            html.contains("#ff0000"),
            "scenario B should use the other table colour"
        );
    }

    #[test]
    fn visibility_hides_only_with_a_retained_link_and_zero_value() {
        let source = scene();
        let (visible, visible_html) = preview(
            &source,
            &json!({"scenarios":[{"name":"show","points":{"VIS.P":1.0}}]}),
        )
        .unwrap();
        let (hidden, hidden_html) = preview(
            &source,
            &json!({"scenarios":[{"name":"hide","points":{"VIS.P":0.0}}]}),
        )
        .unwrap();
        assert_eq!(applied(&visible, 0, "7:120")[0]["value"], 1);
        assert_eq!(applied(&hidden, 0, "7:120")[0]["value"], 0);
        // The linked object must still keep its link so render_svg hides it at 0.
        let raw_hidden = &source.picture.roots[0].children[0].children[2];
        assert_eq!(raw_hidden.link_target(120), Some("VIS.P"));
        assert!(visible_html.contains("#00ff00"));
        assert!(!hidden_html.contains("#00ff00"));
        assert!(hidden_html.contains("hide"));
    }

    #[test]
    fn missing_points_are_unknown_and_do_not_fall_back_to_zero() {
        let source = scene();
        let (report, html) = preview(
            &source,
            &json!({"scenarios":[{"name":"missing","points":{}}]}),
        )
        .unwrap();
        let scenario = &report["scenarios"][0];
        assert!(scenario["applied"].as_array().unwrap().is_empty());
        let unknown = scenario["unknown"].as_array().unwrap();
        assert!(unknown.iter().all(|item| item["reason"] == "missing_point"));
        assert!(unknown.len() >= 4);
        // Missing values keep the design-time colours/text instead of evaluating 0.
        assert!(html.contains("#00ffff"));
        assert!(html.contains("&gt;设计&lt;/text&gt;"));
        assert!(!html.contains("#ff0000") && !html.contains("#0000ff"));
    }

    #[test]
    fn no_match_does_not_present_a_fallback_row_as_a_known_state() {
        let (report, _) = preview(
            &scene(),
            &json!({"scenarios":[{"name":"unlisted","points":{"M.AV":42}}]}),
        )
        .unwrap();
        assert!(report["scenarios"][0]["unknown"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["reason"] == "no_matching_table_row"));
    }
    #[test]
    fn unsupported_links_are_itemized_and_script_links_are_never_run() {
        let text = object(
            31,
            &[
                prop(100, "\"x\""),
                prop_link(100, "\"x\"", "<L>\n5\n\"M.AV + 1\"\n0\n0\n\"\"\n1\n</L>\n"),
            ],
            "",
            "",
        );
        let root = object(
            1001,
            &[prop(3, "200"), prop(4, "100")],
            &object(101, &[prop(3, "200"), prop(4, "100")], &text, ""),
            "",
        );
        let picture = parse_picture(&root).unwrap();
        let scene = Snapshot {
            key: "CS03".into(),
            objects: crate::picture_scene::extract(&picture, &HashMap::new()),
            picture,
            dtx: HashMap::new(),
        };
        let (report, _) = preview(
            &scene,
            &json!({"scenarios":[{"name":"script","points":{"M.AV":2.0,"M.AV + 1":3.0}}]}),
        )
        .unwrap();
        assert!(report["scenarios"][0]["applied"]
            .as_array()
            .unwrap()
            .is_empty());
        let unknown = report["scenarios"][0]["unknown"].as_array().unwrap();
        assert!(unknown
            .iter()
            .any(|item| item["reason"] == "script_not_executed"));
        assert!(!report.to_string().contains("M.AV + 1"));
    }

    #[test]
    fn rejects_bad_specs() {
        let source = scene();
        for bad in [
            json!({}),
            json!({"scenarios":[]}),
            json!({"scenarios":[{"name":" ","points":{}}]}),
            json!({"scenarios":[{"name":"a","points":{}},{"name":"a","points":{}}]}),
            json!({"scenarios":[{"name":"a","points":{"P":"1"}}]}),
            json!({"scenarios":[{"name":"a","points":{"P":null}}]}),
            json!({"scenarios":[{"name":"a","points":[]}]}),
            json!({"scenarios":[{"name":"a","extra":1}]}),
        ] {
            assert!(preview(&source, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn html_escapes_scenario_names_text_and_srcdoc() {
        let text = object(
            31,
            &[
                prop(100, "\"safe\""),
                prop_link(
                    100,
                    "\"safe\"",
                    &text_table("INJ", &[(0, "</text><script>alert(1)</script>")]),
                ),
            ],
            "",
            "",
        );
        let root = object(
            1001,
            &[prop(3, "200"), prop(4, "100")],
            &object(101, &[prop(3, "200"), prop(4, "100")], &text, ""),
            "",
        );
        let picture = parse_picture(&root).unwrap();
        let scene = Snapshot {
            key: "CS<04>".into(),
            objects: crate::picture_scene::extract(&picture, &HashMap::new()),
            picture,
            dtx: HashMap::new(),
        };
        let (report, html) = preview(
            &scene,
            &json!({"scenarios":[{"name":"<img src=x onerror=1>","points":{"INJ":0.0}}]}),
        )
        .unwrap();
        assert_eq!(
            report["scenarios"][0]["applied"][0]["value"],
            "</text><script>alert(1)</script>"
        );
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("sandbox=\"\"") && html.contains("srcdoc=\""));
        assert!(!html.contains("<script") && !html.contains("<img"));
        assert!(!html.contains("<svg"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("&lt;img"));
        assert!(html.contains("非实测"));
        // The raw event payload was not executed; no event exists in this fixture.
        assert!(report["scenarios"][0]["limitations"].is_array());
    }

    #[test]
    fn events_are_itemized_and_never_executed() {
        let source = scene();
        assert!(source
            .objects
            .iter()
            .any(|object| !object.events.is_empty()));
        let (report, _) = preview(
            &source,
            &json!({"scenarios":[{"name":"events","points":{}}]}),
        )
        .unwrap();
        assert!(report["scenarios"][0]["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["reason"] == "events_not_executed"));
    }
}
