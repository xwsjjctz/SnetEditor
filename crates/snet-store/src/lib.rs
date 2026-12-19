//! SQLite persistence for decoded SNet blocks.
//!
//! Three independent stores, matching the three things the wire format carries:
//!
//! * [`points`] — Type-2 logical points: the imported UWin project catalogue plus
//!   the latest value/AS/QS state and a down-sampled history.
//! * [`io`] — Type-1 physical I/O scans: per-module snapshots, per-channel state
//!   and the rolling one-hour channel history behind the console trends.
//! * [`station`] — Type-1 subtype 1 controller status and subtype 23 module
//!   communication counters.
//!
//! Nothing here knows about PEP events, notifications or cameras; the schema is
//! owned by this crate's own `migrations/` directory so an inspector database is
//! self-contained and can be opened read-only from another machine.

pub mod io;
pub mod points;
pub mod station;

pub use io::{
    list_snet_io_activity, list_snet_io_channel_history, list_snet_io_modules,
    list_snet_io_snapshots, persist_snet_io_block, persist_snet_io_history, purge_snet_io_history,
    SnetIoChannelActivity, SnetIoHistoryPoint, SnetIoHistoryQuery, SnetIoHistoryRecorder,
    SnetIoHistoryRow, SnetIoModuleSnapshot, SnetIoQuery, SnetIoSnapshot,
    SNET_IO_HISTORY_KEEPALIVE_MILLIS, SNET_IO_HISTORY_RETENTION_SECONDS,
};
pub use points::{
    get_active_snet_point, import_snet_project, list_snet_point_history, list_snet_points,
    list_snet_projects, list_snet_snapshots, persist_snet_block, SnetPointCatalogEntry,
    SnetPointHistoryQuery, SnetPointHistoryRow, SnetPointQuery, SnetPointSnapshot,
    SnetProjectImportSummary, SnetProjectRecord, SnetSnapshotQuery,
};
pub use station::{
    list_snet_controllers, list_snet_io_comm, persist_snet_controller_status, persist_snet_io_comm,
    SnetControllerSnapshot, SnetIoCommModule, SnetIoCommRecorder, SnetIoCommSnapshot,
    SNET_IO_COMM_MIN_WINDOW_MILLIS, SNET_IO_COMM_WINDOW_MILLIS,
};

use anyhow::{Context, Result};
use sqlx::{
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    SqlitePool,
};
use std::{fs, path::Path, time::Duration};

/// Overrides the default database path.
pub const DATABASE_PATH_ENV: &str = "SNET_DATABASE_PATH";

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// `~/.snet/inspector.db`, or the path in [`DATABASE_PATH_ENV`].
pub fn database_path() -> Result<std::path::PathBuf> {
    if let Some(path) = std::env::var_os(DATABASE_PATH_ENV) {
        return Ok(std::path::PathBuf::from(path));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .context("cannot determine the home directory; set SNET_DATABASE_PATH")?;
    Ok(std::path::PathBuf::from(home)
        .join(".snet")
        .join("inspector.db"))
}

pub async fn connect() -> Result<SqlitePool> {
    connect_at(&database_path()?).await
}

/// Open (creating if needed) the database at an explicit path.
pub async fn connect_at(path: &Path) -> Result<SqlitePool> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create data directory {}", parent.display()))?;
        restrict_data_directory(parent)?;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .with_context(|| format!("failed to open SQLite database {}", path.display()))?;
    restrict_database_file(path)?;
    Ok(pool)
}

/// Open an existing database read-only, without creating or migrating it.
///
/// This is the compatibility path for a database written by an older tool: the
/// console can still show its history, but nothing is ever written back.
pub async fn connect_read_only(path: &Path) -> Result<SqlitePool> {
    if !path.exists() {
        anyhow::bail!(
            "database {} does not exist; omit --no-migrate to create it",
            path.display()
        );
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    SqlitePoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .with_context(|| {
            format!(
                "failed to open SQLite database read-only {}",
                path.display()
            )
        })
}

/// Apply every pending migration (idempotent).
pub async fn migrate(pool: &SqlitePool) -> Result<()> {
    MIGRATOR
        .run(pool)
        .await
        .context("failed to apply SQLite migrations")
}

#[cfg(unix)]
fn restrict_data_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to restrict data directory {}", path.display()))
}

#[cfg(not(unix))]
fn restrict_data_directory(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn restrict_database_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to restrict database file {}", path.display()))
}

#[cfg(not(unix))]
fn restrict_database_file(_path: &Path) -> Result<()> {
    Ok(())
}
