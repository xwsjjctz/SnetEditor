# DCS 上电后 SNet 只读通信验证手册

## 1. 目的和边界

本文用于 DCS 控制柜首次上电后，只验证 **DCS 经 SNet 广播到本工具的信息链路**：

1. 接收端能否看到 SNet UDP 多播。
2. 能否校验外层帧并解开 BlackBox 负载。
3. 能否解析 RDB Current、AS、QS 数据块。
4. CS01、CS02 工程点是否都出现在接收到的 Current 数据块中。
5. 通信成功后，正式采集链路（`snet web`）能否持续落库和查询。

本文不要求也不指导任何 DCS 画面操作、控制器操作、I/O 强制、写值或报文发送；不测试仪表、电机、阀门、联锁和工艺值正确性。仪表未供电造成的全零、开路、越量程或异常状态，不作为通信失败条件。

验证分为四层：

| 层级 | 证明内容 |
|---|---|
| L1 网络可见 | 指定网卡收到了 UDP 46286 数据 |
| L2 协议可解 | 帧长度、版本、CRC、BlackBox 和 RDB 可以解析 |
| L3 工程可覆盖 | station + packed index 能关联工程点，Current 覆盖完整 |
| L4 采集链路可用 | `snet web` 能持续落库、查询且没有队列或数据库错误 |

`snet check` 完成 L1-L3；L4 必须在独立验收结束、UDP 端口释放后，再启动正式 `snet web` 验证。

## 2. 工具和安全属性

仓库只提供一个入口：

```text
snet check
```

核心分析代码位于 `crates/snet-protocol/src/commissioning.rs`，实时接收薄层位于 `crates/snet-commissioning/src/lib.rs`。它们直接复用生产代码中的 `SnetFrame`、`PureRustBlackBox`、RDB 解析器和工程点表解析器。

实时验收路径只调用：

```text
bind -> join_multicast_v4 -> recv_from
```

代码中没有 `send` 或 `send_to`，不打开 SQLite 数据库，也不修改工程目录。需要注意：操作系统加入 IPv4 多播组时通常会发送 IGMP Membership Report。因此准确的安全表述是“程序不发送 SNet UDP/TCP 业务报文”，不能宣称普通多播接收网卡在物理层绝对零出站。如果现场要求绝对单向，必须使用交换机 SPAN/TAP 或单向设备，并离线分析抓包。

第一版不引入额外网络库。`.snetcap` v1 不记录入口网卡或目标多播组，因此 SNet A、B 必须分别运行、分别保存证据，不能仅凭发送端地址猜测网络来源。

## 3. 前置条件

现场开始前确认：

- 已获得 CS01、CS02 各自独立的最终 UWin 工程根目录；不要只提供包含多个站的混合目录。
- 已明确 SNet A、SNet B 对应的本机 IPv4 地址。
- 接收机时间正确、磁盘空间足够。
- 当前没有 `snet web` 或其他程序占用待测 IP/UDP 46286。
- 验收产物写入独立目录，不写生产数据库。
- 如果使用普通多播加入方式，网络允许必要的 IGMP。
- 如果使用交换机镜像口，已确认镜像包含目标 UDP 多播。

推荐目录：

```text
commissioning/<UTC时间>/
  selftest.snetcap
  snet-a.snetcap
  snet-a-report.json
  snet-b.snetcap
  snet-b-report.json
  snet-web.log
  cs01-snapshots.json
  cs02-snapshots.json
```

## 4. 构建验收程序

```powershell
cargo build --release
```

生成文件位于：

```text
target/release/snet.exe   # Windows
target/release/snet       # Linux/macOS
```

查看全部参数：

```powershell
snet check --help
```

## 5. 上电前离线自检

先用仓库模拟器验证程序、解析器、`.snetcap` 和 JSON 报告，不访问网络：

```powershell
snet simulate `
  --to .\selftest.snetcap `
  --station 1 `
  --packed-index 0x0007 `
  --value 42.5 `
  --duplicate-ab

snet check `
  --input .\selftest.snetcap `
  --minimum-current-block-observations 1 `
  --report .\selftest-report.json `
  --json
