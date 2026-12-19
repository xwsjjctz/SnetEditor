//! `snet web`: the read-only console, plus the write console when it is explicitly armed.

use super::*;

/// Start the read-only console from `snet web`.
pub(super) async fn run_web_console(args: SnetWebArgs) -> Result<()> {
    snet_web::logging::init_logging(args.log_format);
    let mut options = console_options(&args);
    let config = snet_web::resolve_config(&options)?;

    // 写值 API：开关、目标、工程 ID、源地址、白名单、令牌全都配齐才挂载；
    // 缺任何一项都退回纯只读服务，并且永远不会碰 UDP 46601。
    if let Some((extra, writer)) = build_write_routes(&args, &config).await? {
        options.extra_routes = Some(extra);
        options.hmi_writer = writer.map(snet_web::HmiWriter);
    }
    snet_web::run_console_with_config(options, config).await
}

fn console_options(args: &SnetWebArgs) -> snet_web::ConsoleOptions {
    snet_web::ConsoleOptions {
        listen: args.listen.clone(),
        database: args.database.clone(),
        events: args.events,
        no_migrate: args.no_migrate,
        project: args.project.clone(),
        connector_specs: args.connector_specs.clone(),
        interface_address: args.interface_address.clone(),
        allowed_senders: args.allowed_senders.clone(),
        point_scales: args.point_scales.clone(),
        io_module_specs: args.io_module_specs.clone(),
        io_label_specs: args.io_label_specs.clone(),
        ..Default::default()
    }
}

/// 组装写值 API 路由；配置不完整时返回 `Ok(None)`，即纯只读服务。
/// 同一个写服务也作为 `/api/v2`（HMI）的写值通道返回（有工程时）。
async fn build_write_routes(
    args: &SnetWebArgs,
    config: &snet_web::WebConfig,
) -> Result<
    Option<(
        axum::Router,
        Option<std::sync::Arc<dyn snet_hmi::core::PointWriter>>,
    )>,
> {
    if !args.enable_write {
        return Ok(None);
    }
    let target = match snet_web_write::write_gate(
        args.enable_write,
        args.controller,
        args.project_id,
        args.src_ip,
    ) {
        Ok(target) => target,
        Err(missing) => {
            tracing::warn!("--enable-write 但{missing}，写值 API 未启用");
            return Ok(None);
        }
    };
    let snet_web_write::WriteTarget {
        controller,
        project_id,
        src_ip,
    } = target;
    let Some(token) = snet_web_write::write_token(std::env::var("SNET_WRITE_TOKEN").ok()) else {
        tracing::warn!("--enable-write 但未设置 SNET_WRITE_TOKEN，写值 API 未启用");
        return Ok(None);
    };
    // 白名单 = 显式 --allow（带量程，优先）+ --allow-ao 从 AO 输出模件派生的通道
    // （工程推导的标签 + --io-module/--io-label 手工覆盖）。
    let mut allow = snet_web_write::writer::parse_allow(&args.allow)
        .map_err(|error| anyhow::anyhow!("--allow 解析失败：{error}"))?;
    if args.allow_ao {
        let labels = snet_web::labels_for(config);
        let derived = ao_points_from_labels(&labels, &allow);
        tracing::info!(
            derived = derived.len(),
            "--allow-ao：从 AO 输出模件派生可写点"
        );
        allow.extend(derived);
    }
    let project = config.project.clone();
    if args.allow_faceplates {
        match &project {
            Some(project) => {
                let derived = crate::hmi_writer::faceplate_allowlist(project, &allow)?;
                tracing::info!(
                    derived = derived.len(),
                    "--allow-faceplates：面板操作用到的浮点点（按工程量程）加入白名单"
                );
                allow.extend(derived);
            }
            None => tracing::warn!("--allow-faceplates 需要 --project，已忽略"),
        }
    }
    if allow.is_empty() {
        tracing::warn!(
            "--enable-write 但白名单为空（既无 --allow 也无 --allow-ao 命中），写值 API 未启用"
        );
        return Ok(None);
    }
    let database = config.database.clone();
    let pool = match database {
        Some(path) => snet_store::connect_at(&path).await?,
        None => snet_store::connect().await?,
    };
    let audit_path = args
        .audit
        .clone()
        .unwrap_or_else(|| PathBuf::from("snet-write-audit.jsonl"));
    let options = snet_web_write::WriterOptions {
        src_ip,
        controller,
        project_id,
        allow,
        audit_path: audit_path.clone(),
        min_interval: Duration::from_millis(args.min_interval_ms),
        reply_timeout: Duration::from_millis(1500),
    };
    let service = snet_web_write::WriteService::start(options, true)?;
    // /api/v2 的写值通道：同一个服务（同一份白名单、最小间隔、审计 JSONL），只写浮点点。
    let hmi_writer: Option<std::sync::Arc<dyn snet_hmi::core::PointWriter>> = match &project {
        Some(project) => {
            let (station, floats) = crate::hmi_writer::float_points(project)?;
            Some(std::sync::Arc::new(
                crate::hmi_writer::WriteServiceWriter::new(service.clone(), station, floats),
            ))
        }
        None => None,
    };
    tracing::info!(
        controller = %controller,
        project_id = %format!("0x{project_id:016X}"),
        allow = service.allowlist().len(),
        audit = %audit_path.display(),
        "写值 API 已启用"
    );
    Ok(Some((
        snet_web_write::build_write_router(
            snet_web_write::WriteState {
                service,
                token: std::sync::Arc::new(token),
                audit_path,
            },
            pool,
        ),
        hmi_writer,
    )))
}

