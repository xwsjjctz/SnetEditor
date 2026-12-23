---
name: snet
description: "UWin DCS / snet 工程理解、只读诊断、离线副本编辑与验收。用于点表、模件通道、位号追踪、APU/FBD、PID、联锁、电机和阀门、工艺流程与设备关系、画面截图定位、动态绑定、错绑、布局、模板复用、多工况预览、工程知识、抓包、组播、主备版本、历史趋势、质量字、操作和系统事件、算法仿真、回归测试与工程差异。仅在用户明确要求时修改离线工程副本。"
---

# UWin SNet

先分清用户要**理解现状、诊断故障、提出方案，还是实际修改**。默认只读；“看看”“检查”“能否改”不授权写工程。按下表只读当前任务需要的参考文件，先查最小范围的证据，再沿位号、画面实例或程序引脚扩展。优先使用已有结构化命令，不从截图猜 ID，也不重复实现解析器。

## 一、按目标选择入口

| 用户目标 | 从哪里开始 | 需要时再读 |
|---|---|---|
| 熟悉陌生工程、梳理站点、点表、硬件和画面 | `project config` → `project index`，按需 `project inspect`、`project hardware --channels`、`project profile` | [工程初识](references/project-understanding.md) |
| 哪份工程在用、主备是否匹配、追踪位号、查改动影响 | `project current/versions/match`；单点 `trace`，批量 `project audit`；静态差异 `project diff` | [工程诊断](references/diagnostics.md) |
| 没数据、网卡或端口问题、抓包、通道与上电验收 | 有抓包先 `capture summary`，再 `check`、`check-channel --from-capture`；现场先查网卡和端口 | [采集与离线复核](references/workflows.md) |
| PID 振荡、电机启动或跳停、阀门不动作 | `pid analyze`、`motor diagnose`；阀门查操作目标 → 手自动与输出 → AO 与反馈 | [设备诊断](references/device-diagnostics.md) |
| 点值不变、多个通道 QS 同变、趋势和事件 | `history info/analyze/quality/compare/plot`，再查 `history query`、`events info/query` | [历史分析](references/diagnostics.md)、[原始记录与时钟](references/workflows.md) |
| 看懂截图、查画面错绑、布局、同形模板、预览不同状态 | 已知位号用 `pic find`；已知画面用 `pic scene/annotate` → `pic hit/select/context`；同形对照用 `pic bindings` | [画面分析与复核](references/pictures.md) |
| 理解设备、管线、跨画面操作和控制关系 | `pic topology`、`pic clusters` → `process graph`；加 `--no-candidates` 对照不含空间候选的图 | [工艺关系](references/process-analysis.md) |
| 记住用户确认的设备用途、检查已有知识 | 可信外部文件先 `process knowledge check`，再 `process graph --knowledge`；新建空文件用 `process knowledge init` | [人工确认与失效](references/knowledge.md) |
| 读 FBD、查联锁、仿真、设备面板或打印算法 | `apu xref/inspect/lint`，面板先 `apu faceplates`，按需 `apu sim/render` | [算法分析](references/algorithms.md)、[引脚表](references/pin-tables.md) |
| 验证算法、准备改动逻辑或影响算法的点表、硬件 | **改前**从已审核原工程 `apu generate-tests`；改后 `apu test`、`project verify` | [回归基线与覆盖](references/regression.md) |
| 明确要求修改工程副本 | 单项查[副本编辑](references/editing.md)，画面另查[画面操作](references/pictures.md)；多项优先 `project batch` | [批量交付](references/batch.md) |
| 对照副本与原工程、判断能否交付 | `project verify <COPY> --baseline <ORIGINAL>`；按需 `apu diff`、`pic diff`、同工况 `pic preview` | [验收与回滚](references/validation.md) |

斜杠表示相关命令可选，不是可粘贴的命令名。`CS01`、`CS02`、`Data63/P_MAIN`、站号和位号均为占位示例。缺少根目录、目标版本、设备身份或故障时窗等关键输入且不能只读消歧时，先询问用户。

## 二、执行前选择兼容版本

在 PowerShell 中使用技能目录下的 [解析脚本](scripts/resolve-snet.ps1)。以下示例针对算法回归，换成当前任务所需的能力；普通基础诊断可省略 `-RequireCapabilities`。从其他位置加载技能时按实际路径定位脚本。

```powershell
$skill = Join-Path $HOME '.agents/skills/snet'
$required = @('apu.generate-tests', 'apu.test', 'project.verify')
$snet = & "$skill/scripts/resolve-snet.ps1" -RequireCapabilities $required
$env:SNET_BIN = $snet
& $snet version --json
& $snet apu generate-tests --help
```

