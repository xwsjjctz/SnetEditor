//! `snet-write`：带写能力的操作站服务。
//!
//! 读路径与只读 API 服务一致（组播 → SQLite → `/api/snet/*`），额外提供
//! `/api/write/*` 写接口。写能力默认关闭，必须同时给出
//! `--enable-write`、`--controller`、`--project-id`，并且点位在 `--allow` 白名单里。

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use snet_store::{connect_at, migrate};
use snet_web::ConsoleOptions;
use snet_web_write::writer::{
    parse_allow, write_gate, write_token, WriteService, WriteTarget, WriterOptions,
};
use snet_web_write::SfWriter;
use snet_web_write::WriteState;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};

#[derive(Parser, Debug)]
#[command(
    name = "snet-write",
    about = "SNet 写值服务：读走组播，写走 SF（独占 UDP 46601），默认只读"
)]
struct Args {
    /// UWin 工程目录：通道量程与通道标签从它推导
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,

    /// 本机 DCS 网卡地址（没有 --connector 时按工程生成一个接收器）
    #[arg(long, value_name = "IP")]
    interface_address: Option<String>,

    /// 接收器定义（可重复），格式同 `snet web --connector`
    #[arg(long = "connector", value_name = "SPEC")]
    connector_specs: Vec<String>,

    /// 只收这些来源 IP（可重复；只作用于按工程生成的接收器）
    #[arg(long = "allowed-sender", value_name = "IP")]
    allowed_senders: Vec<String>,

    /// 手工量程覆盖（可重复）：`packed_index:low:high:invert`
    #[arg(long = "point-scale", value_name = "INDEX:LOW:HIGH:INVERT")]
    point_scales: Vec<String>,

    /// 手工模件信息覆盖（可重复）：`station:module[:model[:signal]]`
    #[arg(long = "io-module", value_name = "STATION:MODULE[:MODEL[:SIGNAL]]")]
    io_module_specs: Vec<String>,

    /// 手工通道标签覆盖（可重复）：`station:module:channel:tag[:name]`
    #[arg(long = "io-label", value_name = "STATION:MODULE:CHANNEL:TAG[:NAME]")]
    io_label_specs: Vec<String>,

    /// HTTP 监听地址
    #[arg(long)]
    listen: Option<String>,

    /// SQLite 数据库路径
    #[arg(long)]
    database: Option<PathBuf>,

    /// 开启写能力（默认只读）
    #[arg(long)]
    enable_write: bool,

    /// 主控制器地址，例如 198.51.100.4
    #[arg(long)]
    controller: Option<Ipv4Addr>,

    /// 工程 ID，例如 0x0123456789ABCDEF
    #[arg(long, value_parser = parse_u64)]
    project_id: Option<u64>,

    /// 本机源地址，必须落在控制器认可的网段（现场为 192.0.2.0/24）
    #[arg(long)]
    src_ip: Option<Ipv4Addr>,

    /// 可写点：`index:位号:下限:上限`，可重复；不给则一个都不能写
    #[arg(long = "allow", value_name = "INDEX:TAG:MIN:MAX")]
    allow: Vec<String>,

    /// 审计日志（JSONL）
    #[arg(long, default_value = "snet-write-audit.jsonl")]
    audit: PathBuf,

    /// 两次写之间的最小间隔（毫秒）
    #[arg(long, default_value_t = 800)]
    min_interval_ms: u64,

    /// 等待控制器回执的超时（毫秒）
    #[arg(long, default_value_t = 1500)]
    reply_timeout_ms: u64,

    /// 只绑定探针：建链成功后退出，不发任何数据帧
    #[arg(long)]
    probe: bool,
}

