---
name: snet
description: "UWin DCS / snet 只读诊断与工程副本编辑。适用于抓包、组播无数据、主备版本匹配、点表、模件通道、位号追踪、FBD、PID、联锁、电机启动故障、阀门、画面错绑、历史趋势、质量字、操作和系统事件。只有用户明确要求时才修改离线工程副本。"
---

# UWin SNet

`snet` 采集 SNet 组播、解析工程与抓包，支持只读诊断和工程离线副本编辑。
先按任务路由选择命令，再只读取相关参考文件。具体参数以 `snet <cmd> --help` 为准。

## 安全和现场边界

- 默认只读。控制器写入只在用户明确要求、目标站和控制器、点、值范围、工程 ID 及回滚方案明确时执行；本技能不提供控制器写命令。
- 工程修改必须由用户明确要求：先备份，预览，再用 `--to` 写新副本，说明影响文件和 `.hash`、`rdb/*_c.db` CRC32 的变化。不要在原工程上操作。
- 库级创建、删除、编辑和画面对象操作均未与厂商存盘核对，只用于实验副本；转述 `verified_against_vendor: false`。用户负责在厂商编辑器中核对、编译和下装。
- 备份到独立目录后编辑副本，校验差异。换回正式目录名前须确保运行环境已停止；目录占用时保留副本，询问用户处理，不能杀进程。
- 不操作厂商 GUI 或控制器工具；不要为了诊断发送写命令。
- `snet web` 独占 UDP `0.0.0.0:46286`，其他接收命令可能报 10048。结束别人的进程前先问。
- 不读 TOML 配置。指定 `--interface-address` 前先用 `ipconfig` 核对本机地址，错误可能报 10049。
- 现场地址、工程名、抓包与厂商材料不入库；公开示例用占位地址和 `CS01`。不引用厂商手册原文或获取手法。

## 选择二进制

运行技能目录下的 `scripts/resolve-snet.ps1`，并把输出路径保存到 `$snet`：

```powershell
$snet = & "$HOME/.agents/skills/snet/scripts/resolve-snet.ps1"
$env:SNET_BIN = $snet
& $snet version --json
```

脚本检查 `SNET_BIN`、仓库 debug/release 和 PATH 中的候选，要求 `schema_version=1` 且具备 `trace`、`project.audit`、`pic.find`、`history.quality`、`pid.analyze`、`motor.diagnose`、`capture.summary`、`history.plot`、`project.snapshot`、`project.diff`、`project.batch`，按版本、构建时间选择最新兼容构建。找不到时明确报错；不要静默退回旧版。必要时在仓库构建后重试。不要为了替换正在使用的二进制结束别人的进程。

机器专属网卡、工程目录等只在本机 `references/field-local.md`；引用这些值之前读取它。文件缺失时向用户确认，不猜测现场地址。

## 验证范围

- 对外说明实现来源时先读 [实现来源与验证边界](../../../docs/implementation-evidence.md)。分别报告合成回归、原样往返和独立对照。只有实际运行并记录的检查才算已验证。
- 工程改动验收按[副本对照清单](../../../docs/offline-save-validation.md)逐项比对。重映射前先看 [I/O 站号与前置校验](../../../docs/io-remap.md)，不要把诊断命令的零基站号直接填入映射表。
- 接收缺数据先核对[只读兼容性检查](../../../docs/receive-compatibility.md)。有回放文件时先离线验证，记录跳过项。核对位号、算法与画面时见[通道核对](../../../docs/snet-check-channel.md)。实验记录与原始对照表只在本机 `docs/internal/` 保存，公开说明不得依赖这些文件。

## 任务路由

