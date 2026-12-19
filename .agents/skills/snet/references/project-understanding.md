# 陌生工程只读认知

从用户给出的根路径出发，先建立最小工程画像，再围绕一个问题取证。只运行只读命令，不 import、不改工程、不连接控制器；根路径和现场地址不猜。每步把 `warnings`、`truncated`、`skipped`、`fail`、`coverage` 当成交付内容。参数以 `snet <cmd> --help` 为准。

## 1. 先确认工具和工程身份

```powershell
& $snet version --output json
& $snet project config CS01 --output json
```

`version` 确认 capabilities 含所需入口。`project config` 读 `ProjectCfg.cfg`：在 JSON 的 `config` 下先记项目名、`project_id_hex`、`save_counter`、`modified`、`saved_path`，再列 `stations` 的站号、`DataNN` 目录、名称、类型、SNet 地址、控制器数和模式。站号从 0 开始，`DataNN` 对应站号 `NN-1`；类型 199 是操作站。缺 `--system-dir` 时类型/模式可能只剩原始码，不能自行翻译成确定型号。

```powershell
& $snet project versions CS01 --output json
& $snet project current CS01 --output json
```

`versions` 找根目录下的候选副本，读每个候选的 `project_id`、保存计数、站表和各站 `rdb_version`；留意 `warnings`/`truncated`。`current` 只有在 `ProjectList.dat` 与唯一近期 `curinfo.db` 活动相互印证时才给 `confidence: medium`，否则为 `unknown`、`running: null`。最近编辑、缓存时间和 `saved_path` 都只是文件线索，不代表控制器当前运行工程。

有抓包时再对照：

```powershell
& $snet project match --capture .\sample.snetcap CS01 --output json
```

`controllers[]` 给出采集时观测到的发送端、站号、SNet 地址、工程 ID、RDB/APU/程序/IO 版本及首末观测时间；`comparisons[]` 的 `project_id`、`rdb_version` 只说明已观测字段是否一致，`other_versions: unknown` 和 `reason` 必须保留。没有抓包就写“控制器运行版本未观测”。

## 2. 分站点表与硬件

```powershell
& $snet project index CS01 --output json
& $snet project inspect CS01 --output json
& $snet project hardware CS01 --output json
```

`project inspect` 输出单站点表：`project_name`、`wire_project_id`、站点、`data_directory`、`fingerprint`、`points[]`（点号、注释、单位、量程、类型、槽/通道、映射置信度）。它只选一个站的数据目录（当前实现取 `base.db` 最大的站），不能把结果当全工程；多站用 `config`、`hardware` 和 `audit` 对齐。先看点数、注释/单位/量程覆盖率和 `mapping_confidence`，再抽样查点。

`project hardware` 返回按站排列的设计报告：`data_directory`、`station`、`design`、`links[]`、`problems[]`，并可加 `--data-directory Data01 --channels` 聚焦。核对模块槽位、板卡、端子和通道数，以及点槽/通道是否匹配、量程和模拟/数字类型是否一致、同通道是否重复绑定。`problems` 是设计一致性问题，不等同于现场接线结论。设计报告的点链接受默认点表覆盖范围限制；`links` 为空时不能据此认定其他站没有点。

## 3. 算法与设备面板

以下示例假定已核实并设置 `$env:SNET_UWIN_SYSTEM`。没有系统目录时省略整个 `--system-dir` 参数，不传空路径。

```powershell
& $snet apu inspect CS01 --system-dir $env:SNET_UWIN_SYSTEM --output json
& $snet apu lint CS01 --system-dir $env:SNET_UWIN_SYSTEM --output json
& $snet apu faceplates CS01 --system-dir $env:SNET_UWIN_SYSTEM --output json
```

`apu inspect` 按数据集列出 `directory`、`summary`（程序/FB/块/连线/变量及块类型计数）、文件、`checks` 和 `compiled_comparison`；先看哈希、源与编译结果 `compiled_source`，再看 POU/块/连线规模。缺 `--system-dir` 时块类型只报数字、库/平台检查为 `skipped`；没有 APU 文件是“未提供/无法解析”，不是“无逻辑”。`apu lint` 的 `warn`/`info` 和 `project audit` 的 `issues[]`、`coverage` 都是离线检查项，需按规则和点位复核；`faceplates` 给出 PID/执行机构/电机/阀块候选及引脚到点的映射。引脚解释、POU 阅读和块语义见[算法与面板](algorithms.md)及[引脚表](pin-tables.md)。