```

通过条件：

- `verdict` 为 `pass`。
- `datagrams_received=6`。
- `duplicate_datagrams=3`。
- `decoded_rdb_blocks=3`。
- Current、AS、QS 各有一个块。
- `traffic_received`、`frame_integrity`、`rdb_decoding` 和 `current_block_repetition` 均通过。

该测试使用 `UWin/Tech` 特殊标记，只证明离线工具工作，不证明现场网络 Project ID 或真实 BlackBox 报文兼容。

## 6. 检查工程点表

快速验收命令直接读取工程目录，不执行数据库导入。建议先分别检查：

```powershell
snet project inspect C:\DCS\CS01 --output json
snet project inspect C:\DCS\CS02 --output json
```

确认：

- 两个工程均解析成功且 fingerprint 非空。
- 两个工程的 station 不重复，并与预期站号相符。
- 工程点数不为零。
- 未知数据类型形成清单；它不阻止原始值通信验收，但会产生警告。

当前解析器会从一个工程根目录中选择一个候选 `DataNN/rdb`，所以 CS01、CS02 必须使用两个独立的 `--project` 参数。

## 7. SNet A 实时快速验收

第一次运行不设置普通 Project ID，先完成发现：

```powershell
snet check `
  --interface-address 192.0.2.50 `
  --multicast-group 225.10.10.0 `
  --multicast-group 225.10.10.1 `
  --duration-seconds 180 `
  --project C:\DCS\CS01 `
  --project C:\DCS\CS02 `
  --require-station 1 `
  --require-station 2 `
  --minimum-current-block-observations 2 `
  --capture .\snet-a.snetcap `
  --report .\snet-a-report.json
```

把 `interface-address`、station 和工程路径换成现场实际值。命令执行期间不启动正式 `snet web`。

如果现场发现稳定的普通 Project ID，再进行严格复测：

```powershell
snet check `
  --interface-address 192.0.2.50 `
  --multicast-group 225.10.10.0 `
  --multicast-group 225.10.10.1 `
  --duration-seconds 180 `
  --expected-project-id 0x0123456789ABCDEF `
  --reject-special-project-marker `
  --project C:\DCS\CS01 `
  --project C:\DCS\CS02 `
  --capture .\snet-a-strict.snetcap `
  --report .\snet-a-strict-report.json
```

如果真实报文全部使用 `UWin/Tech` 特殊标记，不要添加 `--reject-special-project-marker`，也不要虚构普通 Project ID；在报告中保留这一事实即可。

## 8. SNet B 实时快速验收

退出 A 网测试、释放 UDP 端口后，使用 B 网本机地址和 B 组播组单独运行：

```powershell
snet check `
  --interface-address 192.0.2.51 `
  --multicast-group 225.10.11.0 `
  --multicast-group 225.10.11.1 `
  --duration-seconds 180 `
  --project C:\DCS\CS01 `
  --project C:\DCS\CS02 `
  --require-station 1 `
  --require-station 2 `
  --minimum-current-block-observations 2 `
  --capture .\snet-b.snetcap `
  --report .\snet-b-report.json
```

A、B 报告应分别保留。比较时要求：

- station 集合一致。
- 普通 Project ID 或特殊标记策略一致。
- 两边都可以解析 Current；AS/QS 是否出现单独记录。
- Current 工程点覆盖集合一致。
- 不要求顺序采集的瞬时值或密文字节完全相同。

## 9. 默认自动判定

### 9.1 强制通过条件

快速验收默认要求：

- 至少收到一个 UDP 数据报。
- 至少成功解出一个支持的 RDB 数据块。
- 每个 `--project` 或 `--require-station` 指定的站均出现 Current 数据块。
- 每个工程配置点都被至少一个 Current 数据块覆盖。
- 每个工程所需 Current block 至少出现 `--minimum-current-block-observations` 次；250 ms 内完全相同的 A/B 候选副本不计作两个独立刷新周期。
- 同一次验收没有出现多个互相冲突的普通 wire Project ID。

任何强制项失败时，报告 `verdict=fail`，命令打印报告后以非零状态退出。

### 9.2 默认只报告、不强制

- AS/QS 覆盖率。
- 未知工程值类型。
- `UWin/Tech` 特殊 Project 标记。
- 全零、恒定、NaN、开路或越量程原始值。
- 一个或多个发送端。
- 合法但当前未实现的其他 SNet/RDB 类型。

需要把 AS/QS 覆盖升级为硬门槛时增加：

```powershell
--require-quality --require-alarm
```

### 9.3 警告

CRC、长度、版本、Project ID 或 BlackBox/RDB 解码错误会分类计数并产生警告；即使其余覆盖通过，也应保留原始 `.snetcap` 调查，不能通过关闭校验来消除错误。

## 10. 报告内容

JSON 报告包含：

- 总 UDP 数、完全相同的短窗重复候选数。
- 合法帧、非法帧及分类原因。
- 支持的 RDB 解码数和解码错误分类。
- BlackBox 封装数、普通 Project ID、特殊标记数。
- 发送端集合。
- 每个 station 的 Current/AS/QS 地址数。
- 每个 group/chunk 的首次、末次和独立观察次数。
- 工程总点数、物理 I/O 关联点数、未知类型数。
- Current/AS/QS 工程覆盖数和完整缺失点清单。
- 稳定的 `checks[]` 检查码和最终 verdict。

文本输出只预览前 20 个缺失点；完整缺失点始终保留在 JSON 报告中。

## 11. 离线复核和问题复现

现场抓取结束后，可在不连接 DCS 的机器上用同一工程重复分析：

```powershell
snet check `
  --input .\snet-a.snetcap `
  --project C:\DCS\CS01 `
  --project C:\DCS\CS02 `
  --require-station 1 `
  --require-station 2 `
  --minimum-current-block-observations 2 `
  --report .\snet-a-recheck.json `
  --json
