//! Console bootstrap behind the `snet web` subcommand.
//!
//! Starts multicast reception, persistence and HTTP routes. The base API is read-only.
//! HMI and optional write routes are mounted separately.

use crate::{router::serve_with, ServerState, WebConfig};
use anyhow::{Context, Result};
use snet_collect::{run_snet_snapshot_worker_with_tap, SnetConnector};
use snet_store::{connect_at, connect_read_only, database_path, migrate};
use std::{path::PathBuf, time::Duration};
use tokio::{
    signal,
    sync::{mpsc, watch},
    task::JoinSet,
    time::sleep,
};
use tracing::{error, info, warn};

const LISTENER_RETRY_DELAY: Duration = Duration::from_secs(5);

/// Windows reports a taken UDP port as WSAEADDRINUSE (10048) and localizes the
/// text, so match the code as well as the common wordings.
fn is_address_in_use(text: &str) -> bool {
    text.contains("10048")
        || text.contains("Address already in use")
        || text.contains("address in use")
        || text.contains("只允许使用一次")
}

/// The HMI write path handed in by the CLI (a newtype so [`ConsoleOptions`] stays `Debug`).
#[derive(Clone)]
pub struct HmiWriter(pub std::sync::Arc<dyn snet_hmi::core::PointWriter>);

impl std::fmt::Debug for HmiWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HmiWriter(enabled = {})", self.0.enabled())
    }
}

/// Everything the console needs from its caller (all command-line flags).
#[derive(Clone, Debug, Default)]
pub struct ConsoleOptions {
    /// HTTP listen address (default `127.0.0.1:8898`).
    pub listen: Option<String>,
    /// SQLite database path (default `SNET_DATABASE_PATH` / `~/.snet/inspector.db`).
    pub database: Option<PathBuf>,
    /// Print AS/QS transitions as JSON lines on stdout.
    pub events: bool,
    /// Open an existing database read-only and skip migrations.
    pub no_migrate: bool,
    /// UWin 工程目录：通道量程与通道标签（板卡、位号、注释）都从它推导。
    pub project: Option<PathBuf>,
    /// 接收器定义（`--connector`，可重复）。
    pub connector_specs: Vec<String>,
    /// 本机 DCS 网卡地址：没有 `--connector` 时按工程生成一个只读接收器。
    pub interface_address: Option<String>,
    /// 生成的接收器只收这些来源 IP（空 = 不限制）。
    pub allowed_senders: Vec<String>,
    /// 手工量程覆盖：`packed_index:low:high:invert`，可重复。
    pub point_scales: Vec<String>,
    /// 手工模件信息覆盖：`station:module[:model[:signal]]`，可重复。
    pub io_module_specs: Vec<String>,
    /// 手工通道标签覆盖：`station:module:channel:tag[:name]`，可重复。
    pub io_label_specs: Vec<String>,
    /// `/api/v2` 的写值通道（由 `snet web --enable-write` 组装；`None` = HMI 只读）。
    pub hmi_writer: Option<HmiWriter>,
    /// Extra routes merged into the HTTP server (used by the opt-in write
    /// service). `None` keeps the console strictly read-only.
    pub extra_routes: Option<axum::Router>,
}

