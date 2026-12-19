//! Configuration and the shared state every `/api/v2` handler receives.

use crate::core::{
    event_bus, AuditSink, Authenticator, EventBus, LiveSource, PointWriter, SymbolResolver,
    TagRegistry,
};
use crate::{alarms, auth, history, live, ops, pictures, tags};
use snet_collect::SnapshotTap;
use sqlx::SqlitePool;
use std::{path::PathBuf, sync::Arc, time::Duration};

/// Start-up settings of the HMI backend.
#[derive(Clone)]
pub struct HmiConfig {
    /// UWin engineering project. `None` = no point table (tests, or a receive-only server).
    pub project: Option<PathBuf>,
    /// Existing directory for new, server-named offline project copies. Disabled by default.
    pub engineering_exports: Option<PathBuf>,
    /// Optional fixed reference project for read-only comparisons.
    pub engineering_baseline: Option<PathBuf>,
    /// Optional fixed offline capture for diagnostics.
    pub engineering_capture: Option<PathBuf>,
    /// Control-station folder with `apu/` and `rdb/` (default `Data01`, else the first).
    pub data_directory: Option<String>,
    /// UWin install `System` folder (block-type names); optional.
    pub system_dir: Option<PathBuf>,
    /// v1 read token; carrying it gives a viewer principal.
    pub read_token: Option<String>,
    /// The server only listens on a loopback address.
    pub listen_loopback: bool,
    /// First administrator `(user, password)` created when no user exists yet.
    pub bootstrap_admin: Option<(String, String)>,
    pub session_idle: Duration,
    pub session_max: Duration,
    /// Write path to the controller; `None` = the server cannot write at all.
    pub writer: Option<Arc<dyn PointWriter>>,
    /// **Tests only**: replaces the auth module's authenticator (see `testing::FixedPrincipal`).
    /// Never set by `snet web`.
    #[doc(hidden)]
    pub authenticator_override: Option<Arc<dyn Authenticator>>,
}

impl Default for HmiConfig {
    fn default() -> Self {
        Self {
            project: None,
            engineering_exports: None,
            engineering_baseline: None,
            engineering_capture: None,
            data_directory: None,
            system_dir: None,
            read_token: None,
            listen_loopback: true,
            bootstrap_admin: None,
            session_idle: Duration::from_secs(30 * 60),
            session_max: Duration::from_secs(12 * 3600),
            writer: None,
            authenticator_override: None,
        }
    }
}

impl std::fmt::Debug for HmiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HmiConfig")
            .field("project", &self.project)
            .field("data_directory", &self.data_directory)
            .field("listen_loopback", &self.listen_loopback)
            .field("read_token", &self.read_token.as_ref().map(|_| "<set>"))
            .field(
                "bootstrap_admin",
                &self.bootstrap_admin.as_ref().map(|(u, _)| u),
            )
            .field("writer", &self.writer.as_ref().map(|w| w.enabled()))
            .finish()
    }
}

struct Inner {
    pool: SqlitePool,
    config: HmiConfig,
    registry: Arc<TagRegistry>,
    bus: EventBus,
    live: Arc<live::LiveStore>,
    auth: Arc<auth::AuthService>,
    alarms: Arc<alarms::AlarmEngine>,
    ops: Arc<ops::OpsService>,
    history: Arc<history::HistoryService>,
    pictures: Arc<pictures::PictureService>,
}

/// Cheap to clone; the axum state of every `/api/v2` route.
#[derive(Clone)]
pub struct HmiState {
    inner: Arc<Inner>,
}

impl HmiState {
    /// Build the registry from `config.project` and start every module.
    pub async fn start(
        config: HmiConfig,
        pool: SqlitePool,
        tap: Option<&SnapshotTap>,
    ) -> anyhow::Result<Self> {
        let registry = tags::registry_from_project(&config)?;
        Self::start_with_registry(config, pool, registry, tap).await
    }

    /// Like [`HmiState::start`] with an explicit registry (tests use synthetic tags).
    pub async fn start_with_registry(
        config: HmiConfig,
        pool: SqlitePool,
        registry: TagRegistry,
        tap: Option<&SnapshotTap>,
    ) -> anyhow::Result<Self> {
        crate::migrate(&pool).await?;
        let registry = Arc::new(registry);
        let bus = event_bus();
        let live = live::LiveStore::start(
            registry.clone(),
            bus.clone(),
            tap.map(|tap| tap.subscribe()),
        );
        let auth = auth::AuthService::start(&pool, &config, bus.clone()).await?;
        let audit: Arc<dyn AuditSink> = auth.clone();
        let live_source: Arc<dyn LiveSource> = live.clone();
        let alarms = alarms::AlarmEngine::start(
            &pool,
            &config,
            registry.clone(),
            live_source.clone(),
            bus.clone(),
            audit.clone(),
            tap.map(|tap| tap.subscribe()),
        )
        .await?;
        let ops = ops::OpsService::start(
            &pool,
            &config,
            registry.clone(),
            live_source.clone(),
            bus.clone(),
            audit.clone(),
        )
        .await?;
        let history = history::HistoryService::start(&pool, &config, registry.clone()).await?;
        let symbols: Arc<dyn SymbolResolver> = ops.clone();
        let pictures =
            pictures::PictureService::start(&config, registry.clone(), live_source, symbols)
                .await?;
        Ok(Self {
            inner: Arc::new(Inner {
                pool,
                config,
                registry,
                bus,
                live,
                auth,
                alarms,
                ops,
                history,
                pictures,
            }),
        })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.inner.pool
    }
    pub fn config(&self) -> &HmiConfig {
        &self.inner.config
    }
    pub fn registry(&self) -> &Arc<TagRegistry> {
        &self.inner.registry
    }
    pub fn bus(&self) -> &EventBus {
        &self.inner.bus
    }
    pub fn live(&self) -> &Arc<live::LiveStore> {
        &self.inner.live
    }
    pub fn auth(&self) -> &Arc<auth::AuthService> {
        &self.inner.auth
    }
    pub fn alarms(&self) -> &Arc<alarms::AlarmEngine> {
        &self.inner.alarms
    }
    pub fn ops(&self) -> &Arc<ops::OpsService> {
        &self.inner.ops
    }
    pub fn history(&self) -> &Arc<history::HistoryService> {
        &self.inner.history
    }
    pub fn pictures(&self) -> &Arc<pictures::PictureService> {
        &self.inner.pictures
    }
    pub fn authenticator(&self) -> &dyn Authenticator {
        match &self.inner.config.authenticator_override {
            Some(over) => over.as_ref(),
            None => self.inner.auth.as_ref(),
        }
    }
    pub fn audit(&self) -> Arc<dyn AuditSink> {
        self.inner.auth.clone()
    }
}
