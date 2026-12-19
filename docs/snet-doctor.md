# `snet doctor`：一次跑完的接收链路诊断

API 没有新数据时，原因通常在工程之外：本机地址过期、网线没插、端口被另一个
采集服务占着、交换机口没有把组播放过来。`snet doctor` 把这几层一次跑完，给出一个结论
和下一步该做什么。**全程只接收，不向 DCS 发任何报文。**

```powershell
snet doctor --interface-address 192.0.2.239   # 探测这块网卡（默认端口 + 四个组播组）
snet doctor --connector "id=front;interface=192.0.2.239;groups=225.10.10.0,225.10.10.1;bind=0.0.0.0:46286;senders=198.51.100.4"
snet doctor --connector "..." --json           # 给脚本/工单存档
```

`--connector` 可重复，每个接收器各探一次；格式与 `snet web --connector` 相同。

```text
snet doctor · 命令行 · 每个接收路径监听 5 秒（只接收，不发送）

== snet-front · CS1 UWin SNet ==
   interface_address = 192.0.2.239    bind = 0.0.0.0:46286
   groups = 225.10.10.0 225.10.10.1 225.10.11.0 225.10.11.1
   allowed_senders = 198.51.100.4 198.51.100.5
   ✔ 本机地址：192.0.2.239 真实存在于本机网卡（绑定探测通过）
   ✔ 端口绑定：0.0.0.0:46286 绑定成功
   ✔ 组播加入：4/4 加入成功（225.10.10.0 225.10.10.1 225.10.11.0 225.10.11.1）
   ✘ 实时报文：5 秒内 0 个报文（合法 0 / 无法解析 0；接收 0 / 过滤 0）
   ! 网卡计数：ifIndex 5 · Up · 100 Mbps · 探测期间 RX +115 帧 / 93682 B（单播 0 组播 115 广播 0，错误 0，丢弃 0）
   发送方：—
   结论：链路无流量
   下一步：
     - 换网线、换交换机口，确认口灯在闪。
     - 确认控制器上电并在运行：UWin 在跑时才有 500 ms 组播。
     - 用 dumpcap / Wireshark 抓这个网口，看链路层到底有没有帧。
     - 网卡接收计数在涨而这里仍是 0：收进来的是坏帧，先换线换口。
```

## 五条检查

| 检查 | 做法 | 失败说明什么 |
|---|---|---|
| 本机地址 | 用接收器的 `interface`（或 `--interface-address`）做一次 UDP 绑定探测 | 地址不在本机任何网卡上（`10049` / `WSAEADDRNOTAVAIL`）。网线没插时 Windows 也会这样报：先插线再看 |
| 端口绑定 | 绑 `bind`（默认 `0.0.0.0:46286`） | 端口被占用。`snet web` / `snet scan` / `snet check` 都绑这个端口；同一端口不能同时跑两个采集服务，多接收器要在 `--connector` 里给不同 `bind=` |
| 组播加入 | 逐个 `groups` 加入 | 地址存在但加入不了：`interface` 写成了 `0.0.0.0`、写成别的机器的地址，或虚拟网卡抢了路由 |
| 实时报文 | 监听 `--seconds`（默认 5 秒），按发送方统计合法/无法解析/被过滤 | 0 个 = 链路上没有 SNet 流量；有报文但全被过滤 = `senders`（或 `--allowed-sender`）不含这些来源 |
| 网卡计数 | Windows 下读该网卡的 link 状态与 RX 字节/帧增量（PowerShell，失败不影响结论） | 网卡在涨而报文是 0 = 收进来的是坏帧（坏线、坏口、USB 网卡/集线器）；其它平台显示"未提供" |

## 结论与退出码

| 结论 | 含义 |
|---|---|
| 正常 | 地址、端口、组播、报文都通，可以起 `snet web` |
| 地址无效 | `interface` 不在本机（或网线没插） |
| 端口被占用 | 已有进程绑着该 UDP 端口（默认 `0.0.0.0:46286`） |
| 组播加入失败 | 所有组都加不进去 |
| 链路无流量 | 地址与组播都正常，但一个帧也没进来 |
| 报文被过滤 | 有报文，但来源都不在来源白名单里 |
| 报文无法解析 | 端口上有 UDP 报文，但都不是合法 SNet 帧 |

**链路不通时退出码为 1**，所以可以直接放在启动脚本前面：

```powershell
snet doctor --interface-address 192.0.2.239 --json > $null
if ($LASTEXITCODE -ne 0) { exit 1 }
snet web --project C:\DCS\CS01 --interface-address 192.0.2.239
```

## 参数

| 参数 | 作用 |
|---|---|
| `--connector <SPEC>` | 接收器定义，可重复；格式同 `snet web --connector`（`id`、`name`、`bind`、`groups`、`interface`、`senders`） |
| `--interface-address <IP>` | 本机 DCS 网卡地址；没有 `--connector` 时必填，有 `--connector` 时覆盖每个接收器的 `interface` |
| `--group <IP>` | 覆盖组播组，可重复（默认 225.10.10.0 / .1、225.10.11.0 / .1） |
| `--allowed-sender <IP>` | 覆盖来源白名单，可重复 |
| `--bind <ADDR>` | 无 `--connector` 时生成的探针的绑定地址，默认 `0.0.0.0:46286` |
| `--seconds <N>` | 每条接收器监听几秒，默认 5 |
| `--no-nic-stats` | 跳过网卡计数（避免调用 PowerShell） |
| `--json` | 输出完整报告 |

## 和别的命令怎么分工

- `snet doctor`：**为什么没有数据**——地址/端口/组播/帧，一次给结论。
- `snet scan`：**有哪些数据**——按发送方/站/类型实时计数，没有工程也能跑。
- `snet check`：**数据对不对**——上电验收，逐层 PASS/FAIL 与证据。
- `snet web`：**长期看**——落库 + HTTP API。

`doctor` 和 `scan` 都要独占 46286，跑之前先停 `snet web`。
