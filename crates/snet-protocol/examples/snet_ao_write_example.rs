//! 运行时 AO 写值示例：构造一条 SF/PDO Tag 写报文，用来改变一个模拟量输出
//! （AO，现场 4~20mA）点的值，典型用途是设定阀门开度。
//!
//! 这是一个**显式启用**的脚手架，默认不构建。dry-run 只打印报文：
//!   cargo run -p snet-protocol --features sf-write --example snet_ao_write_example -- \
//!       --info-id 0x00000123 --value 50.0
//!
//! 真正发包必须同时给出写开关、目标控制器和控制器工程 ID：
//!   cargo run -p snet-protocol --features sf-write --example snet_ao_write_example -- \
//!       --send --enable-write --to 203.0.113.2 --project-id 0x1122334455667788 \
//!       --info-id 0x00000123 --value 50.0
//!
//! 发包时默认先走 SF 建链握手（cmd=1 → 2 → 3），再发 cmd=4 数据帧并等回执；
//! `--no-handshake` 可跳回旧的“冷发一帧”行为，仅用于对比抓包。
//!
//! 也可用环境变量 `SNET_ENABLE_WRITE=1` 代替 `--enable-write`。
//!
//! 核对一条抓到的真实写值报文（只读、不联网）：
//!   cargo run -p snet-protocol --example snet_sf_verify -- <hex>
//! 它会重算外层 CRC32 与内层链式滚动 CRC、判断载荷是明文还是加密、并解出每条
//! Tag 记录的 InfoID / 值类型 / 属性 / 值。
//!
//! ---------------------------------------------------------------------------
//! 这是一个**脚手架**，把 local notes 里记录的 UWin
//! 写值结构固化成可运行、可和真实抓包逐字节对照的代码。
//! 以下几点**尚未在真实报文上验证**，用前务必知情（详见 snet-control-roadmap.md）：
//!
//!   1. InfoID：来自工程 `base.db` 每个点记录的头 4 字节，仓库已解析为
//!      `info_id`（packed_index=低16位，值类型=bit22..23）。用
//!      `snet project import` 导入目标工程后，按位号查出该 AO 点的 info_id 填进来。
//!      唯一待确认：上位机写值前是否对它再做变换——拿一次真实写值抓包
//!      逐字节对一下即可。另外现场控制器运行的工程 ID 与本地副本可能不一致
//!      （见 docs 现场分析），要用**控制器实际运行的那份工程**。
//!   2. 连接注册：握手已按 UWin 报文的字节布局实现——状态 0..3，先由
//!      cmd=1/2/3 控制帧建立连接，之后才发 cmd=4 数据帧，cmd=5 为心跳；
//!      `ushConnID` / `unSeq` 参与校验，控制帧的 `unSeq` 为 0。回执状态字节
//!      `0`=OK、`1`=cmd 错、`3`=connID 错、`4`=unSeq 错、`5`=dtype 错、`6`=记录
//!      CRC 错。**回执固定回到 UDP 46601**，所以握手要求本机绑 46601
//!      （UWin 运行时会占用该端口，二者不能同时跑）。
//!   3. 内层滚动 CRC：语义——种子直接当 CRC 寄存器，返回取反值，
//!      再作为下一块的种子；首块种子 `0xFFFFFFFF` 等价于标准 CRC-32/ISO-HDLC。
//!   4. 加密：SF 写载荷按目前记录为**明文**（未见 BlackBox 包裹），但未证实。
//!   5. 值单位：网络上送的是点的**工程值**（由 double 转 float32），不是
//!      直接的 mA。AO 阀门开度通常是 0~100（%），由模件按量程映射到 4~20mA。
//!   6. 强制标志位：已由 UWin 自身的置强制/解强制报文确认——Tag flags 低字节
//!      的 `0x0C`=置强制、`0x04`=解强制（不是 `0xC0`/`0x40`）；位 0..1 仍是
//!      值类型（0=float32，1=int32）。
//! ---------------------------------------------------------------------------

