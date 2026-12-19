# SnetEditor

面向 UWin DCS 的 SNet 工具集：**读现场、读工程、改工程、写点值**。

本项目以独立实现互操作功能为目标。可复核的测试、外部依赖与尚待确认的来源见
[实现来源与验证边界](docs/implementation-evidence.md)。贡献边界、商标与免责声明见 [NOTICE.md](NOTICE.md)。

工程验收可从[副本对照清单](docs/offline-save-validation.md)和 [I/O 重映射示例](docs/io-remap.md)开始。
接收与回放问题见[只读兼容性检查](docs/receive-compatibility.md)。

仓库和本地目录都叫 `SnetEditor`，可执行文件仍然是 `snet`，
写值服务是另一个二进制 `snet-write`。

本仓库提供后端服务和 CLI，不包含桌面客户端或 Web 页面。独立 WebUI 可通过 [工程 HTTP 接口](docs/api/README.md)、[OpenAPI](docs/api/openapi.json) 和 [WebSocket](docs/api/websocket.md) 对接。工程副本导出默认关闭。

## 边界：默认只读，写要显式开

| 方向 | 默认行为 | 怎么开 | 碰什么 |
|---|---|---|---|
| 读现场 | 开 | 直接跑 | 组播 `225.10.10.0/.1:46286` → SQLite → 只读 API |
| 读工程 | 开 | 直接跑 | UWin 工程目录（点表 / 硬件 / 算法 / 画面 / 历史 / 事件），不写盘 |
| 改工程 | 关 | `--to <源目录外的新副本>` | `DataNN/`、`Cfg/`，重算 CRC32 与 `.hash` |
| 写点值 | 关 | `snet web --enable-write` 或 `snet-write`，+ `SNET_WRITE_TOKEN` | 经 SF 会话（UDP 46601）写控制器点值 |

**默认路径不发 SNet 业务报文。** 唯一的网络动作是绑定 UDP 端口并加入 IPv4 多播组
（操作系统加入多播组时会发 IGMP Membership Report，所以准确说法是"不发送 SNet 业务报文"，
而不是物理层零出站）。写方向缺令牌、缺显式目标或缺白名单就退回纯只读，从不猜。

## 安装

```powershell
cargo build --release          # target\release\snet.exe
cargo install --path . --locked --force
# 装到 %USERPROFILE%\.cargo\bin（Linux/macOS 为 ~/.cargo/bin）

snet --version
```

写值服务单独构建（不在默认 `snet` 二进制里）：

```powershell
cargo build --release -p snet-web-write     # target\release\snet-write.exe
```

不固定 rustc 版本，用当前 `stable` 构建即可；CI 跟 `stable` 走，只要求测试通过。

## 能力地图

按任务查找命令和公开文档。

| 我要…… | 命令 | 文档 |
|---|---|---|
| 现场采不到数据，先定位 | `snet doctor` / `snet scan` | [snet-doctor.md](docs/snet-doctor.md) |
| 实时看 I/O 通道 | `snet web` | 本文「采集与 HTTP API」 |
| 上电验收 | `snet check`、`snet check-channel` | [snet-check-channel.md](docs/snet-check-channel.md) |
| 解一个抓到的报文 | `snet inspect` / `rdb` / `io` / `rdb-payload` | — |
| 解 BlackBox 加密负载 | `snet blackbox-info` / `blackbox-decode` / `blackbox-reencode` | — |
| 读 UWin 加密工程文件 | `snet project-file-info` / `project-file-decode` / `project-file-encode` | [工程文件验收](docs/offline-save-validation.md) |
| 看点表 / 通道量程 | `snet project inspect` / `points` / `import` | — |
| 看站表与工程头 | `snet project config` | [uwin-project-config.md](docs/uwin-project-config.md) |
| 看硬件组态与点链接 | `snet project hardware [--channels]` | — |
| 读控制算法 / FBD | `snet apu inspect` / `lint` / `xref` | — |
| 打印算法画面 | `snet apu render` | 同上 |
| 离线跑算法、写测试 | `snet apu sim` / `test` / `diff` | 同上 |
| 改点 / 改量程 / 改站号 / 重发工程 ID | `snet project remap` / `set-range` / `edit-points` / `set-snet-address` / `set-project-id` | [snet-project-id-reissue.md](docs/snet-project-id-reissue.md) |
| 新建程序 / 程序组 / 加块 / 子程序 | `snet apu add-program` / `program-group` / `add-blocks` / `edit` / `subprogram` / `activate` | — |
| 读操作站历史曲线 | `snet history info` / `query` | — |
| 读操作记录 / 系统事件 | `snet events info` / `query` | — |
| 看画面 / 画面工程 | `snet pic props` / `project` / `render` | [位号与画面核对](docs/snet-check-channel.md) |
| 写一个点值 | `snet web --enable-write`、`snet-write` | [snet-write-service.md](docs/snet-write-service.md) |
| 造报文 / 回放 | `snet simulate` / `replay` | — |