| 场景 | 入口与下一步 |
|---|---|
| PID 回路诊断 | 先 `pid analyze` 对齐 PV、SV、MV 和输出 Q；见 [设备诊断](references/device-diagnostics.md)。 |
| 电机启动或跳停 | 先 `motor diagnose`，有抓包时附 `--capture`；见 [设备诊断](references/device-diagnostics.md)。 |
| 抓包概览 | 先 `capture summary` 核对发送端、站号、SNet 地址和控制器自报工程 ID，再比较版本与角色。 |
| 工程快照与差异 | 先 `project snapshot` 或 `project diff`；区分静态差异和实际运行状态。 |
| 多点趋势 | 先 `history plot`，核对时间、单位与断档；可输出本地 HTML。 |
| 无数据、网卡或端口故障 | 先 `ipconfig`、端口占用检查，再 `snet doctor`；见 [只读工作流](references/workflows.md)。 |
| 现场采集或验收 | 使用 `scan`、`check`；需要多个通道时先抓一次，再用 `check-channel --from-capture <文件> --all` 离线核对，避免重复占用端口和跨时刻比较。 |
| 现有抓包或单包 | `replay`、`inspect`、`rdb`、`io`；记录抓包采集时间、来源与覆盖的控制器。 |
| 识别当前工程和版本 | `project current`、`project versions`、`project match`；区分最近编辑、运行时缓存活动与控制器实际观测，不把任一线索单独当作当前运行工程。 |
| 点、通道、逻辑和影响范围 | `project inspect`、`project hardware --channels`、`apu inspect/lint/xref`、`trace`；区分工程静态数据、离线计算和现场实测。 |
| PID、设备面板 | 优先 `apu faceplates` 获取已解析面板模型，再结合 `apu inspect`、`xref` 和 [引脚表](references/pin-tables.md)；不要重复手工推导已有模型。 |
| 新工程、画风不一致、设备候选 | 先 `project profile` 和 `pic conventions` 看本工程的风格、色表和动作。用 `pic patterns/atlas` 盘点模板，`pic similar` 从一个实例反查，`pic bindings` 对照绑定，`pic devices` 只列候选。详见[跨工程画面分析](references/workflows.md)。 |
| 画面定位、布局和点的引用 | 已知位号用 `pic find`；已知画面用 `pic annotate/scene`，按位置 `pic hit/select`，再用 `pic context` 核对对象、位号和面板。`pic edit` 的移动、新增图形、样式及其他编辑仅用于实验副本。 |
| 历史趋势、质量和比较 | `history info/query/analyze/quality/compare`；确认时间范围、时区、数据来源及缺失区间。 |
| 操作记录、系统事件 | `events info/query`；时间异常时核查控制器时钟和采集时间。 |
| 打印 FBD | `apu render`；接线解释先看 [引脚表](references/pin-tables.md)，复杂 POU 可用 `scripts/fbd-dump.mjs`。 |
| 多项变更、点表改名、交付工程副本 | 用户明确要求修改时优先 `project batch`，先看[批量修改与交付](references/batch.md)。 |
| 修改对象打开的画面 | 先用 `pic find` 核实对象与原目标，再用 `set_popup_target`，见[弹窗示例](references/batch.md)。 |
| 用户明确要求离线工程修改 | 先看 [副本编辑](references/editing.md)，预览并报告未核对操作、验证与回滚。 |

诊断命令组合见 [诊断命令](references/diagnostics.md)：`snet version --json`、`trace`、`pic find`、`project index/current/versions/match/audit`、`history analyze/quality/compare`。

## 按现象选择证据

- 点值不变时先核对版本和通道，再比较物理原始值、RDB、QS 变化及算法写入者。QS 原始位含义不明确时保留原值。
- 泵启动后跳停时，对齐操作时间、命令、运行反馈、故障、超时和物理 DI/DO。抓包未覆盖启动瞬间时说明证据缺口。不能凭通用变频器参数推定实际接线。
- 阀门不动作时分别检查弹窗目标、手自动、PID 输出和 AO。开度指令不能证明阀门实际动作。
- 先用 trace 查单设备，批量盘点用 project audit。核实同编号点的用途，禁止按相似名称自动合并或改接。PID 输出上下限 MH、ML 都要与量程和工艺要求核对。
- 排查恒值先看 `last_change_time` 和 `unchanged_at_end_seconds`。排查多通道 QS 同变看 `simultaneous_module_changes`，核实站号、模件和通道。见[历史分析](references/diagnostics.md)。
- 画面赋值动作修改前核实事件内每条赋值的类型和确认标志。预览后源画面变化需重新预览。见[画面编辑](references/workflows.md)。
- PID 稳定性分析优先比较同窗口 PV、SV、MV 和参数调整事件。列出饱和、缺口和工况变化，保留推断的不确定性。

## 接收和抓包

确认网卡和地址，再检查 UDP 端口是否已被占用。
如果现有 `snet web` 正在使用该端口，先检查现有服务的数据与配置。
不能擅自终止它来执行第二个接收命令。

采集前记录：

- 网卡、组播组和接收时间；
- 所选来源过滤条件及控制器覆盖情况；
- 工程路径、工程 ID 与站号；
- 采集持续时间及丢包、无流量或解码错误。

一份抓包可供离线检查多个通道和工程匹配。
离线结果只代表采集时段，不代表之后的状态。
通道电流、诊断位和点值要按相同采集时间解释。
观测不足时应说明缺失的报文与控制器。

## 识别工程

先用 `project current` 和 `project versions` 查看候选，
再用 `project match` 把抓包与候选对照。
工程 ID、站号和各版本计数分别报告。
多个候选相同、不同或缺少字段时要保留歧义。