```

离线模式不需要 `--interface-address`，并禁止与 `--capture` 同时使用。更换工程目录后重新分析同一抓包，可以定位“网络缺块”还是“工程版本/映射错误”。

## 12. 通信成功后的正式采集链路测试

独立工具通过只证明 L1-L3。验证正式采集（`snet web`）的接收、队列、SQLite 和查询链路时：

1. 退出 `snet check`，确保 UDP 46286 已释放。
2. 使用与通过报告一致的单一接口、同一 A/B 网络所需多播组和已确认的 Project ID 配置一个 SNet Connector。
3. 使用隔离的 `SNET_DATABASE_PATH`，导入 CS01、CS02 工程。
4. 启动 `snet web --project C:\DCS\CS01 --interface-address <本机 DCS 网卡地址>`，持续运行 5-10 分钟。
5. 按 station 导出最新快照并检查新鲜度。

示例：

```powershell
$env:SNET_DATABASE_PATH = ".\snet-power-on.db"
$env:RUST_LOG = "debug"

snet project import C:\DCS\CS01
snet project import C:\DCS\CS02

snet web --project C:\DCS\CS01 --interface-address <本机 DCS 网卡地址> --log-format json
```

另一个终端：

```powershell
$env:SNET_DATABASE_PATH = ".\snet-power-on.db"

snet snapshot `
  --connector-id snet-a `
  --station 1 `
  --fresh-only `
  --limit 10000 `
  --export .\cs01-snapshots.json `
  --output json

snet snapshot `
  --connector-id snet-a `
  --station 2 `
  --fresh-only `
  --limit 10000 `
  --export .\cs02-snapshots.json `
  --output json
```

正式采集链路通过条件：

- 两站持续出现带 `raw_value` 和 `value_updated_at` 的新鲜快照。
- 位号、station、packed index 关联正确。
- 数据库时间戳持续更新，不只存在启动时的一批记录。
- 日志中不存在以下内容：

```text
discarding undecodable SNet RDB datagram
SNet snapshot queue unavailable; dropping decoded block
failed to persist SNet point snapshot block
```

现有 `Online` 状态只证明 socket 已成功绑定并加入多播，因为 Connector 在首个 DCS 报文到达前就会上报 Online；它不能单独作为通信成功证据。`snapshot` 查询又只从已经收到的地址出发，因此正式链路的“完整覆盖”仍以独立 `snet check` 报告为准，快照测试用于验证落库和查询没有明显偏差。

## 13. 异常处置

| 现象 | 本工具侧判定和处理 |
|---|---|
| 收不到 UDP | 核对本机 IP、接口、组播组、端口、防火墙、镜像口和端口占用；结论是“未观察到通信”，不推断 DCS 故障 |
| 有 UDP 但无合法帧 | 保留 `.snetcap`，查看 CRC、长度、版本、Project ID 分类；不放宽校验 |
| BlackBox 解码失败 | 保留完整抓包和报告，使用离线模式复现 |
| 缺一个 station | 检查两个工程的 station 和报告中的发送端；不猜测站号 |
| Current 缺点 | 按缺失点 packed index 反查缺失 group/chunk |
| 收到地址但工程缺 tag | 核对工程根目录、fingerprint 和 station，不把旧工程静默套入 |
| A 通过、B 失败 | 分别保留报告，只处理 B 网接收路径，不把 A 的结果外推给 B |
| 独立验收通过但 SQLite 缺点 | 检查快照队列丢块和数据库写入错误 |
| 点持续 stale | 比较独立报告中的刷新次数与数据库更新时间 |

所有异常处理限定在接收端、工程文件选择、网络接入和测试配置范围内，不要求执行 DCS 操作。