## 采集与 HTTP API：`snet web`

没有配置文件，只需要工程目录（本机 DCS 网卡地址可一起给）：

```powershell
snet web --project C:\DCS\CS01 --interface-address 192.0.2.239
# 另开终端查询（回环监听且未设置读令牌时）
Invoke-RestMethod http://127.0.0.1:8898/api/snet/controllers
```

接收器、工程 ID、通道量程与通道标签都从工程推导；不给 `--interface-address` 时用
`0.0.0.0`（单网卡可用，多网卡不可靠）。数据库默认 `~/.snet/inspector.db`（可用
`SNET_DATABASE_PATH` 或 `--database` 覆盖）。监听非回环地址时**必须**设 `SNET_READ_TOKEN`。

多个接收器或自定义组播/端口时用可重复的 `--connector`（不能再配 `--interface-address` /
`--allowed-sender`，改在 spec 里写）：

```powershell
snet web --project C:\DCS\CS01 `
  --connector "id=front;interface=192.0.2.239;groups=225.10.10.0,225.10.10.1;bind=0.0.0.0:46286;senders=198.51.100.4" `
  --connector "id=back;interface=192.0.2.239;groups=225.10.11.0,225.10.11.1;bind=0.0.0.0:46287"
```

| 参数 | 作用 |
|---|---|
| `--project <DIR>` | UWin 工程目录：工程 ID、量程、通道标签都从它推导 |
| `--interface-address <IP>` | 本机 DCS 网卡地址（生成单个接收器；默认 `0.0.0.0`） |
| `--allowed-sender <IP>` | 只收这个来源 IP，可重复（只作用于生成的接收器） |
| `--connector <SPEC>` | 自定义接收器，可重复：`id=...;name=...;bind=...;groups=...;interface=...;senders=...;project-id=...;special-marker=...;stale=...;history=...` |
| `--point-scale <SPEC>` | 手工量程覆盖：`packed_index:low:high:invert`，可重复 |
| `--io-module <SPEC>` | 手工模件信息覆盖：`station:module[:model[:signal]]`，可重复 |
| `--io-label <SPEC>` | 手工通道标签覆盖：`station:module:channel:tag[:name]`，可重复 |
| `--listen <ADDR>` | HTTP 监听地址，默认 `127.0.0.1:8898` |
| `--database <PATH>` | SQLite 数据库路径 |
| `--events` | 把 AS/QS 变化以 JSON 行输出到 stdout |
| `--no-migrate` | 以只读方式打开已有数据库，跳过迁移（看旧库用） |
| `--enable-write` | 启用写值 API；还需 `--controller` / `--project-id` / `--src-ip` / `--allow`（或 `--allow-ao`）与 `SNET_WRITE_TOKEN` |
| `--log-format compact\|pretty\|json` | 日志格式 |

只看现场有没有数据：`snet scan --interface <DCS 网卡地址>`（只收不发，按发送方 / 站 / 类型计数）。
接口持续没有新数据就先跑 `snet doctor`。

## 现场排查

```powershell
snet doctor --interface-address 192.0.2.240   # 地址 / 端口占用 / 组播加入 / 5 秒实时帧，一次给结论
snet doctor --connector "id=front;interface=192.0.2.240;groups=225.10.10.0,225.10.10.1"
snet scan --interface 192.0.2.240            # 实时计数：谁在发、发什么类型
```

