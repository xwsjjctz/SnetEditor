//! One configured workspace per router. Track design inputs, excluding live data.
use super::ProjectIndex;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};
type Stamp = Vec<(PathBuf, u64, SystemTime)>;
#[derive(Default)]
pub struct IndexCache(Mutex<Option<(Stamp, Arc<ProjectIndex>)>>);

fn stamp(root: &Path, system: Option<&Path>) -> Result<Stamp, String> {
    fn collect(dir: &Path, stamp: &mut Stamp, level: u8) -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if (level == 0 && (name.starts_with("data") || name == "cfg"))
                    || (level == 1
                        && matches!(name.as_str(), "apu" | "rdb" | "cfg" | "pic" | "his"))
                {
                    collect(&entry.path(), stamp, level + 1)?;
                }
            } else if kind.is_file()
                && (matches!(
                    name.as_str(),
                    "projectcfg.cfg"
                        | "base.db"
                        | "info.db"
                        | "dev.db"
                        | "dev_v1.db"
                        | "designio.cfg"
                        | "hdb.cfg"
                        | "unit_0.ut"
                        | "ctrlprjsrc.iec"
                        | "arithid.def"
                        | "structctl.db"
                ) || [".dtx", ".pic", ".sfb", ".cnf"]
                    .iter()
                    .any(|ext| name.ends_with(ext)))
            {
                let m = entry.metadata()?;
                stamp.push((entry.path(), m.len(), m.modified()?));
            }
        }
        Ok(())
    }
    let mut stamp = Vec::new();
    collect(root, &mut stamp, 0).map_err(|e| e.to_string())?;
    if let Some(dir) = system {
        collect(dir, &mut stamp, 2).map_err(|e| e.to_string())?
    }
    stamp.sort();
    Ok(stamp)
}
impl IndexCache {
    pub fn get(&self, root: &Path, system: Option<&Path>) -> Result<Arc<ProjectIndex>, String> {
        let mut guard = self.0.lock().map_err(|_| "index unavailable")?;
        let before = stamp(root, system)?;
        if let Some((old, index)) = &*guard {
            if before == *old {
                return Ok(index.clone());
            }
        }
        let index = Arc::new(ProjectIndex::build(root, system)?);
        if before != stamp(root, system)? {
            return Err("project changed while indexing, retry".into());
        }
        *guard = Some((before, index.clone()));
        Ok(index)
    }
}