impl ConsoleOptions {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Run the console until Ctrl+C or a server error.
pub async fn run_console(options: ConsoleOptions) -> Result<()> {
    let config = crate::config::resolve_config(&options)?;
    run_console_with_config(options, config).await
}

/// Run the console with an already resolved configuration (avoids resolving twice).
pub async fn run_console_with_config(options: ConsoleOptions, config: WebConfig) -> Result<()> {
    let listen = config.listen.clone();
    let pool = open_pool(config.database.clone(), options.no_migrate).await?;

    let (shutdown_sender, shutdown) = watch::channel(false);
    let mut listeners = JoinSet::new();
    let mut snapshot_worker = None;
    let mut event_task = None;
    // Decoded batches also go to the HMI backend (/api/v2) when a project is configured.
    let tap =
        (config.project.is_some() && !options.no_migrate).then(|| snet_collect::snapshot_tap(1024));

    if options.no_migrate {
        // A read-only pool can never accept writes, so listening and persisting
        // would only produce failed statements. Serve the stored history.
        info!("read-only history mode: no multicast listener, no persistence");
    } else {
        let (snapshot_sender, snapshot_receiver) = mpsc::channel(128);
        snapshot_worker = Some(tokio::spawn(run_snet_snapshot_worker_with_tap(
            pool.clone(),
            snapshot_receiver,
            tap.clone(),
        )));

        // Transition events: printed when requested, discarded otherwise so the
        // receiver never blocks on an absent consumer.
        let (event_sender, event_receiver) = mpsc::channel(256);
        event_task = if options.events {
            Some(tokio::spawn(snet_collect::run_stdout_sink(event_receiver)))
        } else {
            tokio::spawn(async move {
                let mut discarded = event_receiver;
                while discarded.recv().await.is_some() {}
            });
            None
        };

        for connector in config.snet_connectors.iter().filter(|c| c.enabled).cloned() {
            let connector = SnetConnector::with_snapshot_sender(connector, snapshot_sender.clone())
                .context("invalid SNet connector")?;
            listeners.spawn(listen_until_shutdown(
                connector,
                event_sender.clone(),
                shutdown.clone(),
            ));
        }
        drop(snapshot_sender);
        drop(event_sender);
        if listeners.is_empty() {
            warn!("no enabled SNet connector; serving already stored data only");
        }
    }

    // 通道标定：工程目录（dev_v1.db 转化块）+ --point-scale 覆盖项。
    let scales = crate::config::scales_for(&config);
    // 通道标签：工程推导（I/O 组态 + 点表）为底，--io-label/--io-module 覆盖。
    let labels = crate::config::labels_for(&config);

    let state = ServerState::new(pool.clone())
        .with_read_token(ServerState::read_token_from_env())
        .with_io_labels(labels)
        .with_channel_scales(scales);

    // HMI backend (/api/v2): needs the project and a writable database.
    let mut extra_routes = options.extra_routes.clone();
    if let (Some(project), Some(tap)) = (&config.project, &tap) {
        let hmi_config = snet_hmi::HmiConfig {
            engineering_baseline: std::env::var_os("SNET_ENGINEERING_BASELINE_DIR")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
            engineering_capture: std::env::var_os("SNET_ENGINEERING_CAPTURE")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
            engineering_exports: std::env::var_os("SNET_ENGINEERING_EXPORT_DIR")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
            project: Some(project.clone()),
            read_token: state.read_token.clone(),
            listen_loopback: listen
                .parse::<std::net::SocketAddr>()
                .map(|address| address.ip().is_loopback())
                .unwrap_or(false),
            bootstrap_admin: std::env::var("SNET_HMI_BOOTSTRAP_ADMIN")
                .ok()
                .and_then(|value| {
                    value
                        .split_once(':')
                        .map(|(user, password)| (user.to_owned(), password.to_owned()))
                }),
            writer: options.hmi_writer.as_ref().map(|writer| writer.0.clone()),
            ..snet_hmi::HmiConfig::default()
        };
        match snet_hmi::HmiState::start(hmi_config, pool.clone(), Some(tap)).await {
            Ok(hmi) => {
                info!(
                    tags = hmi.registry().len(),
                    "HMI backend enabled at /api/v2"
                );
                let hmi_routes = axum::Router::new().nest("/api/v2", snet_hmi::router(hmi));
                extra_routes = Some(match extra_routes {
                    Some(routes) => routes.merge(hmi_routes),
                    None => hmi_routes,
                });
            }
            Err(error) => warn!(error = %format!("{error:#}"), "HMI backend not started"),
        }
    }
    let server = serve_with(state, &listen, shutdown.clone(), extra_routes);
    tokio::pin!(server);
    let result = tokio::select! {
        result = &mut server => result,
        signal = signal::ctrl_c() => {
            if let Err(error) = signal {
                error!(%error, "failed to listen for Ctrl+C; shutting down");
            } else {
                info!("Ctrl+C received; stopping SNet console");
            }
            let _ = shutdown_sender.send(true);
            server.await
        }
    };
    // Also reached when the server fails to bind: stop the listeners too.
    let _ = shutdown_sender.send(true);
    while let Some(joined) = listeners.join_next().await {
        if let Err(error) = joined {
            warn!(%error, "SNet listener task failed during shutdown");
        }
    }
    if let Some(snapshot_worker) = snapshot_worker {
        if let Err(error) = snapshot_worker.await {
            warn!(%error, "SNet snapshot worker task failed during shutdown");
        }
    }
    if let Some(event_task) = event_task {
        if let Err(error) = event_task.await {
            warn!(%error, "SNet event sink task failed during shutdown");
        }
    }
    pool.close().await;
    result
}

async fn open_pool(path: Option<PathBuf>, no_migrate: bool) -> Result<sqlx::SqlitePool> {
    match (path, no_migrate) {
        (Some(path), true) => connect_read_only(&path).await,
        (Some(path), false) => {
            let pool = connect_at(&path)
                .await
                .with_context(|| format!("cannot open {}", path.display()))?;
            migrate(&pool).await?;
            Ok(pool)
        }
        (None, true) => connect_read_only(&database_path()?).await,
        (None, false) => {
            let pool = snet_store::connect().await?;
            migrate(&pool).await?;
            Ok(pool)
        }
    }
}

/// Keep one SNet listener alive until shutdown, retrying after failures such as
/// a missing interface or a multicast join error.
async fn listen_until_shutdown(
    connector: SnetConnector,
    events: mpsc::Sender<snet_collect::SnetEvent>,
    mut shutdown: watch::Receiver<bool>,
) {
    let source_id = connector.source_id().to_owned();
    loop {
        tokio::select! {
            result = connector.listen(events.clone()) => match result {
                Ok(()) => warn!(%source_id, "SNet listener stopped; retrying"),
                Err(error) => {
                    let text = format!("{error:#}");
                    if is_address_in_use(&text) {
                        error!(
                            %source_id,
                            "SNet listener 无法绑定：该 UDP 端口已被另一个进程占用（另一个 \
                             snet web / snet scan，或 UWin 的 SNet 服务）。用 `netstat -ano | \
                             findstr :46286` 找到 PID 并停掉，本进程 5 秒后自动重试。{text}"
                        );
                    } else {
                        error!(%source_id, error = %text, "SNet listener failed; retrying");
                    }
                }
            },
            _ = shutdown.changed() => break,
        }
        tokio::select! {
            _ = sleep(LISTENER_RETRY_DELAY) => {}
            _ = shutdown.changed() => break,
        }
    }
    info!(%source_id, "SNet listener stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::resolve_config;

    #[test]
    fn defaults_are_the_documented_listen_address_and_no_receivers() {
        let options = ConsoleOptions::new();
        assert!(options.listen.is_none() && options.database.is_none());
        assert!(!options.events && !options.no_migrate);

        let mut options = ConsoleOptions::new();
        options.no_migrate = true;
        let config = resolve_config(&options).unwrap();
        assert_eq!(config.listen, "127.0.0.1:8898");
        assert!(config.snet_connectors.is_empty());
    }

    #[test]
    fn nothing_to_receive_without_project_or_connector_refuses_with_usage() {
        let error = resolve_config(&ConsoleOptions::new())
            .unwrap_err()
            .to_string();
        assert!(error.contains("--project"));
        assert!(error.contains("--connector"));
        assert!(error.contains("--no-migrate"));
    }

    #[test]
    fn interface_flag_builds_a_receiver_and_sender_filter_needs_one() {
        let mut options = ConsoleOptions::new();
        options.interface_address = Some("192.0.2.10".into());
        options.allowed_senders = vec!["192.0.2.4".into()];
        let config = resolve_config(&options).unwrap();
        assert_eq!(config.snet_connectors.len(), 1);
        assert_eq!(config.snet_connectors[0].interface_address, "192.0.2.10");
        assert_eq!(config.snet_connectors[0].allowed_senders, ["192.0.2.4"]);

        let mut options = ConsoleOptions::new();
        options.allowed_senders = vec!["192.0.2.4".into()];
        let error = resolve_config(&options).unwrap_err().to_string();
        assert!(error.contains("--allowed-sender"));
    }

    #[test]
    fn connector_specs_replace_the_generated_receiver_and_validate() {
        let mut options = ConsoleOptions::new();
        options.connector_specs = vec![
            "id=a;interface=192.0.2.10;groups=225.10.10.0".into(),
            "id=b;interface=192.0.2.10;groups=225.10.11.0;bind=0.0.0.0:46287".into(),
        ];
        let config = resolve_config(&options).unwrap();
        assert_eq!(config.snet_connectors.len(), 2);
        assert_eq!(config.snet_connectors[0].id, "a");
        assert_eq!(config.snet_connectors[1].bind_address, "0.0.0.0:46287");

        let mut duplicate = ConsoleOptions::new();
        duplicate.connector_specs = vec![
            "id=a;interface=192.0.2.10".into(),
            "id=a;interface=192.0.2.10".into(),
        ];
        assert!(resolve_config(&duplicate).is_err());

        let mut conflict = ConsoleOptions::new();
        conflict.connector_specs = vec!["interface=192.0.2.10".into()];
        conflict.interface_address = Some("192.0.2.10".into());
        let error = resolve_config(&conflict).unwrap_err().to_string();
        assert!(error.contains("--interface-address"));

        let mut conflict = ConsoleOptions::new();
        conflict.connector_specs = vec!["interface=192.0.2.10".into()];
        conflict.allowed_senders = vec!["192.0.2.4".into()];
        assert!(resolve_config(&conflict).is_err());
    }

    #[test]
    fn project_only_launch_builds_a_receiver_with_the_default_interface() {
        let root = std::env::temp_dir().join(format!(
            "snet-web-project-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("Data01/rdb")).unwrap();
        let mut cfg = vec![0u8; 512];
        cfg[28..32].copy_from_slice(b"Test");
        cfg[412..416].copy_from_slice(b"CS2\0");
        std::fs::write(root.join("ProjectCfg.cfg"), cfg).unwrap();
        let mut base = vec![0u8; 76];
        base[8..12].copy_from_slice(&1u32.to_le_bytes());
        let mut record = vec![0u8; 52];
        record[8..13].copy_from_slice(b"TAG_A");
        base.extend_from_slice(&record);
        std::fs::write(root.join("Data01/rdb/base.db"), base).unwrap();

        let mut options = ConsoleOptions::new();
        options.project = Some(root.clone());
        let config = resolve_config(&options).unwrap();
        assert_eq!(config.snet_connectors.len(), 1);
        let connector = &config.snet_connectors[0];
        assert_eq!(connector.id, "Test");
        assert_eq!(connector.interface_address, "0.0.0.0");
        assert_eq!(connector.bind_address, "0.0.0.0:46286");
        assert_eq!(connector.multicast_groups.len(), 4);
        assert_eq!(
            connector.expected_project_id.as_deref(),
            Some("0x0000000000000000")
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn bad_listen_address_is_rejected() {
        let mut options = ConsoleOptions::new();
        options.no_migrate = true;
        options.listen = Some("not-an-address".into());
        let error = resolve_config(&options).unwrap_err().to_string();
        assert!(error.contains("listen"));
    }
}
