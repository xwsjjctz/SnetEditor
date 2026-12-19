# 现场接收、抓包复核与事后追查

先用 [技能入口](../SKILL.md) 选好 `$snet`。已有抓包就先离线；以下为按需选用的独立示例，不是整段运行的脚本。不要为了诊断改变网络、放开防火墙、停止服务或导入数据库。

## 有抓包：先看覆盖范围

```powershell
& $snet capture summary field.snetcap --output json
& $snet replay field.snetcap --output json
& $snet check --input field.snetcap --project CS01 --json
& $snet check-channel --from-capture field.snetcap --project CS01 --all --output json
& $snet check-channel --from-capture field.snetcap --project CS01 --module 0 --channel 8 --output json
```

- `replay` 默认只校验，不加 `--persist`。单包用 `inspect packet.bin` 判断类型，按需 `rdb packet.bin` 或 `io packet.bin`。不要把单包当 `.snetcap`。
- 先列采集起止时间、发送端、站号、工程 ID、SNet 地址、控制器覆盖与报文缺口。区分帧 ID、控制器自报 ID 与离线工程 ID。版本/主备判断见[工程诊断](diagnostics.md)。
- 多通道用同一份抓包，避免跨时刻比较。`--all` 带工程时按已链接点扫描，不带工程按抓包出现的通道；可加 `--module`。单通道需要核对目标点时查 `project inspect` 的 `packed_index` 对应 `--point`。`module_address` 是槽位，不是总线地址。结合工程量程、作用方向、物理电流、诊断位、RDB 和画面引用；缺少对应时段的任一层就说明缺口。
- `snapshot`、`io-snapshot` 查本地 SQLite（`SNET_DATABASE_PATH` 或默认 `~/.snet/inspector.db`），不要当作刚读入的抓包。`project snapshot` 则查工程的操作站缓存。分别核对数据源与时间。

## 需要现场接收：先核对网卡与端口

```powershell
ipconfig
netstat -ano | findstr 46286
```

`$nic` 必须是经确认的本机 IPv4，不是控制器地址。多网卡不能凭网段猜。已有 `snet web` 使用 `0.0.0.0:46286` 时，先核实现有 API、数据库、接收过滤和进程配置，不并行启动第二个监听者；结束进程前询问。以下命令只在现场确认需要且端口可用时逐条运行：

```powershell
& $snet doctor --interface-address $nic --seconds 3 --json
& $snet scan --interface $nic --duration-seconds 15
& $snet check --interface-address $nic --project CS01 --duration-seconds 15 --json
```

- `doctor` 非零时先看判定。地址无效或 10049：核实本机地址、适配器和链路；端口占用或 10048：先辨认占用者。加入失败查接口与组播组。零帧查物理链路、交换机和发送端；网卡计数上升不证明收到了目标组播。已收但被过滤查来源条件，解析失败保留报文类型与错误计数。
- `scan` 用 `--interface`，可重复，按需 `--group`；未指定时使用默认组。`doctor` 用 `--interface-address` 或 `--connector`。一份采集需核实多路时，可在确认保存范围及本地新路径后给 `check` 加 `--capture`，再离线核对。
- 进一步说明：[接收兼容性](../../../../docs/receive-compatibility.md)、[通道核对](../../../../docs/snet-check-channel.md)、[上电验收](../../../../docs/snet-power-on-validation.md)。

## 只读看板的接收配置

仅用户需要启动本地服务时使用，服务会使用本地数据库，不是单纯读取抓包。优先回环监听。非回环监听须另行确认暴露范围并配置 `SNET_READ_TOKEN`，不要在报告里打印令牌。`/api/v2` 会话认证与只读 API 令牌分开；详见[接口说明](../../../../docs/api/README.md)。

```powershell
& $snet web --project CS01 --interface-address $nic --database "$HOME\.snet\front.db" --listen 127.0.0.1:8901
```

- `--project` 从工程取工程 ID、接收器、板卡型号、信号类型、通道标签及转换量程/方向。`--io-module`、`--io-label`、`--point-scale` 仅在已确认工程映射时按 `--help` 覆盖。不要从 SNet 地址推断控制器 IP。
- 多来源共用接口和组播时核对 `--allowed-sender`（可重复）。自定义 `--connector` 可重复，接口和来源改写在各自的 `interface=`、`senders=` 内，不与 `web --interface-address`、`--allowed-sender` 混用。核对各自 `groups=` 和 `bind=`，不要额外开监听来试错。

## 报警、历史与事件时间线

```powershell
& $snet project alarms CS01 --output json
& $snet history info CS01 --output json
& $snet history query CS01 --point LI01 --from "2026-01-02 08:00" --to "2026-01-02 09:00" --output json
& $snet history query CS01 --point LI01 --from 2026-01-02 --to 2026-01-03 --step 3600 --mode avg --output json
& $snet events info CS01 --output json
& $snet events query CS01 --kind op --grep LI01 --from "2026-01-02 08:00" --output json
& $snet events query CS01 --kind sys --from "2026-01-02 08:00" --output json
```

- `project alarms` 读报警配置，不表示当前在报警。分开确认开关量类型、模拟量限值、等级与死区。报警状态字（变差、LL/L/H/HH、数开、数关）不是 QS，原始质量位含义未确认时保留原值，不推断好坏。
- `history info` 核对操作站目录、记录组、周期、保留天数、质量跟随、死区和缺失日文件。`history query` 不加 `--step` 是存盘变化点和块边界；给 `--step` 按网格保持或插值，默认不跨超过一个采样周期的块间空洞。`--fill hold` 会掩盖缺口，不用于证明连续运行。
- `--mode avg|max|min|prespan|nextspan` 统计 `[t,t+step)`，平均按槽计算，极值用采样时刻，两个差值分别为首减尾、尾减首。变化点不能直接当等间隔样本。恒值、同模件 QS 同变和历史覆盖看[历史分析](diagnostics.md)，设备诊断看[设备与趋势](device-diagnostics.md)。
- 本机日期时间与 RFC 3339 输入先统一时区。操作记录是操作站证据；系统事件来自控制器，`(uptime)` 表示上电时间，不是日历时间。时间落在 1970 年附近先查时钟、单位与同步，不能按时间戳直接判因果。事件重传可能去重，留意 stderr。`--system-dir` 可补事件名称，缺库时保留代码。
- `history query` 和 `events query` 可按需用 `--export` 导出 CSV/JSON，使用工程外新文件，留在本机，避免泄露操作员及设备信息。