mod common;

use anyhow::{anyhow, bail, Result};
use std::net::UdpSocket;

struct Options {
    target_ip: String,
    target_explicit: bool,
    info_id: u32,
    /// Tag 记录偏移 0x04 的 2 字节字段：低 2 位为值类型（0=float32,1=int32），
    /// 低字节的 bit 2..3 承载操作标志（抓包看：0x0C=置强制，0x04=解强制）。
    flags: u16,
    attribute: u16,
    /// 点值的原始 4 字节（float32 或 int32 的小端表示）。
    value_bytes: [u8; 4],
    seq: u32,
    conn_id: u16,
    project_id: u64,
    project_id_explicit: bool,
    src_port: u16,
    src_ip: Option<std::net::Ipv4Addr>,
    spblk: bool,
    record_hex: Option<[u8; 16]>,
    /// `--hold-seconds`: keep the SF session open and re-send the data frame.
    hold_seconds: u64,
    /// `--hold-interval-ms`: spacing between re-sends.
    hold_interval_ms: u64,
    /// `--alt-record-hex`: alternate record, sent on every other beat (force frame).
    alt_record: Option<[u8; 16]>,
    /// `--dtype N`: override the StatPDO dtype (1=Tag value write, 2=SpBlk force).
    dtype: Option<u8>,
    send: bool,
    enable_write: bool,
    /// `--probe`: only bring up the SF session (cmd=1/2/3), send no data frame.
    probe: bool,
    /// Run the cmd=1/2/3 SF connection handshake before the data frame.
    handshake: bool,
    timeout_ms: u64,
    retries: u32,
}

