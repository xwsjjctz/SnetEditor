//! Cached lookups of the vendor history folder: the day-file list and the parsed `hdb.cfg`.
//! All methods touch the file system; call them from `spawn_blocking`.

use snet_protocol::history::{locate_hdb, read_hdb_config, HdbConfig, HdbLocation};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

/// A new day file appears once a day; a minute-old listing is fine.
const LISTING_TTL: Duration = Duration::from_secs(60);

/// What the project has to offer as vendor history.
#[derive(Clone)]
pub(super) enum VendorState {
    /// No engineering project configured.
    NoProject,
    /// The project has no `DataNN/hdata` folder, or it holds no `.hdb` file.
    NoHistory,
    /// Several `DataNN/hdata` folders and none picked (the message names them).
    Ambiguous(String),
    Ready(Arc<HdbLocation>),
}

struct Listing {
    at: Instant,
    state: VendorState,
}

struct CachedConfig {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
    config: Option<Arc<HdbConfig>>,
}

pub(super) struct VendorFiles {
    project: Option<PathBuf>,
    listings: Mutex<HashMap<String, Listing>>,
    config: Mutex<Option<CachedConfig>>,
}

impl VendorFiles {
    pub fn new(project: Option<PathBuf>) -> Self {
        Self {
            project,
            listings: Mutex::new(HashMap::new()),
            config: Mutex::new(None),
        }
    }

    /// The history folder (`data` = `DataNN` folder name, `None` = the only one).
    pub fn state(&self, data: Option<&str>) -> VendorState {
        let Some(project) = &self.project else {
            return VendorState::NoProject;
        };
        let key = data.unwrap_or("").to_ascii_lowercase();
        if let Some(found) = self
            .listings
            .lock()
            .ok()
            .and_then(|map| map.get(&key).map(|l| (l.at, l.state.clone())))
            .filter(|(at, _)| at.elapsed() < LISTING_TTL)
        {
            return found.1;
        }
        let state = match locate_hdb(project, data) {
            Ok(location) if location.files.is_empty() => VendorState::NoHistory,
            Ok(location) => VendorState::Ready(Arc::new(location)),
            Err(error) => {
                let message = error.to_string();
                if message.contains("several operator stations") {
                    VendorState::Ambiguous(message)
                } else {
                    VendorState::NoHistory
                }
            }
        };
        if let Ok(mut map) = self.listings.lock() {
            map.insert(
                key,
                Listing {
                    at: Instant::now(),
                    state: state.clone(),
                },
            );
        }
        state
    }

    /// Parsed `hdb.cfg` of the location; re-read when the file changed. `None` when absent
    /// or unreadable (history is still readable without it).
    pub fn config(&self, location: &HdbLocation) -> Option<Arc<HdbConfig>> {
        let path = location.config.as_ref()?;
        let meta = std::fs::metadata(path).ok()?;
        let (modified, len) = (meta.modified().ok(), meta.len());
        let mut cache = self.config.lock().ok()?;
        if let Some(cached) = cache
            .as_ref()
            .filter(|c| &c.path == path && c.modified == modified && c.len == len)
        {
            return cached.config.clone();
        }
        let config = match read_hdb_config(path) {
            Ok(config) => Some(Arc::new(config)),
            Err(error) => {
                tracing::warn!("hdb.cfg unreadable: {error:#}");
                None
            }
        };
        *cache = Some(CachedConfig {
            path: path.clone(),
            modified,
            len,
            config: config.clone(),
        });
        config
    }
}
