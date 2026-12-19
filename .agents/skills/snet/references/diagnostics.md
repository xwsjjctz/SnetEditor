# 工程诊断速查

先运行技能内的 `scripts/resolve-snet.ps1`。以下 PowerShell 示例假定当前目录是仓库根目录，工程和抓包路径由调用方提供。可用 `$env:SNET_UWIN_SYSTEM` 指向本机块库及单位表目录。

```powershell
$snet = & .\.agents\skills\snet\scripts\resolve-snet.ps1
& $snet version --json
$project = Join-Path $HOME 'Documents\projects\CS01'
$root = Split-Path $project
& $snet project current $root --output json
& $snet project versions $root --output json
& $snet project match $root --capture .\field.snetcap --output json
```

- `current` 可另给 `--project-list <ProjectList.dat>`，否则从 `SNET_UWIN_SYSTEM` 周边查找。省略根目录时查当前目录。仅当名单和近 300 秒运行缓存活动唯一吻合时给出中等置信度候选。未确认时保留 unknown。看不到运行证据时不要自动挑最新目录作为修改源。
- `versions` 遍历至多 8 层、10000 个目录。读到工程后跳过内部目录。检查 warnings、truncated、各站 RDB 版本和工程 ID。
- `match` 是离线对照。分发送端、站号、地址、版本报告观测时间。比较工程 ID 和 RDB 计数器，APU、程序与 I/O 的现场版本只作记录。相同版本无法证明内容完全相同。无控制器状态帧时不要把空列表解释为匹配。
- 工程 ID、站号、版本、抓包时间各自核对。控制器运行工程和操作站当前副本分别判断。

## 从设备到引脚和画面

```powershell
& $snet project index $project --output json
& $snet trace $project --tag LV01 --station 0 --output json
& $snet project audit $project --kind pid --output json
& $snet project audit $project --kind valve --output json
& $snet pic find $project --tag LV01 --output json
& $snet pic find $project --tag LV01 --picture Data63/P_MAIN --out .\marked.svg
```

- `--system-dir` 指定 System 目录。缺少块库时，面板识别可能不完整。先检查 warnings 和 coverage，缺数据不能当作检查通过。
- `trace` 搜索精确位号和下划线辅助点，不会把 LV010 当作 LV01。匹配到多个站时用 `--station` 指定从零开始的站号。看 points 内的 point、conversion、hardware、algorithm.reads/writes 和 history，结合 faceplates 引脚及 pictures 定位。画面中的普通位号字符串本身不能区分重名站点。
- `audit` 可选 all、pid、valve、motor、hardware、picture、apu。error 表示组态直接冲突，warning 表示可疑，review 需要核对。设备识别和图元匹配使用名称或小型组内关系，仅作为线索。确认执行器用途、转换以及同编号位号差异，避免推测后批量改点。
- `pic find` 返回对象路径、实例号、位置及引用来源。选择返回的画面键再生成标注 SVG，输出必须是新文件。核对画面时同时看数值、液位条、手自动颜色、操作目标和单位。

指定 `--picture` 后只返回该画面中的引用。没有命中时重新核对返回的画面键和位号。完整的带连字符位号优先匹配，表达式仍需结合原文核对。

## 历史分析

```powershell
& $snet history analyze $project --point LI01 --point LV01 --last 30m --output json
& $snet history quality $project --station 0 --module 6 --last 24h --output json
& $snet history compare $project --point LI01 --days 2 --output json
```

按位号或模件选择，多个历史站时给 `--data Data63`。结束时间 `--to` 默认取最新历史文件时间，明确它与当前时刻的差值。起点选用 `--from`、`--last`（s/m/h/d）或 `--days` 之一。时间按本机时间或 RFC 3339 输入，结果时间戳为 Unix 秒。最大窗口 366 天。

均值按等时间网格估计，每点最多约 10001 个网格样本；间断不填平。比较按起点起算的相邻 24 小时段，末段可能不完整。QS 独立于数值记录，核对变化、连续段和同秒变化。事件摘要每类最多 100 条，最多返回 1000 个点；检查变化总数、未返回点、skipped 和截断标志，必要时缩小窗口。原始明细仍可用 `history query` 和 `events query`。

- `analyze` 的 `last_change_time` 是窗口内最后一次可确认的存储值变化时间，允许与连续的前一条窗口外样本比较。没有观察到变化时为 null。`unchanged_at_end_seconds` 只计算截至窗口末尾且在窗口内连续可确认的恒值时长。缺少末尾证据时为 null。另看 `longest_unchanged` 找窗口内最长恒值段。
- `quality` 的 `simultaneous_quality_changes` 列出各点同秒变化。`simultaneous_module_changes` 要求站号、模件号都相同且至少两个不同通道，缺少映射的点不计入。两表各列前 100 组。若 `simultaneous_scan_truncated` 为 true，同秒统计超过 10000 个时间戳，需缩短窗口。QS 同变本身不能证明模件故障。

后端在已配置工程上提供同一索引。会话需有 engineering 权限。接口见仓库 `docs/api/README.md`。目录遍历和本地抓包路径只通过 CLI 使用。