## 4. 画面风格与一例扩展

```powershell
& $snet pic project CS01 --output json
& $snet project profile CS01 --system-dir $env:SNET_UWIN_SYSTEM --output json
& $snet pic conventions CS01 --picture Data63/P_MAIN --output json
```

`pic project` 找启动画面、主/弹出画面分组、窗口模板和运行设置；`project profile` 给每画面站的尺寸、字体字号、颜色、线型、组合/画廊结构和链接/交互计数，以及 `tag_candidates` 命名统计；`pic conventions` 给指定画面的交互类型与静态/动态颜色规则。风格和命名只作观察，不据颜色或后缀判定设备、状态或动作含义；详见[画面与模板](pictures.md)。

要解释一个实例，先用 `pic context --picture Data63/P_MAIN --object <ID>`（或 `--tag`）确认唯一对象、父子、邻近和引用，再用 `pic find`、`trace`、`apu xref` 或 `apu faceplates` 交叉核对。已有一个“像某设备”的样例时，用 `pic patterns` 盘点重复几何，`pic similar` 找同形实例，再以 `pic bindings` 比较同一模式的链接/动作槽位 `shared`/`different`/`partial`。只有绑定、事件和程序证据都一致才扩展；几何相似不证明设备相同。`pic devices` 只给候选；流程和限制见[工艺关系与单例扩展](process-analysis.md)。

## 5. 何时用 trace、graph 与审计

```powershell
& $snet trace CS01 --tag TAG01 --output json
& $snet project audit CS01 --output json
```

`trace` 适合已有一个准确的位号：按站检查精确位号及 `_后缀` 辅助点的 `points`、`faceplates`、`pictures`、`issues` 和 `warnings`；`--station 0` 可限定站。它不按中文注释搜索，只有片段时先用 `apu xref --contains` 或在已解析的点表中筛选，取得确切位号后再用 `pic find`。`project audit` 汇总硬件、PID、阀、电机、画面和 APU 问题，`--kind` 可选 `all/pid/valve/motor/hardware/picture/apu`；区分 `severity`、`targets`、`issue_count` 与 `coverage`。

`process graph` 用于围绕一个画面实例串起显示、点表、控制逻辑和面板证据；先用 `pic context` 拿到唯一 `--object`，例如：

```powershell
& $snet process graph CS01 --picture Data63/P_MAIN --object 101 --depth 2 --no-candidates --output json
```

看 `coverage` 的总量/返回量、`warnings`、`focus`、`knowledge_rejected`。默认会加入 `pipe_contact`/`cluster_member` 等 `status: candidate` 的空间推断边；`--no-candidates` 完全排除它们。只有用户确认的关系经 `process knowledge check` 校验后才变为 `user_confirmed`，见[人工确认知识](knowledge.md)。

## 6. 资料缺口、版本边界与报告

- 先检查是否缺 `System`（类型名、块库、引脚/单位名）、`DataNN/pic`、`apu`、`rdb`、`DesignIO.cfg` 或抓包；把命令报错、空目录、不可解析和 `skipped` 分开写。
- 记录工程格式边界（`ProjectCfg` 仅支持 format 4）、解析到的站/data 目录、指纹、保存计数与修改时间；`project profile`/画面调查的 `coverage` 要带 `pictures`、`objects`、`warnings`，`project inspect` 的单站结果不覆盖其他站。
- 最小报告按“范围与时间 → 工程/站表与版本线索 → 每站点表/硬件/算法/画面概要 → 一个已验证样例及扩展边界 → 抓包观测（如有）→ 缺口与未知 → 下一步单点问题”组织。逐条标记 **[工程数据]**、**[抓包观测]**、**[离线仿真]** 或 **[推断]**；空间候选、命名/颜色猜测、未观测版本和控制器状态都不得写成事实。字段与后续诊断入口见[诊断速查](diagnostics.md)及[只读工作流](workflows.md)。
