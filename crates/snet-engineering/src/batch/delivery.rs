use super::*;
use std::fmt::Write;

fn collect_warnings(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (key, value) in m {
                if key == "warnings" {
                    out.extend(
                        value
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_owned),
                    );
                } else {
                    collect_warnings(value, out)
                }
            }
        }
        Value::Array(rows) => {
            for row in rows {
                collect_warnings(row, out)
            }
        }
        _ => {}
    }
}

fn review(report: &Value) -> Vec<String> {
    let mut items =
        vec!["在工程编辑器打开 modified，核对工程 ID、站点、文件差异和所有变更步骤。".to_owned()];
    for step in report["steps"].as_array().unwrap() {
        let note = match step["kind"].as_str().unwrap() {
            "points" => "核对点号、量程、报警、分组和按位号引用的画面或脚本。",
            "program" | "structure" => {
                "核对程序、引脚、连线和执行顺序，在编辑器重新编译并复查编译结果。"
            }
            "pictures" => "逐个打开受影响的画面，验证对象事件、弹窗目标、链接及显示效果。",
            "hardware" => "核对模块槽位、信号类型和点表通道绑定。",
            _ => "核对历史记录点、周期及历史站配置。",
        };
        items.push(format!("第 {} 步，{note}", step["step"]));
    }
    if report["residuals"]["count"] != 0 {
        items.push(format!(
            "逐条复查 {} 处旧位号候选，确认同名点、注释及脚本的实际用途。",
            report["residuals"]["count"]
        ))
    }
    for check in report["verification"]["checks"].as_array().unwrap() {
        if check["status"] != "pass" {
            items.push(format!(
                "复核 {}（{}），详见 diff.json 的 verification。",
                check["kind"].as_str().unwrap(),
                check["status"].as_str().unwrap()
            ));
        }
    }
    for issue in report["integrity"]["after"]["issues"].as_array().unwrap() {
        items.push(format!(
            "复核 {} 的 {}（{}），{}",
            issue["path"].as_str().unwrap_or("."),
            issue["kind"].as_str().unwrap_or(""),
            issue["status"].as_str().unwrap_or(""),
            issue["detail"].as_str().unwrap_or("")
        ));
    }
    for note in report["warnings"].as_array().unwrap() {
        items.push(format!("复核提示，{}", note.as_str().unwrap_or("")))
    }
    items.push("确认备份可读，保留源工程。所有验证和人工复核完成前仅使用实验副本。".into());
    items
}

fn markdown(report: &Value) -> String {
    let clean = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace(['\r', '\n'], " ")
            .replace('[', "\\[")
            .replace(']', "\\]")
            .replace('`', "'")
    };
    let mut md=String::from("# 工程变更记录\n\n仅用于离线实验，未与厂商存盘核对。原工程保持不变。修改前备份在 `backup/`，修改后副本在 `modified/`。回滚时放弃副本，保留原工程和备份。\n\n");
    let _ = writeln!(
        md,
        "工程 ID {}，生成时间 {}。",
        report["project"]["id"].as_str().unwrap_or("未知"),
        report["created_utc"].as_str().unwrap()
    );
    md.push_str("\n## 顺序变更\n\n");
    for step in report["steps"].as_array().unwrap() {
        let _ = writeln!(
            md,
            "### 第 {} 步 · {} {}\n",
            step["step"],
            step["kind"].as_str().unwrap(),
            step["station"].as_str().unwrap_or("")
        );
        let plan = serde_json::to_string_pretty(&step["request"]).unwrap();
        let _ = writeln!(md, "```json\n{plan}\n```\n");
    }
    md.push_str("\n## 文件差异\n\n");
    let counts = &report["diff"]["counts"];
    let _=writeln!(md,"语义比较发现新增 {} 项、删除 {} 项、修改 {} 项，算法数据集差异 {} 项。下列 {} 个文件的内容有变化。\n",
        counts["added"],counts["removed"],counts["modified"],counts["algorithms"],report["files"].as_array().unwrap().len());
    for file in report["files"].as_array().unwrap() {
        let _ = writeln!(
            md,
            "- {} `{}`",
            file["change"].as_str().unwrap(),
            clean(file["path"].as_str().unwrap())
        );
    }
    let _=writeln!(md,"\n校验状态由 {} 变为 {}。旧位号候选共 {} 处。逐项校验、文件 SHA-256 及语义差异见 `diff.json`。",report["integrity"]["before"]["status"],report["integrity"]["after"]["status"],report["residuals"]["count"]);
    let _ = writeln!(
        md,
        "\n## 自动验证\n\n总体结果为 {}。各项详情见 `diff.json` 中的 `verification.checks`。\n",
        report["verification"]["status"].as_str().unwrap()
    );
    for check in report["verification"]["checks"].as_array().unwrap() {
        let _ = writeln!(
            md,
            "- {} · {}",
            clean(check["kind"].as_str().unwrap()),
            check["status"].as_str().unwrap()
        );
    }
    md.push_str("\n## 人工复核清单\n\n");
    for item in report["manual_review"].as_array().unwrap() {
        let _ = writeln!(md, "- [ ] {}", clean(item.as_str().unwrap()));
    }
    md
}

pub(super) fn write(dir: &Path, report: &mut Value) -> Result<(), String> {
    let mut notes = BTreeSet::new();
    collect_warnings(&report["steps"], &mut notes);
    collect_warnings(&report["residuals"], &mut notes);
    notes.extend(
        report["diff"]["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    if report["files"].as_array().unwrap().is_empty() {
        notes.insert("没有文件变化，请确认计划确实选中了预期对象。".into());
    }
    report["warnings"] = json!(notes);
    report["manual_review"] = json!(review(report));
    fs::write(dir.join("变更记录.md"), markdown(report)).map_err(|e| e.to_string())?;
    fs::write(
        dir.join("diff.json"),
        serde_json::to_vec_pretty(report).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}