`doctor` 直接给「地址无效 / 端口被占用 / 组播加入失败 / 链路无流量 / 报文被过滤 / 正常」之一
并给下一步。两个高频错误码：`10049` = `interface_address` 不是本机地址（先 `ipconfig` 核对）；
`10048` = `46286` 被占（`snet web` 独占该端口，`doctor` / `scan` / 第二个 `web` 都会撞上）。

## 验收：`snet check` / `snet check-channel`

```powershell
# 实时 60 秒 + 工程交叉核对
snet check --interface-address 192.0.2.50 `
  --multicast-group 225.10.10.0 --multicast-group 225.10.10.1 `
  --project C:\DCS\CS01 --project C:\DCS\CS02 `
  --capture snet-a.snetcap --report snet-a.json

snet check --input snet-a.snetcap --json      # 回放既有抓包

# 通道 → 点 → 画面 三层一致性（只读）
snet check-channel --module 9 --channel 5 --point 0x0141 --project C:\DCS\CS01 --from-capture snet-a.snetcap
snet check-channel --all --project C:\DCS\CS01 --interface-address 192.0.2.240   # 整柜逐条
```

`check` 报告分四层：网络可见、帧完整、RDB 可解、工程点覆盖，退出码非零表示未通过；它不开数据库，
可以和正式采集并存（但同一 UDP 端口不能被两个进程绑定）。

## 报文与抓包

```powershell
snet replay field.snetcap                     # 默认只验证，不碰数据库
snet replay field.snetcap --persist           # 显式落库
snet inspect packet.bin                       # 校验并描述一个完整 UDP 报文
snet rdb packet.bin                           # 解 RDB 数据块
snet io packet.bin                            # 解物理 I/O 扫描块（不需要工程）
snet rdb-payload 2 36 0 payload.bin           # 解已拆包的 1024 字节负载
snet blackbox-info wrapped.bin                # 恢复出来的元数据
snet blackbox-decode wrapped.bin plain.bin
snet project-file-info Data01\xxx.dat         # 加密工程文件（不加载厂商 DLL）
snet project-file-decode Data01\xxx.dat out.bin
snet simulate --to ab.snetcap --station 2 --packed-index 0x0007 --value 42.5 --duplicate-ab
```

## 工程：点表 / 组态 / 配置

```powershell
snet project inspect C:\DCS\CS01              # 解析点表（位号、packed_index、InfoID、模件/通道、量程）
snet project import  C:\DCS\CS01              # 导入并成为该站活动工程
snet project list
snet project points --station 2 --tag TAG0303 --export points.csv
snet project config C:\DCS\CS01 --system-dir <UWin>\System      # 站表、SNet 工作模式、GPS 时钟
snet project hardware C:\DCS\CS01 --channels                     # 槽位/板卡/端子座 + 每路挂的位号
snet project id-scan C:\DCS\CS01                                # 工程 ID 的每一份拷贝，对不上先看这个
```

## 改工程（离线，默认只预览）

```powershell
# 给 --to 才写到源目录外的新副本，并重算 CRC32 与 .hash
snet project remap C:\DCS\CS01 --data-directory Data01 --mapping mapping.csv --to C:\DCS\CS01_new
snet project set-range C:\DCS\CS01 --data-directory Data01 --range TAG0201:0:15 --to C:\DCS\CS01_new
snet project edit-points C:\DCS\CS01 --data-directory Data01 --spec points.json --to C:\DCS\CS01_new
snet project set-snet-address C:\DCS\CS01 --data-directory Data01 --address 3 --to C:\DCS\CS01_new
snet project set-project-id C:\DCS\CS01 --id 0x1122334455667788 --to C:\DCS\CS01_new
```

- 动现场工程前先备份，或在副本上做；`--to` 必须指向源目录之外。
- 改完要打开厂商工具重编译 / 下装，控制器的点值才跟着变。
- `edit-points` 的 spec 是 UTF-8 JSON：`add_groups` / `rename_groups` / `add_points` / `set_points`，
  新点取最小空闲 packed_index。

### 工程副本自动验证

单次 `project`、`apu`、`pic edit` 和 `history config-edit` 的工程副本写出后自动验证，普通预览不写副本也不触发验证。批量编辑在全部步骤完成后检查最终预览副本，导出沿用该结果。可在编辑器编译后单独复查。

```powershell
# 可选。指定当前工程的可信测试目录，其中 Data01/*.json、Cfg/*.json 等沿用 apu test 的用例格式
$env:SNET_APU_TEST_DIR = "C:\Tests\CS01"
snet project verify C:\DCS\CS01_new --baseline C:\DCS\CS01 --output json
```

- 以文件内容差异选取检查。比较校验文件和可解析的业务字段，工程审计覆盖点表、画面、历史与算法引用。点表、硬件或算法变化时检查对应站的算法结构、编译一致性、静态规则，并运行该站目录下所有 JSON 用例。共享算法库变更覆盖全部算法站。省略 `--baseline` 时检查整个目录。
- 单次编辑的 stdout 保持原格式，验证输出到 stderr，JSON 模式增加一行含 `verification` 的对象。批量报告、`diff.json` 和 HMI 副本响应包含验证结果。新增校验或解析错误、算法结构检查失败、回归失败会标记 `fail`。单次 CLI 返回非零并保留诊断副本，批量包禁止导出，可先预览查看详情。
- 逐项查看 `checks`。既有问题和审计发现需复核，缺少用例或检查条件显示 `skipped`。算法源变化提示 `pending`，仍需在 UWin 编译、保存并人工复核。自动验证不编译、不下装，也不证明现场运行安全。

### 从 FBD 生成离线回归用例

`apu generate-tests` 从已审核的原工程生成外部 JSON 用例。默认只预览，可用 `--data-directory Data01` 或 `--pou CALC` 精确筛选，用 `--system-dir` 指定块库。下面示例假设 `C:\Tests` 已存在，`CS01_baseline` 尚不存在。

```powershell
snet apu generate-tests C:\DCS\CS01 --output json
snet apu generate-tests C:\DCS\CS01 --max-cases 32 --out C:\Tests\CS01_baseline
$env:SNET_APU_TEST_DIR = 'C:\Tests\CS01_baseline'
snet project verify C:\DCS\CS01_new --baseline C:\DCS\CS01 --output json
Remove-Item Env:SNET_APU_TEST_DIR
```

每个站用自己的点表，每个 FBD 程序隔离运行。输入从有效引脚和连线提取，程序间输入按外部值采样。生成器探索布尔组合、模拟量量程、比较器常量两侧和跨扫描周期的变化。每程序默认最多尝试 32 个场景（可设 3 到 128），通常观察 4 次扫描，按常量 TON 延时延长到最多 64 次。过大的采样任务会缩减或跳过。各扫描时刻的记录点输出写入 `expect`，导出前用原模拟器重新回放。

程序内既读又写的点仅在启动时赋初值。生成器尝试 0 和 1 两组初态，含这类点的场景先运行两个额外的程序周期，再比较输出。输入事件不会强制覆盖反馈点。测试文件的 `snet_baseline.feedback` 和 `warmup_scans` 记录这两项设置。未实际赋值的输出不能靠初值通过检查。

同站的报警状态和质量属性按独立的布尔输入采样。对使用这些属性的程序，`apu sim` 和 `apu test` 可通过 `TAG.ALARM`、`TAG.QUALITY` 给定 0 或 1，TAG 替换为实际位号。缺少本地点或指向其他站时不猜测绑定。AVLMT 支持离线限幅、变化速率和状态滞区模拟。生成器也比较块内 Q、QS，`apu test` 可用 `CALC:#1.out2` 指定块 1 的第二个输出。模型假设每秒变化量按执行周期折算，速率约束后应用上下限，组合约束与亚秒计时仍待独立对照。