工程修改时间和保存计数表示工程文件的历史，
运行缓存的文件时间可能被复制或其他程序修改。
抓包中的控制器状态是采集时的观测，
与当前时刻之间可能已有切换或重新下载。
未获取抓包时，不声称已确认控制器运行的工程。

`project audit` 适合汇总静态工程检查；
失败和未知应区分，详情以命令输出为准。

## 算法和画面

分析 PID 或电机时先运行 `pid analyze` 或 `motor diagnose`；需要面板结构时运行 `apu faceplates`。
需要继续追踪时用 `trace` 和 `apu xref`，
再用 `apu inspect` 检查引脚、连线和变量。
FBD 的连线优先于单个引脚显示的未连接状态。
解释引脚前查看 [引脚表](references/pin-tables.md)。

先用 `version --json` 确认所需命令可用。不同工程甚至不同画面不要沿用位号后缀、颜色和设备语义。图形模板只说明几何结构相似，不能确定设备、状态、管线方向或操作目标。在 `pic context`、`trace` 和程序引脚中交叉核对。看 `coverage.warnings`、`truncated` 和缺失值，不能把未解析项当作没有绑定。
`pic layout` 只建议按指定 ID 对齐或排布，输出的 `spec` 不自动执行；`pic diff` 比较原工程与副本同一画面的对象差异，另可输出 HTML。未识别或有歧义的实例单独核实。

