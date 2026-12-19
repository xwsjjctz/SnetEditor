//! Candidate references in decoded project data, including opaque binary fields.
use crate::batch::Manifest;
use aho_corasick::AhoCorasick;
use serde_json::{json, Value};
use std::{fs, path::Path};

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(crate) fn scan(root: &Path, tags: &[String], files: &Manifest) -> Result<Value, String> {
    if tags.is_empty() {
        return Ok(json!({"count":0,"matches":[],"warnings":[],"scanned_files":0}));
    }
    let mut warnings = Vec::new();
    // Match the complete set in one pass per file, including overlapping prefixes.
    let mut patterns = Vec::new();
    let mut labels = Vec::new();
    for tag in tags {
        let (bytes, _, lossy) = encoding_rs::GB18030.encode(tag);
        if !lossy {
            labels.push((tag, "gb18030", 1usize));
            patterns.push(bytes.into_owned());
        }
        if !tag.is_ascii() {
            labels.push((tag, "utf8", 1));
            patterns.push(tag.as_bytes().to_vec());
        }
        labels.push((tag, "utf16le", 2));
        patterns.push(tag.encode_utf16().flat_map(u16::to_le_bytes).collect());
    }
    let scanner = AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .build(&patterns)
        .map_err(|e| e.to_string())?;
    let mut matches = Vec::new();
    let mut count = 0;
    let mut scanned = 0;
    for rel in files.keys() {
        let name = rel.to_string_lossy().replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        if lower
            .split('/')
            .any(|s| matches!(s, "hdata" | "event" | ".git" | "curinfo.db"))
            || [".hash", "_c.db", ".snetcap", ".sqlite", ".sqlite3"]
                .iter()
                .any(|ext| lower.ends_with(ext))
        {
            continue;
        }
        let path = root.join(rel);
        if fs::metadata(&path).map_err(|e| e.to_string())?.len() > 16 * 1024 * 1024 {
            warnings.push(format!("Skipped file over 16 MiB: {name}"));
            continue;
        }
        let raw = fs::read(path).map_err(|e| e.to_string())?;
        let Ok(bytes) = snet_protocol::project_files::plain_of(&raw) else {
            warnings.push(format!("Cannot decode container: {name}"));
            continue;
        };
        scanned += 1;
        let binary = bytes.contains(&0);
        for hit in scanner.find_overlapping_iter(&bytes) {
            let (tag, encoding, unit) = labels[hit.pattern().as_usize()];
            let offset = hit.start();
            let adjacent = |i: usize| {
                bytes.get(i).copied().is_some_and(word)
                    && (unit == 1 || bytes.get(i + 1) == Some(&0))
            };
            if offset.checked_sub(unit).is_some_and(adjacent) || adjacent(hit.end()) {
                continue;
            }
            count += 1;
            if matches.len() < 1000 {
                matches.push(json!({"path":name,"tag":tag,"offset":offset,"encoding":encoding,"uncertain":binary}));
            }
        }
    }
    if count > 1000 {
        warnings.push(format!("Results truncated to 1000 of {count}"))
    }
    Ok(
        json!({"count":count,"matches":matches,"warnings":warnings,"scanned_files":scanned,
        "scope":"Decoded byte offsets. ASCII case-insensitive, binary hits require review. Excludes runtime events, history samples, curinfo, captures, checksums and files over 16 MiB."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{
        project_files::{new_container, OsRandom},
        project_mapping::manifest,
    };
    #[test]
    fn decoded_boundaries_and_utf16() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(root.join("Event")).unwrap();
        fs::write(root.join("Event/log"), b"A1").unwrap();
        fs::write(
            root.join("sample.pic"),
            new_container(b"a1.AV A12 XA1 A1_", &mut OsRandom).unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("sample.dtx"),
            " A1 "
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let result = scan(&root, &["A1".into()], &manifest(&root).unwrap()).unwrap();
        assert_eq!(result["count"], 2);
        assert_eq!(result["scanned_files"], 2);
        fs::remove_dir_all(root).unwrap();
    }
}