先看测试根目录的 `generation.json`。其中 `file` 指向按站分组的 `apu test` 文件，`skipped`、`omitted`、`notes` 记录缺少的条件、未收录场景和假设。无可靠用例时命令失败。测试目录必须在工程外，不能覆盖旧版本。测试含工程信息，放在受控的本机目录，不提交到仓库。

回归能发现样本上的行为变化。未建模块、没有可观测输出的程序和缺少点表的站可能没有用例。工艺正确性、跨程序交互、真实闭环与联锁安全需要额外验证。修改目标行为时先人工复核差异，再决定是否建立新基线。

## 算法 / APU（程序、块、子程序）

```powershell
$SYS = "C:\Program Files (x86)\UWinTechPro1.07a\System"
snet apu inspect C:\DCS\CS01 --system-dir $SYS            # POU / FBD 块 / 引脚 / 连线 / 变量
snet apu inspect C:\DCS\CS01 --system-dir $SYS --blocks --pou PRG020
snet apu lint    C:\DCS\CS01 --system-dir $SYS            # PID 的 AM 接了自己输出、MUX5 越界、TON 折秒…
snet apu xref    C:\DCS\CS01 TAG0101_SV --system-dir $SYS  # 这个点谁写、谁读
snet apu render  C:\DCS\CS01 --pou PRG020 --out PRG020.svg  # 出图打印
snet apu sim     C:\DCS\CS01 --pou PRG020 --set TAG1001_EN=1 # 离线逐周期跑程序
snet apu test    C:\DCS\CS01 tests\PRG020.json              # 脚本化测试（点/改值/一阶被控对象）
snet apu diff    C:\DCS\CS01 C:\DCS\CS01_new --system-dir $SYS --exit-code

# 改写（默认只预览，--to 写副本；之后必须在编辑器里编译）
snet apu add-program   C:\DCS\CS01 --data-directory Data01 --name PRG021 --cycle 10 --to C:\DCS\CS01_new
snet apu program-group C:\DCS\CS01 --data-directory Data01 --add 温控 --to C:\DCS\CS01_new
snet apu add-blocks    C:\DCS\CS01 --data-directory Data01 --system-dir $SYS --spec blocks.json --to C:\DCS\CS01_new
snet apu edit          C:\DCS\CS01 --data-directory Data01 --spec edit.json --to C:\DCS\CS01_new
snet apu subprogram    C:\DCS\CS01 --spec sub.json --to C:\DCS\CS01_new      # 子程序库（Cfg/apu），ST 或 FBD
snet apu activate      C:\DCS\CS01 --data-directory Data01 --name SUB01 --to C:\DCS\CS01_new
```

