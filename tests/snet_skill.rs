//! Parse the public skill's examples with clap, never execute the documented operations.
use clap::Parser;
use snet_cli::Cli;
use std::{collections::BTreeSet, fs, path::Path, process::Command};

const SKILL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/.agents/skills/snet");
const ENTRY: &str = include_str!("../.agents/skills/snet/SKILL.md");

fn links(text: &str) -> impl Iterator<Item = &str> {
    text.split("](").skip(1).filter_map(|part| {
        let (url, _) = part.split_once(')')?;
        let path = url.split('#').next()?;
        (!path.is_empty() && !path.contains("://")).then_some(path)
    })
}

// Only read the public references deliberately linked from the entry point.
// A developer's optional field-local.md must never be a dependency of this test.
fn documents() -> Vec<(&'static str, String)> {
    let mut docs = vec![("SKILL.md", ENTRY.to_owned())];
    let names: BTreeSet<_> = links(ENTRY)
        .filter(|p| p.starts_with("references/"))
        .collect();
    for name in names {
        assert!(!name.ends_with("field-local.md"));
        docs.push((
            name,
            fs::read_to_string(Path::new(SKILL).join(name))
                .unwrap_or_else(|e| panic!("{name}: {e}")),
        ));
    }
    docs
}

#[test]
fn skill_routes_resolve_without_local_material() {
    let docs = documents();
    for topic in [
        "project-understanding",
        "pictures",
        "process-analysis",
        "knowledge",
        "algorithms",
        "regression",
        "validation",
        "batch",
        "editing",
        "diagnostics",
        "device-diagnostics",
        "workflows",
        "pin-tables",
    ] {
        assert!(
            docs.iter()
                .any(|(name, _)| *name == format!("references/{topic}.md")),
            "missing route: {topic}"
        );
    }
    for (name, content) in docs {
        let path = Path::new(SKILL).join(name);
        for link in links(&content) {
            assert!(
                path.parent().unwrap().join(link).is_file(),
                "{name}: broken link {link}"
            );
        }
        for flag in [
            "--enable-write",
            "--allow-faceplates",
            "--allow-ao",
            "SNET_WRITE_TOKEN",
        ] {
            assert!(
                !content.contains(flag),
                "{name}: controller write option {flag} outside skill scope"
            );
        }
    }
}

#[test]
fn skill_json_examples_are_strict_json() {
    for (name, text) in documents() {
        let mut lines = text.lines().enumerate();
        while let Some((n, line)) = lines.next() {
            if line.trim() != "```json" {
                continue;
            }
            let body = lines
                .by_ref()
                .take_while(|(_, s)| s.trim() != "```")
                .map(|(_, s)| s)
                .collect::<Vec<_>>()
                .join("\n");
            serde_json::from_str::<serde_json::Value>(&body)
                .unwrap_or_else(|e| panic!("{name}:{}: {e}", n + 1));
        }
    }
}

// Only the small syntax subset used by fenced examples: quoted arguments, trailing
// comments/pipes/redirection and backtick continuations. No variable or shell evaluation.
fn arguments(line: &str) -> Vec<String> {
    let mut quote = None;
    let mut word = String::new();
    let mut words = vec![];
    for ch in line.chars().chain([' ']) {
        if quote == Some(ch) {
            quote = None;
        } else if quote.is_some() {
            word.push(ch);
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if word.is_empty() && matches!(ch, '#' | '|' | '}') {
            break;
        } else if ch.is_whitespace() {
            if word == "2>" {
                break;
            }
            if !word.is_empty() {
                // The older editing reference denotes optional groups as [--flag VALUE].
                let token = word.trim_start_matches('[').trim_end_matches(']');
                words.push(if token == "$nic" { "192.0.2.1" } else { token }.to_owned());
                word.clear();
            }
        } else {
            word.push(ch);
        }
    }
    assert!(quote.is_none(), "unclosed quote: {line}");
    words
}

#[test]
fn skill_powershell_examples_parse_and_are_advertised() {
    let result = Command::new(env!("CARGO_BIN_EXE_snet"))
        .args(["version", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let info: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let names = info["capabilities"].as_array().unwrap();
    let capabilities: BTreeSet<_> = names.iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(names.len(), capabilities.len());
    let mut checked = BTreeSet::new();
    let mut examples = 0;
    let mut errors = Vec::new();
    for (name, text) in documents() {
        let mut in_shell = false;
        let mut command = String::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("```") {
                in_shell = line == "```powershell";
                continue;
            }
            if !in_shell || line.starts_with('#') {
                continue;
            }
            if let Some(prefix) = line.strip_suffix('`') {
                command.push_str(prefix);
                continue;
            }
            command.push_str(line);
            let full = std::mem::take(&mut command);
            let Some(tail) = full
                .split_once("& $snet ")
                .map(|(_, v)| v)
                .or_else(|| full.strip_prefix("snet "))
            else {
                continue;
            };
            let args = arguments(tail);
            if let Err(e) =
                Cli::try_parse_from(std::iter::once("snet").chain(args.iter().map(String::as_str)))
            {
                if e.kind() != clap::error::ErrorKind::DisplayHelp {
                    errors.push(format!("{name}:{}: {full}\n{e}", n + 1));
                    continue;
                }
            }
            let Some(path) = (1..=args.len())
                .find_map(|count| capabilities.get(args[..count].join(".").as_str()))
            else {
                errors.push(format!("{name}:{}: not in capabilities: {full}", n + 1));
                continue;
            };
            checked.insert(*path);
            examples += 1;
        }
        assert!(command.is_empty(), "{name}: incomplete example");
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    eprintln!(
        "parsed {examples} skill examples across {} commands",
        checked.len()
    );
    for required in [
        "apu.generate-tests",
        "apu.test",
        "project.verify",
        "pic.preview",
        "pic.template.plan",
        "process.graph",
        "process.knowledge.check",
    ] {
        assert!(checked.contains(required), "missing example: {required}");
    }
}
