//! Validate checksums against the manifest already checked by the copy workflow.
use crate::batch::Manifest;
use serde_json::{json, Value};
use snet_protocol::crc32::ieee;
use std::{collections::BTreeMap, fs, path::Path};

fn verify(side: &Path, target: &Path, allow_plain: bool) -> Result<String, String> {
    let record = fs::read(side).map_err(|_| "checksum file unavailable")?;
    let bytes = fs::read(target).map_err(|_| "orphan checksum or unreadable target")?;
    let expected = u32::from_le_bytes(
        record
            .try_into()
            .map_err(|_| "expected a 4-byte checksum")?,
    );
    let raw = ieee(&bytes);
    if expected == raw {
        return Ok(format!("CRC32 {raw:08X} matches file bytes"));
    }
    if allow_plain
        && snet_protocol::decode_project_file(&bytes).is_ok_and(|plain| ieee(&plain) == expected)
    {
        return Ok(format!("CRC32 {expected:08X} matches decoded bytes"));
    }
    Err(format!(
        "recorded CRC32 {expected:08X}, file CRC32 {raw:08X}"
    ))
}

pub(crate) struct Inspection {
    pub summary: Value,
    pub algorithms: Result<snet_apu::ApuReport, String>,
}

pub(crate) fn inspect(
    root: &Path,
    system: Option<&Path>,
    files: &Manifest,
) -> Result<Inspection, String> {
    let mut checks = Vec::new();
    let mut paths = BTreeMap::new();
    for p in files.keys() {
        let key = p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if paths.insert(key, p).is_some() {
            return Err("case-ambiguous project paths".into());
        }
    }
    for (key, rel) in &paths {
        let (dir, file) = key.rsplit_once('/').unwrap_or(("", key.as_str()));
        let folder = dir.rsplit('/').next().unwrap_or("");
        let path = rel.to_string_lossy().replace('\\', "/");
        let crc = folder == "rdb" && file.ends_with("_c.db");
        if file.ends_with(".hash") || crc {
            let kind = if crc { "rdb_crc32" } else { "hash" };
            let target = if crc {
                format!("{}.db", &key[..key.len() - 5])
            } else {
                key[..key.len() - 5].to_string()
            };
            let result = paths
                .get(&target)
                .ok_or_else(|| "orphan checksum".to_owned())
                .and_then(|name| verify(&root.join(rel), &root.join(name), crc));
            let (status, detail) = match result {
                Ok(v) => ("pass", v),
                Err(e) => ("fail", e),
            };
            checks.push(json!({"kind":kind,"path":path,"status":status,"detail":detail}));
        } else {
            // Only known protected files require a sidecar. In particular
            // curinfo.db, group databases, and pictures do not.
            let (kind, expected) = match (folder, file) {
                ("rdb", "base.db" | "dev_v1.db" | "dev.db" | "alarm.db") => {
                    ("rdb_crc32", format!("{}_c.db", &key[..key.len() - 3]))
                }
                (
                    "apu",
                    "ctrlprjsrc.iec" | "arithid.def" | "eng00001.prj" | "eng00002.prj"
                    | "eng00002.prj.ext",
                )
                | ("cfg", "designio.cfg" | "stnlinksf.cfg") => ("hash", format!("{key}.hash")),
                _ => continue,
            };
            if !paths.contains_key(&expected) {
                checks.push(json!({"kind":kind,"path":path,"status":"fail","detail":"missing checksum companion"}));
            }
        }
    }
    let options = snet_apu::ApuOptions {
        system_dir: system.map(Path::to_path_buf),
        platform: Some(100),
    };
    let algorithms = snet_apu::inspect_project(root, &options).map_err(|e| e.to_string());
    if let Ok(report) = &algorithms {
        for dataset in &report.datasets {
            for c in dataset
                .checks
                .iter()
                .filter(|c| c.name == "compiled_source")
            {
                let detail = c.detail.replace(&*root.to_string_lossy(), "<project>");
                checks.push(json!({"kind":"compiled_source","path":dataset.directory,"status":c.status.label(),"detail":detail}));
            }
        }
    }
    for kind in ["compiled_source", "hash", "rdb_crc32"] {
        if !checks.iter().any(|c| c["kind"] == kind) {
            checks.push(json!({"kind":kind,"path":".","status":"skipped","detail":"no comparable files or unsupported data"}))
        }
    }
    let issues: Vec<_> = checks.iter().filter(|c| c["status"] != "pass").collect();
    let status = if issues.iter().any(|c| c["status"] == "fail") {
        "fail"
    } else if issues.is_empty() {
        "pass"
    } else {
        "warn"
    };
    Ok(Inspection {
        summary: json!({"status":status,"checks":checks,"issues":issues}),
        algorithms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{
        project_files::{new_container, OsRandom},
        project_mapping::manifest,
    };
    #[test]
    fn verifies_companions_and_missing_compilation() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = root.join("Data01/rdb");
        fs::create_dir_all(&dir).unwrap();
        let inspect_now = || {
            inspect(&root, None, &manifest(&root).unwrap())
                .unwrap()
                .summary
        };
        let plain = b"synthetic";
        fs::write(
            dir.join("base.db"),
            new_container(plain, &mut OsRandom).unwrap(),
        )
        .unwrap();
        assert_eq!(inspect_now()["status"], "fail");
        fs::write(dir.join("base_c.db"), ieee(plain).to_le_bytes()).unwrap();
        fs::write(root.join("sample"), plain).unwrap();
        fs::write(root.join("sample.hash"), ieee(plain).to_le_bytes()).unwrap();
        let result = inspect_now();
        assert_eq!(result["status"], "warn");
        assert_eq!(result["issues"][0]["kind"], "compiled_source");
        fs::write(root.join("sample.hash"), [0u8; 4]).unwrap();
        assert_eq!(inspect_now()["status"], "fail");
        fs::remove_dir_all(root).unwrap();
    }
}