`add-blocks` 的 spec 也是 JSON：`{"pou","blocks":[{"id","type","x","y","inputs","outputs"}],"labels"}`；
引脚编号与 `apu inspect` 打印的一致（input 1 是 EN）。新块从同类型已有块克隆，run unit 取自工程
`ArithID.def`。子程序（`subprogram`）写完是**未编译**形态，要去 工程子程序管理器 编译，再用
`activate` 激活到站里，最后插实例、编译。厂商程序不执行，只在解析结果上做静态检查和仿真。

## 历史与事件（操作站离线库）

```powershell
snet history info  C:\DCS\CS01                 # 日文件、记录组/周期、记了哪些点
snet history query C:\DCS\CS01 --point TAG0601 --from "2026-11-11 08:00" --to "2026-11-11 09:00" --step 60 --export ti.csv

snet events info   C:\DCS\CS01                 # OP_*.dat / SY_*.dat 条数、起止、重复条与未对时条数
snet events query  C:\DCS\CS01 --kind op --grep 实时值 --system-dir <UWin>\System   # 谁改了哪个点
snet events query  C:\DCS\CS01 --kind sys --system-dir <UWin>\System                # 工程重载、时钟同步…
snet events query  C:\DCS\CS01 --export events.csv
```

所有查询类命令都支持 `--output json` 和 `--export *.csv|*.json`。

## 画面

```powershell
snet pic props   Data63\pic\xxx.pic --system-dir <UWin>\System      # 每个属性号的厂商名/组/取值
snet pic project C:\DCS\CS01                                       # 启动画面、画面组、窗口模板、图库
snet pic render  Data63\pic\xxx.pic xxx.svg                        # 重画成 SVG（浏览器/Inkscape 打印）
```

`render` 是审图用的近似重画：实时值是占位 `88.8`，系统窗口（报警列表、工具栏）画虚线框，
悬停元素能看到它绑的点 / 动作。