- 脚本在 `SNET_BIN`、仓库 debug/release 和 PATH 中按基础能力、任务能力、版本和构建时间筛选。失败就停止，检查构建或路径再重试，不静默改用 PATH 上的旧程序。参考里的 `snet ...` 代表所选的 `& $snet ...`。
- `schema_version=1` 的 `capabilities` 使用点分命令全名，例如 `pic.template.plan`、`process.graph`。命令存在不代表某个参数、块模型或数据可用。用 `& $snet <命令> --help` 复核参数，优先 `--output json`，注意退出码及 stderr。`version --json` 的提交号可能不同于工作区 HEAD。
- 不读取 TOML 现场配置。仅在需要本机网卡、工程位置等信息时查看本机 `references/field-local.md`；缺失就询问。工程、抓包、现场地址、用户知识和派生报告不入库。不摘抄厂商材料，不记录获取手法。

## 三、如何形成结论

1. **定位来源。** 按任务记录工程路径、工程 ID、站点与版本、画面键和实例 ID、采集或历史时间窗及分析时间。操作站缓存、最近编辑的副本、控制器观测分开判断；版本一致不证明内容完全相同。不要为了离线任务补做现场采集。
2. **沿同一对象查证。** 例如“画面点启动但电机没动”：先核实按钮实际事件、弹窗和目标，再用 `trace`、`apu xref` 找控制逻辑及反馈，最后用同一时窗的操作记录、历史与已有抓包核对。区分命令、允许条件、输出、物理反馈；缺哪一环就报告哪一环。不要试发命令来验证。
3. **区分事实与解释。** 按需标注 `[工程数据]`、`[画面证据]`、`[控制逻辑]`、`[抓包观测]`、`[历史记录]`、`[离线仿真]`、`[用户确认]`、`[帮助页]`。另列 `[空间候选]`、`[推断]`、`[冲突]`、`[未知]` 和下一步核对办法。不编造概率。参考[实现来源与验证边界](../../../docs/implementation-evidence.md)，分开报告合成回归、原样往返和独立对照。
4. **核对缺口。** 查 `warnings`、`coverage`、`truncated`、`skipped` 和未解析项。缺值不等于零，QS 未确认位不判好坏。不同工程或画面不沿用颜色、名称后缀、设备语义；相似、邻近、管线交叉、同名都不能单独确认连接、状态或控制对象。

## 四、现场和修改边界

- 本技能不提供控制器写操作，不操作厂商 GUI。现场接收前 `ipconfig` 核对 `--interface-address`，检查 UDP 46286 占用；地址不匹配可能报 10049，`snet web` 独占时再次绑定可能报 10048。不得为排查、换名或更新程序擅自结束进程。
- 只要方案就停在建议：`pic layout` 给出待核对的 `spec`，`pic template plan` 不是可执行编辑命令，`pic preview` 不是实测。`process knowledge` 不会自动学到工艺事实，用户未确认的候选不得写成已确认记录。
- 实际修改须用户明确要求。确认源和目标、影响范围、备份位置与回滚；算法相关改动先按[回归流程](references/regression.md)固定可信基线，不能用改后结果覆盖旧预期。I/O 重映射先读[站号和前置校验](../../../docs/io-remap.md)。
- 画面换外观：`pic edit` 的 `replace_appearance` 只换同父级静态图库图元，保留目标提示和事件；`delete_object` 删除子树及对应 DTX 记录，结果另列删除记录数。先区分外壳、动画和状态/点击层，详见[画面操作](references/pictures.md)。
- 先备份或核对批处理备份方案，预览后只用 `--to` 写独立新副本，不改原工程。源发生变化就重新预览。按[副本验收](references/validation.md)检查实际差异、相关 `.hash` 和 `rdb/*_c.db` CRC32、自动验证和跳过项；失败的副本只供诊断。画面与未核对的库级操作保留 `verified_against_vendor: false`，只用于实验副本。
- 交付说明已验证与待验证内容、备份和回滚方式；对照[副本清单](../../../docs/offline-save-validation.md)。编译、存盘、换名与下装由用户或现场人员完成。换回原名前确认运行环境已停止；目录占用时保留副本并询问。

## 维护

改 CLI、默认值、路径、排查或验收流程时，同次更新本入口和对应参考。新增任务从路由表链接，避免多份操作说明。运行 `cargo test --test snet_skill` 核对公开引用和命令示例；解析通过不能替代实际工程验收。