fn parse_u64(text: &str) -> Result<u64, std::num::ParseIntError> {
    let trimmed = text.trim();
    match trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => trimmed.parse(),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info,sqlx=warn".to_string()))
        .init();
    let args = Args::parse();

    // 写能力的门：开关 + 控制器 + 工程 ID + 源地址，缺一个就退回只读，并说清楚缺什么。
    let gate = write_gate(
        args.enable_write,
        args.controller,
        args.project_id,
        args.src_ip,
    );
    if let (true, Err(missing)) = (args.enable_write, gate) {
        warn!("--enable-write 但{missing}，退回只读模式");
    }
    let write_enabled = gate.is_ok();
    let allow = parse_allow(&args.allow).map_err(|error| anyhow!("--allow {error}"))?;
    if write_enabled && allow.is_empty() {
        warn!("写能力已开启但白名单为空：所有写请求都会被拒绝");
    }

    let Some(token) = write_token(std::env::var("SNET_WRITE_TOKEN").ok()) else {
        bail!(
            "必须设置 SNET_WRITE_TOKEN（读写共用令牌）。写服务不允许无鉴权运行。\n\
             例：set SNET_WRITE_TOKEN=长随机串  然后重新启动。"
        );
    };
    // 只读 API 服务也复用同一个令牌。
    std::env::set_var("SNET_READ_TOKEN", &token);

    if args.probe {
        let controller = args.controller.context("--probe 需要 --controller")?;
        let project_id = args.project_id.context("--probe 需要 --project-id")?;
        let src_ip = args.src_ip.context("--probe 需要 --src-ip")?;
        let mut writer =
            SfWriter::bind_with_timeout(src_ip, Duration::from_millis(args.reply_timeout_ms))?;
        let conn = writer.connect(
            std::net::SocketAddrV4::new(controller, snet_protocol::SF_SLAVE_PORT),
            project_id,
        )?;
        println!("建链成功：connID={conn}，未发送任何数据帧。");
        return Ok(());
    }

    let options = ConsoleOptions {
        listen: args.listen.clone(),
        database: args.database.clone(),
        project: args.project.clone(),
        connector_specs: args.connector_specs.clone(),
        interface_address: args.interface_address.clone(),
        allowed_senders: args.allowed_senders.clone(),
        point_scales: args.point_scales.clone(),
        io_module_specs: args.io_module_specs.clone(),
        io_label_specs: args.io_label_specs.clone(),
        ..Default::default()
    };
    let web_config = snet_web::resolve_config(&options)
        .context("snet-write 需要 --project / --interface-address / --connector 之一")?;

    let listen = web_config.listen.clone();
    let database = web_config.database.clone();
    let pool = match database {
        Some(path) => {
            let pool = connect_at(&path)
                .await
                .with_context(|| format!("无法打开 {}", path.display()))?;
            migrate(&pool).await?;
            pool
        }
        None => {
            let pool = snet_store::connect().await?;
            migrate(&pool).await?;
            pool
        }
    };

    // 只读模式下写线程从不建链，这里的占位地址不会被用到。
    let target = gate.unwrap_or(WriteTarget {
        controller: Ipv4Addr::LOCALHOST,
        project_id: 0,
        src_ip: Ipv4Addr::LOCALHOST,
    });
    let options = WriterOptions {
        src_ip: target.src_ip,
        controller: target.controller,
        project_id: target.project_id,
        allow,
        audit_path: args.audit.clone(),
        min_interval: Duration::from_millis(args.min_interval_ms),
        reply_timeout: Duration::from_millis(args.reply_timeout_ms),
    };
    let controller_ip = options.controller;
    let project_id_value = options.project_id;
    let service = WriteService::start(options, write_enabled)?;

    let (shutdown_sender, shutdown) = watch::channel(false);
    let mut tasks = tokio::task::JoinSet::new();

    // 读路径：组播接收 + 快照落库，与只读 API 服务完全相同。
    let (snapshot_sender, snapshot_receiver) = mpsc::channel(128);
    tasks.spawn(snet_collect::run_snet_snapshot_worker(
        pool.clone(),
        snapshot_receiver,
    ));
    let (event_sender, event_receiver) = mpsc::channel(64);
    tasks.spawn(async move {
        let mut discarded = event_receiver;
        while discarded.recv().await.is_some() {}
    });
    for connector in web_config
        .snet_connectors
        .iter()
        .filter(|c| c.enabled)
        .cloned()
    {
        let connector =
            snet_collect::SnetConnector::with_snapshot_sender(connector, snapshot_sender.clone())
                .context("无效的 SNet 连接器配置")?;
        let events = event_sender.clone();
        let mut shutdown_rx = shutdown.clone();
        tasks.spawn(async move {
            loop {
                tokio::select! {
                    result = connector.listen(events.clone()) => {
                        if let Err(error) = result {
                            error!(error = %format!("{error:#}"), "SNet 组播监听失败，5 秒后重试");
                        }
                    }
                    _ = shutdown_rx.changed() => break,
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }
    drop(snapshot_sender);
    drop(event_sender);

    let labels = snet_web::labels_for(&web_config);
    let scales = snet_web::scales_for(&web_config);
    let state = snet_web::ServerState::new(pool.clone())
        .with_read_token(Some(token.clone()))
        .with_io_labels(labels)
        .with_channel_scales(scales);
    let router = snet_web::build_router(state).merge(snet_web_write::routes::build_write_router(
        WriteState {
            service: service.clone(),
            token: std::sync::Arc::new(token.clone()),
            audit_path: args.audit.clone(),
        },
        pool.clone(),
    ));

    let address: std::net::SocketAddr = listen
        .parse()
        .with_context(|| format!("监听地址无效：{listen}"))?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("无法监听 {listen}"))?;
    info!(
        listen = %listen,
        write_enabled,
        allow = service.allowlist().len(),
        audit = %args.audit.display(),
        "SNet write API started"
    );
    if write_enabled {
        info!(
            "写能力已开启：目标控制器 {}，工程 ID 0x{:016X}",
            controller_ip, project_id_value
        );
    } else {
        info!("只读模式：所有 /api/write/value 请求都会被拒绝");
    }

    let server = axum::serve(listener, router).with_graceful_shutdown(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_sender.send(true);
    });
    server.await.context("HTTP 服务异常")?;

    while let Some(joined) = tasks.join_next().await {
        if let Err(error) = joined {
            warn!(%error, "后台任务异常退出");
        }
    }
    Ok(())
}