从画面位置反查对象时，使用 `pic find` 返回的画面键（不带 `.pic`）。以下是合成示例，坐标为画面原始像素：

```powershell
snet pic scene CS01 --picture Data63/P_MAIN --region "300,400,600,350" --output json
snet pic annotate CS01 --picture Data63/P_MAIN --labels group --out groups.svg
snet pic hit CS01 --picture Data63/P_MAIN --at "470,602" --output json
snet pic select CS01 --picture Data63/P_MAIN --rect "300,400,600,350" --mode contained --output json
snet pic context CS01 --picture Data63/P_MAIN --at "470,602" --output json
```

`context` 也接受 `--object` 或 `--tag`，将对象子树、祖先、附近图元与索引证据分开。空间命中不代表运行时可见、操作目标或管线连通。
`pic edit` 支持 `move_object`、`move_objects`、`add_shape` 和 `restyle`；仅实验副本，未与厂商存盘核对。见[框选与布局示例](.agents/skills/snet/references/pictures.md)。

### 陌生工程：先看画法，再核对绑定

```powershell
snet project profile CS01 --output json
snet pic conventions CS01 --picture Data63/P_MAIN --output json
snet pic patterns CS01 --examples 3 --output json
snet pic atlas CS01 --limit 24 --out atlas.svg
snet pic similar CS01 --picture Data63/P_MAIN --object 231 --output json
snet pic devices CS01 --picture Data63/P_MAIN --output json
snet pic layout CS01 --picture Data63/P_MAIN --objects "231,241,251" --mode distribute-y --output json
snet pic diff CS01 CS02 --picture Data63/P_MAIN --out changes.html
```

`pic bindings CS01 --pattern <模板编号>` 对照 `patterns` 返回的同类图形。编号按几何生成，不是设备身份；同形图元可能操作不同对象，颜色映射也不预设运行含义。默认不将未编组的零散图形拼成设备。
`layout` 只返回建议，不修改工程；`diff` 以同一画面的唯一实例 ID 对齐，不能替代编辑器验收。详见[参数和验证范围](.agents/skills/snet/references/pictures.md)。

### 从图元到工艺关系（离线）

```powershell
snet pic topology CS01 --picture Data63/P_MAIN --tolerance 3 --output json
snet pic clusters CS01 --picture Data63/P_MAIN --radius 48 --output json
snet process graph CS01 --picture Data63/P_MAIN --object 231 --depth 2 --out focus.dot --output json
```

`topology` 分开列出端点接触、T 形分支、边界接近和交叉歧义。`clusters` 为未编组图元提出归属候选，不改变原图。图中的 `pipe_contact` 和 `cluster_member` 不是已核实的工艺关系，`--no-candidates` 可排除这两类边。显示、操作目标、面板与 APU 引用各有独立的边，不能当作物料流向。

`pic preview` 对比假设点值下的多个离线状态；`pic template extract/plan` 提取同画面引用模板并核对替换建议，不实际复制。`process knowledge init/check` 生成和复核独立人工确认文件。新增命令的 `--out` 只在工程目录外新建文件；示例和输入格式见[画面预览](.agents/skills/snet/references/pictures.md)、[工艺关系](.agents/skills/snet/references/process-analysis.md)和[人工确认](.agents/skills/snet/references/knowledge.md)。

## 写值（显式开启）

```powershell
# 1) 在 snet web 上启用写值 API
$env:SNET_WRITE_TOKEN = "另一个长随机串"
snet web --project C:\DCS\CS01 --interface-address 192.0.2.240 `
  --enable-write --controller 198.51.100.4 --project-id 0x0123456789ABCDEF `
  --src-ip 192.0.2.241 --allow 15:AO0015:0:100

# 2) 独立写值服务 snet-write：同能力、单独进程（独占 UDP 46601，同机不能再开 UWin）
cargo run -p snet-web-write --release -- `
  --project C:\DCS\CS01 --interface-address 192.0.2.240 `
  --enable-write --controller 198.51.100.4 --project-id 0x0123456789ABCDEF --src-ip 192.0.2.241 `
  --allow 15:AO0015:0:100