fn main() -> Result<()> {
    let mut options = parse_args()?;

    let mut datagram = if options.probe {
        None
    } else {
        Some(common::build_ao_write_datagram(&common::WriteRequest {
            project_id: options.project_id,
            info_id: options.info_id,
            flags: options.flags,
            attribute: options.attribute,
            value_bytes: options.value_bytes,
            seq: options.seq,
            conn_id: options.conn_id,
            spblk: options.spblk,
            record: options.record_hex,
            dtype: options.dtype,
        }))
    };

    if let Some(datagram) = datagram.as_deref() {
        print_annotated(datagram, &options);
    }

    if options.send {
        // 两个独立开关：编译期 feature + 运行期 --enable-write/环境变量。
        if !options.enable_write {
            bail!("拒绝发送：需要 --enable-write 或 SNET_ENABLE_WRITE=1（默认只做 dry-run）");
        }
        if !options.target_explicit {
            bail!("拒绝发送：--send 必须显式给出 --to <controller-ip>");
        }
        if !options.project_id_explicit {
            bail!("拒绝发送：--send 必须显式给出 --project-id <0x...>");
        }

        eprintln!(
            "!!! {}：本机:{} -> {}:{}{}",
            if options.probe {
                "只建链探针（不发数据帧、不写值）"
            } else {
                "写值发包（会改变控制器输出）"
            },
            options.src_port,
            options.target_ip,
            common::SF_SLAVE_PORT,
            if options.probe {
                String::new()
            } else {
                format!(
                    "，InfoID=0x{:08X}，值={}",
                    options.info_id,
                    f32::from_le_bytes(options.value_bytes)
                )
            }
        );

        let bind_addr = match options.src_ip {
            Some(ip) => (ip, options.src_port),
            None => (std::net::Ipv4Addr::UNSPECIFIED, options.src_port),
        };
        let socket = UdpSocket::bind(bind_addr).map_err(|e| {
            anyhow!(
                "bind 源端口 {} 失败（UWin 运行时会占用 {}）：{e}",
                options.src_port,
                common::SF_MASTER_PORT
            )
        })?;
        let timeout = std::time::Duration::from_millis(options.timeout_ms);
        socket.set_read_timeout(Some(timeout))?;
        let target: std::net::SocketAddr =
            format!("{}:{}", options.target_ip, common::SF_SLAVE_PORT)
                .parse()
                .map_err(|e| anyhow!("--to 不是有效 IPv4 地址：{e}"))?;

        if options.handshake {
            if options.src_port != common::SF_MASTER_PORT {
                eprintln!(
                    "! 非标准源端口 {}（Slave 可能把回执发回 {}，观察是否收到）",
                    options.src_port,
                    common::SF_MASTER_PORT
                );
            }
            let conn = run_handshake(&socket, target, options.project_id, &options)?;
            eprintln!("协商 connID={conn}（UWin 用 1，数据帧必须带同一个值）");
            // The slave rejects data frames whose connID differs from the
            // session id agreed during cmd=2, so rebuild the frame with it.
            options.conn_id = conn;
            datagram = Some(common::build_ao_write_datagram(&common::WriteRequest {
                project_id: options.project_id,
                info_id: options.info_id,
                flags: options.flags,
                attribute: options.attribute,
                value_bytes: options.value_bytes,
                seq: options.seq,
                conn_id: conn,
                spblk: options.spblk,
                record: options.record_hex,
                dtype: options.dtype,
            }));
            if options.probe {
                eprintln!("探针结束：会话已建立并收到全部回执，**未发送任何数据帧**。");
                return Ok(());
            }
            if options.hold_seconds > 0 {
                run_hold(&socket, target, &options)?;
                return Ok(());
            }
            let datagram = datagram
                .as_deref()
                .ok_or_else(|| anyhow!("内部错误：缺少数据帧"))?;
            let reply = exchange(
                &socket,
                target,
                options.project_id,
                &options,
                datagram,
                common::STATPDO_CMD,
            )?;
            match reply.inner.as_ref() {
                Some(inner) => {
                    eprintln!(
                        "写值回执：cmd=4 dtype={} status=0（{}），ack unSeq={}，ushConnID={}",
                        inner.dtype,
                        common::status_text(0),
                        inner.seq,
                        inner.conn_id
                    );
                    if inner.dtype != common::STATPDO_DTYPE_TAG {
                        eprintln!("! 回执 dtype={} 与发送的 Tag 帧不一致", inner.dtype);
                    }
                    if inner.seq != options.seq {
                        eprintln!(
                            "! 回执 unSeq={} 与发送的 unSeq={} 不一致（对端按 seq+1 校验）",
                            inner.seq, options.seq
                        );
                    }
                }
                None => bail!("回执里没有 StatPDO 内层帧"),
            }
        } else {
            let datagram = datagram
                .as_deref()
                .ok_or_else(|| anyhow!("内部错误：缺少数据帧"))?;
            let sent = socket.send_to(datagram, target)?;
            eprintln!(
                "已发送 {sent} 字节到 {target}（源端口 {}）。",
                options.src_port
            );
            eprintln!("注意：--no-handshake 未做建链，也未等待回执；报文很可能被静默丢弃。");
        }
    } else {
        eprintln!(
            "dry-run：未发包。加 --send --enable-write 以及显式 --to/--project-id 才会真正发送。"
        );
    }
    Ok(())
}

