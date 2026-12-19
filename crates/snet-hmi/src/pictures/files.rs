//! Reading the picture folder of a project (`DataNN/pic`): discovery, the project/group
//! catalogue, and the parsed pictures. Everything is read-only.

use anyhow::{bail, Context, Result};
use snet_protocol::{
    blackbox::decode_project_file,
    picture::{decode_picture_text, parse_dtx, parse_picture, Picture},
    picture_project::{decode_gbk, parse_pic_groups, PicGroup, PicProject},
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Modification time and length of a file; two equal stamps mean "unchanged".
pub type Stamp = Option<(SystemTime, u64)>;

pub fn stamp(path: &Path) -> Stamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The `DataNN/pic` folder that holds `PicGroup.cfg` (prefers `Data63`, the usual one).
pub fn find_pic_dir(project: &Path) -> Option<PathBuf> {
    let mut found: Vec<(String, PathBuf)> = fs::read_dir(project)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let dir = entry.path().join("pic");
            (name.to_ascii_lowercase().starts_with("data") && dir.join("PicGroup.cfg").is_file())
                .then_some((name, dir))
        })
        .collect();
    found.sort();
    let preferred = found
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case("Data63"))
        .unwrap_or(0);
    (!found.is_empty()).then(|| found.swap_remove(preferred).1)
}

/// A `.cfg` file as text: the encrypted containers are decoded, plain files taken as is.
pub fn read_cfg_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let plain = if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        decode_project_file(&bytes)?
    } else {
        bytes
    };
    Ok(decode_gbk(&plain))
}

pub struct Catalog {
    pub stamps: [Stamp; 2],
    pub project: PicProject,
    pub groups: Vec<PicGroup>,
}

pub fn load_catalog(dir: &Path) -> Result<Catalog> {
    let group_path = dir.join("PicGroup.cfg");
    let project_path = dir.join("PicProject.cfg");
    let stamps = [stamp(&group_path), stamp(&project_path)];
    let groups = parse_pic_groups(&read_cfg_text(&group_path)?);
    let project = if project_path.is_file() {
        PicProject::parse(&read_cfg_text(&project_path)?)
    } else {
        PicProject::default()
    };
    Ok(Catalog {
        stamps,
        project,
        groups,
    })
}

/// Picture names are file stems inside the folder; refuse anything that could leave it.
pub fn valid_picture_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains("..")
        && !name.chars().any(|c| {
            matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
        })
}

pub struct LoadedFiles {
    pub picture: Picture,
    pub dtx: HashMap<u32, Vec<u8>>,
    pub etag: String,
    pub stamps: [Stamp; 2],
    pub warnings: Vec<String>,
}

/// Read `<name>.pic` and `<name>.dtx` from `dir`. `salt` (the registry size) goes into the ETag
/// because the model embeds tag bindings resolved against the registry.
pub fn load_picture(dir: &Path, name: &str, salt: u64) -> Result<LoadedFiles> {
    if !valid_picture_name(name) {
        bail!("invalid picture name");
    }
    let pic_path = dir.join(format!("{name}.pic"));
    let dtx_path = dir.join(format!("{name}.dtx"));
    let stamps = [stamp(&pic_path), stamp(&dtx_path)];
    let pic_bytes =
        fs::read(&pic_path).with_context(|| format!("reading {}", pic_path.display()))?;
    let picture = parse_picture(&decode_picture_text(&pic_bytes)?)?;
    let mut warnings = Vec::new();
    let dtx_bytes = fs::read(&dtx_path).unwrap_or_default();
    let dtx = match parse_dtx(&dtx_bytes) {
        Ok(records) => records,
        Err(error) => {
            warnings.push(format!(".dtx not usable: {error}"));
            HashMap::new()
        }
    };
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    hash.update(&super::model::MODEL_SCHEMA.to_le_bytes());
    hash.update(&salt.to_le_bytes());
    hash.update(&(pic_bytes.len() as u64).to_le_bytes());
    hash.update(&pic_bytes);
    hash.update(&dtx_bytes);
    let digest = hash.finish();
    let etag = format!(
        "\"{}\"",
        digest.as_ref()[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    Ok(LoadedFiles {
        picture,
        dtx,
        etag,
        stamps,
        warnings,
    })
}