#    还有 --audit（审计 JSONL）、--min-interval-ms、--reply-timeout-ms、--probe（只建链不发帧）
```

写值服务使用点的 `packed_index`，需按目标工程核对位号、索引、属性和允许范围。
不要根据物理模件和通道号直接推算。会话保持一致的连接标识，并独占本机 UDP 46601。
回执、点值读回和物理测量分别核对，见[写值服务](docs/snet-write-service.md)。

对照抓包用的脚手架（默认不构建）：

```powershell
cargo run -p snet-protocol --features sf-write --example snet_ao_write_example -- `
  --send --enable-write --to 198.51.100.4 --project-id 0x0123456789ABCDEF `
  --src-ip 192.0.2.240 --info-id 15 --value 42.5 --attribute 2 --dtype 1

cargo run -p snet-protocol --example snet_sf_verify -- <hex>   # 只读核对一条抓到的写值
```

控制方向（P1 抓下行 / P2 能力分析 / P3 控制规范）只在本机路线图笔记里，未入 Git。

## 接收器 spec 与手工覆盖

程序不读取任何配置文件；`example.toml`、`cs*.toml` 已废弃。

`--connector` 的 `key=value` 项（`;` 分隔，省略用默认值）：

| 键 | 说明 |
|---|---|
| `id` / `name` | 接收器标识与显示名；单接收器省略 `id` 时为 `snet`，多个为 `snet-1`、`snet-2`… |
| `bind` | 本地 UDP 绑定地址，默认 `0.0.0.0:46286`；多个接收器必须用不同端口/地址 |
| `groups` | 逗号分隔的组播组，默认四个 SNet 组播组 |
| `interface` | 本机 DCS 网卡 IPv4，默认 `0.0.0.0`（多网卡时不可靠） |
| `senders` | 逗号分隔的来源 IP 白名单；多柜共用组播组时用它分开 |
| `project-id` | 工程 ID（十进制或 `0x` 前缀）；省略 = 接受任何常规工程帧 |
| `special-marker` | 是否允许 `UWin/Tech` 帧绕过工程 ID，默认 `true` |
| `stale` / `history` | 快照过期秒数（默认 15）/ 历史采样间隔秒数（默认 60） |

工程已给的量程/标签仍可用 `--point-scale`、`--io-module`、`--io-label` 局部覆盖；
`--allow-ao` 用工程推导（加手工覆盖）后的 `signal` 以 `AO` 开头的模件生成白名单。

## 数据模型

十张对外的表（`crates/snet-store/migrations/`）：

```text
snet_project_catalog     UWin 工程（每站仅一个 active）
snet_point_catalog       工程点表：位号、注释、单位、量程、值类型、模件/通道、原始寄存器
snet_point_latest        Type-2 逻辑点最新值：raw/value + AS/QS 原始字 + 到达时间 + 新鲜期
snet_point_history       逻辑点降采样历史（按 history_interval_seconds 分桶）
snet_io_module_latest    Type-1 模件快照（含 512 字节原始块）
snet_io_channel_latest   逐通道最新样本
snet_io_module_history   模件历史
snet_io_channel_history  逐通道滚动历史（默认保留 1 小时，每分钟清理）
snet_controller_latest   控制器状态（子类 1）
snet_io_comm_latest      模件通讯计数 + 约 10 秒前基线（子类 23）
```

浏览旧库不要迁移：`snet web --no-migrate --database old.db`。

## 事件输出

`snet web --events` 每行一条 JSON：

```json
{"event_type":"control.rdb.alarm_status.changed",
 "source_id":"snet-main:station-2:point-0401",
 "level":"info",
 "payload":{"protocol":"uwin_snet","status_kind":"alarm","station":2,
            "packed_index":1025,"old_raw":0,"new_raw":4,
            "sender":"192.0.2.10:46286","connector_id":"snet-main"}}
```

AS/QS 位语义尚未完全命名，因此全部保持 `info` 级别：原始状态变化是证据，不是报警。下游可以
接到日志系统、消息队列或自己的规则引擎（`crates/snet-collect/src/sink.rs` 加一个 sink 即可）。

## 架构

```text
Cargo.toml            包 `snet`：workspace 定义 + 读/离线 CLI 那个可执行文件
src/bin/
  snet.rs             唯一的 `snet` 入口：离线工具、`snet web`、`snet check`、`snet doctor`