工艺关系与离线复核：用 `pic topology` 区分端点、分支和交叉，`pic clusters` 查未编组候选，`process graph` 追显示、控制、面板与 APU 证据。用 `--no-candidates` 排除几何边。`pic preview` 比较假设点值，未知不判正常；`pic template extract/plan` 只提取与核对同画面复用建议。仅将用户明确确认的关系填入工程外的 `process knowledge init` 文件，先 `process knowledge check` 再传给 `process graph --knowledge`。工程变更后重新复核。输入格式、用例与限制见[离线工艺关系与预览](references/workflows.md#离线工艺关系与预览)。

画面引用先用 `pic find` 定位。按截图查找时先核实画面键和原始画布尺寸，换算为画面像素。
用 `pic annotate` 对照编号，`pic hit` 列出重叠对象，`pic select` 框选候选，`pic context` 按坐标、唯一实例 ID 或位号核对。把父子关系、邻近图元、点引用分开，不把交叉管线或邻近文字当作已确认工艺关系。
用 `pic props` 和 `pic render` 核查对象与外观。只改布局时，`move_object`、`move_objects`、`restyle` 用唯一数字 ID，`add_shape` 可加基础图形；父子不要重复移动。预览和副本均需复查原链接、事件及控件。
`pic edit` 可操作画面及对象的部分属性、链接和事件；
具体支持范围和限制见 [只读工作流](references/workflows.md)
及 [副本编辑](references/editing.md)。
跨画面复制带 `.dtx` 的 104 特殊控件不受支持，
由用户在画面编辑器处理；所有编辑仍属实验副本。

## 历史与事件

先确定点名、站点、历史目录、时区和时间区间。
用 `history info` 核实记录配置及可用数据，
用 `history query` 查看数据，按需运行 `analyze`、
`quality` 或 `compare`；细节见诊断参考。
质量位、缺口和无数据应与正常零值区分。

用 `events info/query` 查操作或系统事件时，
要确认控制器和操作站时钟是否可比较。
如果事件时间接近 1970 年，应先核查时钟同步，
不能据此断言事件发生于该日期。

## 证据与时间

每次结论标明工程路径、工程 ID、站点和版本、抓包采集时间及分析时间；确认抓包是否覆盖目标控制器和时段。工程副本可能是备份，修改时间或保存计数只能提供旁证。`project match` 的 ID 或版本计数一致也不能证明全部内容相同；未观测到的字段报告未知。

分开标记 **[工程数据]**、**[抓包观测]**、**[离线求值]**、**[帮助页]** 和 **[推断]**。静态组态不是实时状态；不能从图纸推断现场开关方向或动作结果。历史缺失、质量位、时钟偏差和跨时段比较应在结论中说明。

## 从 UWin FBD 生成回归基线

- 修改前对已审核的原工程执行 `snet apu generate-tests <ORIGINAL> --output json` 预览。按需用 `--data-directory Data01 --pou CALC` 精确筛选，`--system-dir <SYSTEM>` 提供块库，`--max-cases 32` 限制每个程序的候选数（3 到 128）。
- 确认要保存时加 `--out <NEW_TEST_DIR>`。目标须位于原工程外且尚不存在，父目录应已存在。保存的用例和 `generation.json` 含工程信息，留在本机，不入库。检查其中 `skipped`、`omitted`、`notes` 和实际用例数。不能把跳过的程序算作覆盖。若 `notes` 提醒所有输出恒定或 ALGFX 的常量 FX 超出模型范围，先核对所选功能和输入是否能触发逻辑，不能仅凭回放通过认定功能已验证。
- 仅对能解析的站级 FBD PROGRAM 单独仿真。按站取点表，有效连线优先，采样布尔组合、量程和比较阈值、输入变化与延时复位。缺少点表、块行为未知、输出未赋值等情况会跳过程序或用例。跨程序输入按外部刺激处理。
- 设置 `$env:SNET_APU_TEST_DIR = '<NEW_TEST_DIR>'` 后再编辑，或运行 `snet project verify <COPY> --baseline <ORIGINAL> --output json`。可按报告中的相对路径用 `snet apu test <COPY> <SPEC> --data-directory Data01` 单独回放。不同工程分别管理基线，切换后更新或清除环境变量。预期行为变化须先核对需求，不能用修改后的结果自动覆盖旧预期。
- 同站记录点的属性 4、5 可作为独立的 `TAG.ALARM`、`TAG.QUALITY` 输入，在 `apu sim`、`apu test` 中按 0/1 给定。仅对工程引用的属性建立映射。不能用同号的其他站点或实时值代替，缺少绑定必须检查报告。
- 同一程序读写的点只在开始时赋初值，测试文件的 `snet_baseline.feedback` 和 `warmup_scans` 标明这些点及预运行次数。用例从 0 或 1 起步，预运行两个程序周期再断言，未写出的输出仍会被拒绝。`apu test` 的 `expect[].point` 和 `watch` 可用 `程序名:#块号.out序号`（从 1 开始）。生成器对 AVLMT 的 Q、QS 也做断言。AVLMT 的时序及组合限幅假设见 [块语义](references/pin-tables.md)。
- 自动基线只记录原仿真行为。联锁要求、工艺约束、闭环模型和安全验收仍需独立定义。不会操作控制器。

## 工程副本交付

单次工程编辑指定 `--to` 写出后自动校验。原命令的 stdout 不变，`--output json` 的 stderr 新增单行 `verification` 对象。普通预览不触发，`project batch` 在最终预览副本上统一验证，查看报告和 `diff.json` 的 `verification.checks`。验证失败时单次命令非零退出，保留副本仅供诊断，批量包禁止导出。

可单独只读复查 `snet project verify <COPY> --baseline <ORIGINAL> --output json`，可选 `--system-dir <SYSTEM>`。省略基线会全量检查。按实际文件变化选择完整性、语义差异、工程审计、算法结构、lint 和回归。测试沿用 `apu test` 的 JSON 格式，运行前将 `SNET_APU_TEST_DIR` 指向该工程可信的外部测试根目录，按 `Data01/*.json`、`Cfg/*.json` 等分站存放。点表、硬件、算法改动触发对应站的用例，共享算法库改动覆盖所有算法站。只改画面或历史配置不触发算法回归。

逐项查看 `fail`、`pending`、`warn`、`skipped`。缺少测试或算法资料不能当作通过。算法源修改仍需在 UWin 编辑器编译、存盘，再复查 `compiled_source` 和回归结果。验证不执行编译或下装。

1. 记录源工程路径、ID、目标站、计划变化和回滚；复制完整备份。
2. 先预览，使用 `--to <NEW_DIR>` 写新副本。多项修改优先用 `project batch` 一次生成备份、副本、变更记录、差异和复核清单。
3. 核对文件差异、校验和、`apu inspect/lint/diff` 或 `pic props/render`。运行缓存和历史文件可能自行变化，要标明。
4. `compiled_source` 为 fail 表示源与编译结果不一致；需要用户在编辑器编译后再核对。未经核对的操作要明确说明。
5. 保留备份和副本；换名、编译、下装由用户或现场人员执行，目录占用时不强行处理。

检查结果应说明：

- 源工程和备份的位置；
- 新副本的位置及预览结果；
- 改动的站点、点、程序或画面；
- 实际变化的文件及重算的校验；
- 哪些操作尚未与厂商存盘核对；
- 算法源和编译产物是否一致；
- 还需要用户完成的核对、编译和换名步骤。

改动前可以用 `apu lint` 和 `apu xref` 判断影响，
完成后用 `apu diff` 比较源工程与副本。
画面修改前后使用 `pic props` 和 `pic render` 核查。
硬件组态改动可能影响点链接；必须检查预览中的影响项。
点或画面改名后的引用也要重新核实。
只有这些检查完成后才能说明副本的已验证范围。

## 维护

本目录是技能的仓库副本；改 CLI 参数、默认值、路径约定或排查流程时，同步更新此入口及相关参考。`references/pin-tables.md` 保存块引脚语义；`references/field-local.md` 是不入 Git 的本机文件。示例执行前检查命令 `--help`。