/// `--hold-seconds`: keep one SF session alive and re-send the record at a
/// fixed cadence, optionally alternating with a second record (`--alt-record-hex`).
/// This reproduces what UWin does when a point value is forced: the written
/// value is pushed again every beat so the scan cannot overwrite it.
fn run_hold(socket: &UdpSocket, target: std::net::SocketAddr, options: &Options) -> Result<()> {
    let interval = std::time::Duration::from_millis(options.hold_interval_ms.max(50));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(options.hold_seconds);
    socket.set_read_timeout(Some(std::time::Duration::from_millis(250)))?;
    let mut seq = options.seq;
    let mut beats: u64 = 0;
    let mut accepted: u64 = 0;
    while std::time::Instant::now() < deadline {
        let use_alt = options.alt_record.is_some() && beats % 2 == 1;
        let request = common::WriteRequest {
            project_id: options.project_id,
            info_id: options.info_id,
            flags: options.flags,
            attribute: options.attribute,
            value_bytes: options.value_bytes,
            seq,
            conn_id: options.conn_id,
            spblk: options.spblk,
            record: if use_alt {
                options.alt_record
            } else {
                options.record_hex
            },
            dtype: options.dtype,
        };
        let datagram = common::build_ao_write_datagram(&request);
        socket.send_to(&datagram, target)?;
        beats += 1;
        match wait_reply(socket, target, options.project_id) {
            Ok(Some((_raw, reply))) => {
                if let Some(inner) = reply.inner.as_ref() {
                    if inner.status == 0 {
                        accepted += 1;
                    }
                }
            }
            Ok(None) => eprintln!("  beat {beats}: 无回执"),
            Err(error) => eprintln!("  beat {beats}: {error}"),
        }
        seq = seq.wrapping_add(1);
        std::thread::sleep(interval);
    }
    eprintln!(
        "保持 {0} 秒结束：共 {beats} 拍，{accepted} 拍被接受（status=0）。",
        options.hold_seconds
    );
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// SF 建链：cmd=1 → cmd=2 → cmd=3，对应 UWin 主站的状态 0→1→2→3。
/// 控制帧的 `unSeq` 为 0，`ushConnID` 在回执里回填（UWin 创建会话时传 0，
/// 因此实际会话多半一直是 0）。
fn run_handshake(
    socket: &UdpSocket,
    target: std::net::SocketAddr,
    project_id: u64,
    options: &Options,
) -> Result<u16> {
    // A previous run may leave the slave in state 3 (there is no close
    // command), so the first cmd=1 is answered with status=1. The slave resets
    // to state 0 on that error, so restarting the whole sequence recovers.
    let attempts = options.retries.max(1);
    let mut last = String::new();
    for attempt in 1..=attempts {
        match handshake_once(socket, target, project_id, options) {
            Ok(conn) => return Ok(conn),
            Err(error) if attempt < attempts => {
                eprintln!(
                    "握手失败（{error}），对端应已复位到状态 0；整轮重试 {attempt}/{attempts}"
                );
                last = error.to_string();
            }
            Err(error) => return Err(error),
        }
    }
    bail!("握手失败：{last}")
}

fn handshake_once(
    socket: &UdpSocket,
    target: std::net::SocketAddr,
    project_id: u64,
    options: &Options,
) -> Result<u16> {
    // The slave echoes whatever connID the master proposes, so the seed value
    // is ours to choose. UWin seeds 1 for its primary controller link.
    let mut conn_id = 0u16;
    let proposed = if options.conn_id == 0 {
        1
    } else {
        options.conn_id
    };
    let steps = [
        (common::SF_CMD_CONNECT, "cmd=1 申请连接"),
        (common::SF_CMD_CONNECT_ACK, "cmd=2 确认 connID"),
        (common::SF_CMD_CONNECT_DONE, "cmd=3 进入数据态"),
    ];
    for (index, (cmd, label)) in steps.iter().enumerate() {
        let frame = common::build_sf_control(project_id, *cmd, conn_id);
        eprintln!("[握手 {}/3] {label}，ushConnID={conn_id}", index + 1);
        let reply = exchange(socket, target, project_id, options, &frame, *cmd)?;
        let Some(inner) = reply.inner else {
            bail!("握手回执缺少 StatPDO 内层帧");
        };
        conn_id = inner.conn_id;
        // cmd=1 is answered with connID 0; the master then proposes its own
        // session id in cmd=2 and the slave adopts it (UWin uses 1 per link).
        if index == 0 {
            conn_id = proposed;
        }
        eprintln!(
            "[握手 {}/3] 回执 cmd={} status=0（{}）connID={conn_id}",
            index + 1,
            inner.cmd,
            common::status_text(inner.status)
        );
    }
    eprintln!("握手完成：ushConnID={conn_id}，数据帧 unSeq 从 1 开始。");
    Ok(conn_id)
}

/// 发一帧并等一个结构合法的回执；超时按 `--retries` 重发，状态码非 0 直接报错。
fn exchange(
    socket: &UdpSocket,
    target: std::net::SocketAddr,
    project_id: u64,
    options: &Options,
    frame: &[u8],
    expect_cmd: u8,
) -> Result<common::ParsedSf> {
    let attempts = options.retries.max(1);
    let mut last = String::from("未收到任何回执");
    for attempt in 1..=attempts {
        let sent = socket.send_to(frame, target)?;
        eprintln!(
            "  发送 cmd={} unSeq={}（{sent} 字节）第 {attempt}/{attempts} 次：{}",
            frame.get(0x18).copied().unwrap_or(0),
            u32::from_le_bytes([frame[0x1C], frame[0x1D], frame[0x1E], frame[0x1F]]),
            hex(frame)
        );
        match wait_reply(socket, target, project_id)? {
            None => {
                last = format!("{} ms 内无回执", options.timeout_ms);
                eprintln!("  … {last}，重发");
            }
            Some((raw, reply)) => {
                eprintln!("  回执 {} 字节：{}", raw.len(), hex(&raw));
                validate_outer(&reply)?;
                let Some(inner) = reply.inner.as_ref() else {
                    bail!("回执缺少 StatPDO 内层帧");
                };
                if !inner.header_crc_ok {
                    bail!("回执内层头 CRC 不匹配");
                }
                if inner.cmd != expect_cmd {
                    last = format!("回执 cmd={}，期望 {expect_cmd}", inner.cmd);
                    eprintln!("  … {last}，重发");
                    continue;
                }
                if inner.status != 0 {
                    bail!(
                        "控制器返回 status={}（{}）。对端已把连接状态复位到 0，应从 cmd=1 重新握手，而不是重发同一帧。",
                        inner.status,
                        common::status_text(inner.status)
                    );
                }
                return Ok(reply);
            }
        }
    }
    bail!("{attempts} 次尝试均失败：{last}")
}

fn validate_outer(reply: &common::ParsedSf) -> Result<()> {
    if reply.cmd != common::SF_CMD {
        bail!("回执外层 uchCmd=0x{:02X}，不是 0x1E", reply.cmd);
    }
    if reply.dtype != common::SF_DTYPE {
        bail!("回执外层 uchDType=0x{:02X}，不是 0x01", reply.dtype);
    }
    if reply.version < 3 {
        bail!("回执外层版本={}，小于 3", reply.version);
    }
    if !reply.outer_crc_ok {
        bail!("回执外层 CRC32 不匹配");
    }
    Ok(())
}

/// 等一个来自目标主机、工程 ID 能对上的 SF 回执；超时返回 `None`。
fn wait_reply(
    socket: &UdpSocket,
    target: std::net::SocketAddr,
    project_id: u64,
) -> Result<Option<(Vec<u8>, common::ParsedSf)>> {
    let mut buf = [0u8; 2048];
    loop {
        let (len, from) = match socket.recv_from(&mut buf) {
            Ok(value) => value,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None)
            }
            // Windows 把 ICMP 端口不可达报成 10054/10061；对“对端没开机/没服务”
            // 这种情形按“无回执”处理，而不是直接崩掉。
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                eprintln!("  （对端端口不可达：{error}）");
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        if from.ip() != target.ip() {
            eprintln!("  （忽略来自 {from} 的 {} 字节，非目标主机）", len);
            continue;
        }
        let bytes = buf[..len].to_vec();
        let Ok(parsed) = common::parse_sf_datagram(&bytes) else {
            eprintln!("  （来自 {from} 的 {len} 字节无法解析为 SF 帧，已忽略）");
            continue;
        };
        if parsed.project_id != Some(project_id) {
            eprintln!("  （忽略工程 ID 不匹配的回执：{:?}）", parsed.project_id);
            continue;
        }
        return Ok(Some((bytes, parsed)));
    }
}