crates/
  snet-protocol       纯解析：crate 本身无 socket、无 tokio、无 sqlx、无数据库
                      写值 example 需 opt-in `--features sf-write`
  snet-apu            算法管理器（APU）：IEC/FBD 解析、分析、diff、渲染、离线仿真与离线改写；
                      供 CLI 和后端服务复用
  snet-store          SQLite 持久化 + 自己的迁移
  snet-collect        组播接收（唯一 socket）+ 去重 + 落库 + 事件输出
  snet-commissioning  上电验收（独立 socket，无数据库）
  snet-web            采集、只读 API 和服务启动
  snet-hmi            运行与工程 HTTP 接口、会话、WebSocket
  snet-engineering    离线工程解析、仿真、预览与副本编辑
  snet-client         Rust HTTP 和 WebSocket 客户端
  snet-web-write      写值服务 `snet-write`：独占 UDP 46601 的写线程 + 审计 JSONL + 写值 API
  snet-cli            `snet` 子命令（`doctor` 的接收探针也在这里，不依赖 snet-collect 的连接器）
```

写值 API 由 snet-web-write 实现，可独立运行，也可按需挂载到 snet web。

协议层刻意不依赖任何 I/O：每个解码结果都能离线复现和单元测试 —— 这是它能从上游平台剥离出来
几乎原样搬迁的原因。

## 验证

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

公开测试用合成输入验证解析、换算、工程副本和回放行为。实测对照表与现场抓包只在本机保留。
需要核实本机夹具时按 [I/O 测试说明](tests/fixtures/snet-io/README.md) 开启严格模式。
普通测试通过不能证明可选对照已执行。`cargo build --examples` 默认不构建写值工具。

## 安全与保密

- **默认只读**：不带写开关时，运行时链路没有写值、下装、强制 I/O 的路径。只读查询接口仅支持 GET。
- **写值必须四件齐**：`SNET_WRITE_TOKEN` + 显式 `--controller` / `--project-id` / `--src-ip` +
  逐点 `--allow` 白名单（`--allow-ao` 按 AO 模件批量加）。缺一项就退回纯只读，不猜目标。
- **写工程只在副本上**：`--to` 必须在源目录之外，写完重算 CRC32 与 `.hash`；动现场工程前先备份。
- **令牌**：只读 API 用 `SNET_READ_TOKEN`，写值用 `SNET_WRITE_TOKEN`（`snet-write` 读写共用一个）；
  非回环监听必须配置，否则拒绝启动。
- **现场数据不入库**：真实 `.snetcap` / `.bin` 抓包和现场 JSON 夹具只存本机，由 `.gitignore` 排除；
  实验原件和参考表单独保管（见 [tests/fixtures/snet-io/README.md](tests/fixtures/snet-io/README.md)）。

## 与 PEP 的关系

本仓库从 Plant Event Platform 剥离，包含协议解析全部（`crates/snet-protocol/src/`，含 UWin 工程
目录解析、重映射、改站号；上电验收在 `crates/snet-commissioning/`）、SNet 运行时接入、存储、
HTTP API、CLI、配置、文档与测试。

留在 PEP 的部分：摄像头/视觉、飞书通知、事件生命周期、Agent。原 PEP 仓库保留 `pep run` 与
`pep web` 的实现不动；本仓库是独立演进线。公开使用说明见 [docs/](docs/)。

## 许可证与声明

Copyright (C) 2026 xwsjjctz

本项目以 [GNU Affero General Public License v3.0](LICENSE)（`AGPL-3.0-only`）发布。
通过网络向他人提供本项目（或其修改版）的服务时——例如 `snet web` / `snet-write`
提供的 API——须按 AGPL 第 13 条向这些用户提供对应的完整源代码。

本项目与厂商无隶属、合作或授权关系，也未获其认可。产品名只用于指明
互操作对象，商标归各自权利人所有。对在线控制器写值、改写工程文件等写方向功能，
后果由使用者自行承担，务必先在副本或停机条件下验证。

完整声明（净室边界、商标、权利人异议渠道）见 [NOTICE.md](NOTICE.md)。