/// 从 AO 输出模件（`signal` 以 `AO` 开头）派生可写点：每个已接线通道一条，
/// 此选项假设 `index = module * 16 + channel`、量程 `0..100`。
/// 标签本身无法证明目标工程满足该假设。
///
/// 已在 `existing`（显式 `--allow`，带真实量程）里出现的 index 不覆盖，
/// 未接线（没有位号）的通道跳过。
fn ao_points_from_labels(
    labels: &[snet_web::IoModuleLabels],
    existing: &[snet_web_write::writer::AllowedPoint],
) -> Vec<snet_web_write::writer::AllowedPoint> {
    let taken: std::collections::HashSet<u16> = existing.iter().map(|point| point.index).collect();
    let mut points = Vec::new();
    for module in labels {
        let is_ao = module
            .signal
            .as_deref()
            .map(|signal| signal.trim_start().to_uppercase().starts_with("AO"))
            .unwrap_or(false);
        if !is_ao {
            continue;
        }
        for (channel, label) in module.channels.iter().enumerate() {
            let Some(tag) = label.tag.as_deref() else {
                continue; // 未接线
            };
            let index = u16::from(module.module) * 16 + channel as u16;
            if index > snet_protocol::MAX_WRITE_INDEX || taken.contains(&index) {
                continue;
            }
            points.push(snet_web_write::writer::AllowedPoint {
                index,
                tag: tag.to_string(),
                min: 0.0,
                max: 100.0,
                unit: String::new(),
            });
        }
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_ao_derives_wired_ao_channels_and_respects_explicit_allow() {
        let labels = snet_web::parse_io_overrides(
            &[
                "0:0::AO 4～20mA电流 输出模式".to_string(),
                "0:3::AI Pt100热电阻".to_string(),
            ],
            &[
                "0:0:0:TAG0410".to_string(),
                "0:0:2:TAG0303:液位".to_string(),
                "0:3:0:TAG0501".to_string(),
            ],
        )
        .unwrap();

        // 显式 allow 已占用 index 0（module0/ch0），派生时不应覆盖它。
        let explicit =
            snet_web_write::writer::parse_allow(&["0:TAG0410:0:100".to_string()]).unwrap();
        let derived = ao_points_from_labels(&labels, &explicit);

        // 只派生 AO 模件里已接线、且未被显式 allow 占用的通道：此例仅 module0/ch2 -> index 2。
        assert_eq!(derived.len(), 1);
        assert_eq!(derived[0].index, 2);
        assert_eq!(derived[0].tag, "TAG0303");
        assert_eq!(derived[0].min, 0.0);
        assert_eq!(derived[0].max, 100.0);
        // AI 模件、未接线通道、以及被显式占用的 index 0 都不在派生结果里。
        assert!(derived.iter().all(|point| point.index != 0));
    }
}