fn print_annotated(datagram: &[u8], options: &Options) {
    println!("# AO 写值报文（{} 字节）", datagram.len());
    println!(
        "# 写开关：{}",
        if options.enable_write {
            "已启用"
        } else {
            "未启用（--send 会被拒绝）"
        }
    );
    println!(
        "# 目标：{}:{}  源端口：{}",
        options.target_ip,
        common::SF_SLAVE_PORT,
        options.src_port
    );
    println!(
        "# InfoID=0x{:08X} attr={} flags=0x{:04X}",
        options.info_id, options.attribute, options.flags
    );
    println!(
        "# 值(float32)={}  值(原始4字节LE)={:02X?}",
        f32::from_le_bytes(options.value_bytes),
        options.value_bytes
    );
    print!("# hex: ");
    for byte in datagram {
        print!("{byte:02x}");
    }
    println!();
    if options.handshake {
        for (index, cmd) in [
            common::SF_CMD_CONNECT,
            common::SF_CMD_CONNECT_ACK,
            common::SF_CMD_CONNECT_DONE,
        ]
        .iter()
        .enumerate()
        {
            let frame = common::build_sf_control(options.project_id, *cmd, options.conn_id);
            println!("# 握手 {}/3 cmd={cmd} hex: {}", index + 1, hex(&frame));
        }
    }
}

fn parse_args() -> Result<Options> {
    let mut target_ip = "203.0.113.2".to_string();
    let mut target_explicit = false;
    let mut info_id: Option<u32> = None;
    let mut value_f32: Option<f32> = None;
    let mut value_i32: Option<i32> = None;
    let mut attribute = common::ATTR_WRITE_VALUE;
    let mut flags: Option<u16> = None;
    let mut value_type: u16 = 0; // 0=float32,1=int32
    let mut force: Option<bool> = None;
    let mut seq: u32 = 1;
    let mut conn_id: u16 = 0;
    let mut project_id = common::DEFAULT_PROJECT_ID;
    let mut project_id_explicit = false;
    let mut src_ip: Option<std::net::Ipv4Addr> = None;
    let mut spblk = false;
    let mut record_hex: Option<[u8; 16]> = None;
    let mut hold_seconds: u64 = 0;
    let mut hold_interval_ms: u64 = 500;
    let mut alt_record: Option<[u8; 16]> = None;
    let mut dtype: Option<u8> = None;
    let mut src_port = common::SF_MASTER_PORT;
    let mut send = false;
    let mut probe = false;
    let mut handshake = true;
    let mut timeout_ms = 2000u64;
    let mut retries = 3u32;
    let mut enable_write = std::env::var("SNET_ENABLE_WRITE")
        .map(|value| value == "1")
        .unwrap_or(false);

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut next = || args.next().ok_or_else(|| anyhow!("{arg} 需要一个值"));
        match arg.as_str() {
            "--to" => {
                target_ip = next()?;
                target_explicit = true;
            }
            "--info-id" => info_id = Some(parse_u32(&next()?)?),
            "--value" => value_f32 = Some(next()?.parse()?),
            "--int" => {
                value_i32 = Some(next()?.parse()?);
                value_type = 1;
            }
            "--attribute" => attribute = next()?.parse()?,
            "--flags" => flags = Some(parse_u32(&next()?)? as u16),
            "--force" => force = Some(true),
            "--unforce" => force = Some(false),
            "--seq" => seq = next()?.parse()?,
            "--conn-id" => conn_id = next()?.parse()?,
            "--project-id" => {
                project_id = parse_u64(&next()?)?;
                project_id_explicit = true;
            }
            "--src-port" => src_port = next()?.parse()?,
            "--src-ip" => src_ip = Some(next()?.parse()?),
            "--spblk" => spblk = true,
            "--hold-seconds" => hold_seconds = next()?.parse()?,
            "--hold-interval-ms" => hold_interval_ms = next()?.parse()?,
            "--dtype" => dtype = Some(next()?.parse()?),
            "--alt-record-hex" => {
                let h = next()?;
                let raw: Vec<u8> = (0..h.len() / 2)
                    .map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap_or(0))
                    .collect();
                let mut arr = [0u8; 16];
                arr.copy_from_slice(&raw[..16.min(raw.len())]);
                alt_record = Some(arr);
            }
            "--record-hex" => {
                let h = next()?;
                let raw: Vec<u8> = (0..h.len() / 2)
                    .map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap_or(0))
                    .collect();
                let mut arr = [0u8; 16];
                arr.copy_from_slice(&raw[..16.min(raw.len())]);
                record_hex = Some(arr);
            }
            "--timeout-ms" => timeout_ms = next()?.parse()?,
            "--retries" => retries = next()?.parse()?,
            "--no-handshake" => handshake = false,
            "--handshake" => handshake = true,
            "--send" => send = true,
            "--probe" => {
                probe = true;
                send = true;
            }
            "--enable-write" => enable_write = true,
            "-h" | "--help" => {
                eprintln!(
                    "必填：--info-id；值：--value <f32> 或 --int <i32>。\n\
                     发包：--send 还需 --enable-write（或 SNET_ENABLE_WRITE=1）、\n\
                     显式 --to <controller-ip>、显式 --project-id <0x...>。\n\
                     发包默认先做 SF 建链（cmd=1/2/3）并等回执，本机须绑 UDP {}；\n\
                     --probe 只建链、不发数据帧（不写值）；\n\
                     --no-handshake 回到“冷发一帧”仅用于对比；\n\
                     --timeout-ms <ms>（默认 2000）/ --retries <n>（默认 3）。\n\
                     只读核对抓包：cargo run -p snet-protocol --example snet_sf_verify -- <hex>",
                    common::SF_MASTER_PORT
                );
                std::process::exit(0);
            }
            "--verify" => {
                return Err(anyhow!(
                    "--verify 已拆到只读示例：cargo run -p snet-protocol --example snet_sf_verify -- <hex>",
                ));
            }
            other => return Err(anyhow!("未知参数：{other}")),
        }
    }

    let info_id = match info_id {
        Some(value) => value,
        None if probe => 0,
        None => {
            return Err(anyhow!(
                "缺少 --info-id（可用 `snet project import` 导入目标工程后按位号查 info_id）"
            ))
        }
    };
    let value_bytes = match (value_f32, value_i32) {
        (Some(v), None) => v.to_le_bytes(),
        (None, Some(v)) => v.to_le_bytes(),
        (None, None) if probe => [0u8; 4],
        (None, None) => return Err(anyhow!("需要 --value <f32> 或 --int <i32>")),
        (Some(_), Some(_)) => return Err(anyhow!("--value 与 --int 只能二选一")),
    };

    // flags：显式 --flags 优先；否则由值类型低 2 位 + 强制标志组合。
    // 抓到的置强制路径传 0x0C，解强制路径传 0x04（均在低字节，不左移）。
    let flags = flags.unwrap_or_else(|| {
        let mut f = value_type & 0x3;
        if let Some(force) = force {
            f |= if force { 0x0C } else { 0x04 };
        }
        f
    });

    Ok(Options {
        target_ip,
        target_explicit,
        info_id,
        flags,
        attribute,
        value_bytes,
        seq,
        conn_id,
        project_id,
        project_id_explicit,
        src_port,
        src_ip,
        record_hex,
        hold_seconds,
        hold_interval_ms,
        alt_record,
        dtype,
        spblk,
        send,
        enable_write,
        probe,
        handshake,
        timeout_ms,
        retries,
    })
}

fn parse_u32(text: &str) -> Result<u32, std::num::ParseIntError> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => text.parse(),
    }
}

fn parse_u64(text: &str) -> Result<u64, std::num::ParseIntError> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => text.parse(),
    }
}
