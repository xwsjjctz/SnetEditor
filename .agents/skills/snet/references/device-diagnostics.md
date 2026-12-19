# 设备诊断与趋势

这些命令默认只读；时间范围和数据来源必须在结论中写明。可追加 `--output json` 获取结构化结果。示例路径和位号仅作占位。

```powershell
& $snet pid analyze CS01 --tag LV01 --last 30m --output json
& $snet motor diagnose CS01 --tag PUMP01 --last 30m --capture file.snetcap --output json
& $snet capture summary file.snetcap --output json
& $snet history plot CS01 --point LV01 --point PV01 --last 30m --out new.html --output json
& $snet project snapshot CS01 --point LV01 --station 0 --output json
& $snet project diff CS01 CS02 --output json
```

- `pid analyze <PROJECT> --tag LV01` 和 `motor diagnose <PROJECT> --tag PUMP01` 可选 `--station 0`、`--system-dir DIR`、`--data Data63`、`--last 30m` 或 `--from 时间`，以及 `--to 时间`。默认最近历史 30 分钟，最长 24 小时。电机命令可选 `--capture file.snetcap`；`--tag` 也接受块符号。
- `history plot <PROJECT>` 用多个 `--point` 选点，可选 `--station 0`、`--last 30m` 或 `--from 时间`、`--to 时间`、`--data Data63`。`--out new.html` 写本地交互图；不指定时返回趋势数据。先核对历史覆盖时间、时区、单位和缺口，不能把无记录当零值或实时数据。
- `project snapshot <PROJECT>` 可重复 `--point TAG` 并指定 `--station 0`；`project diff <LEFT> <RIGHT>` 可选 `--system-dir DIR`。快照和差异描述工程内容，不证明现场运行状态。`capture summary <FILE>` 汇总抓包覆盖，再按需细查。
- PID 分析区分手动模式下的 MV 与输出 Q，核对数据来源、模式、量程、质量和参数变化。缺记录、时间不重叠或质量未知时保留未知，不推断正常。
- 工程当前候选可能来自 curinfo 等运行缓存；标明其来源和时间，它不能单独证明控制器当前运行工程。主备角色必须有对应观测，不根据名称或顺序猜测。
- 抓包中 `project_id` 来自帧，`controller_project_id` 来自控制器状态，两者分别保留。状态帧按发送端、站、帧工程 ID、SNet 地址和自报工程 ID 隔离。只在同组内统计版本和主备变化，跨组对照需检查时间。
- PID 周期估计只采用同一连续自动段内至少四次越过死区的过零记录。缺测、手动或设定与参数变化会分段。电机命令后的首次输出边沿在 DOT 窗口内归为同一次启动，DOT 不可用时观察 60 秒，不能据此认定超时。
- 工程差异包含启动画面、顺序和分组。配置或画面无法解析时查看 `warnings`，缺失的比较结果不能作为删除证据。

## 判读顺序

1. 先核对 `station`、块符号、起止时间和 `end_source`。CLI 时间接受本地日期时间或带时区的 RFC 3339，返回时间为 Unix 秒，后缀 `_ms` 为毫秒。默认取历史末尾，缺历史的电机诊断可用抓包末尾。无可用时钟时只看引脚和缓存，`analysis` 为空。
2. 看 `coverage` 中引脚来源、样本数与原始 QS 计数，区分常量、已记录、未记录和未解析。按秒网格可能漏短脉冲。PID 自动段越过死区的交叉周期只是线索，需检查配对样本数、设定变化与输出上下限。变化列表最多 250 项。
3. 对齐电机 `attempts`、`transitions` 和 `operations`。最多列出 200 次启动、500 个状态变化和最近 2000 条匹配操作。操作文本按标识匹配，不能证明因果。核对 `physical_io` 的工程 ID、来源、时间范围和观测间隙。抓包晚于启动、反馈缺录或工程身份未知时保留不确定性。
4. `operator_cache` 只是独立旁证。先查 `modified_ms`、`changed_during_read` 和 `version_matches`。工程比较按左到右查看 `added`、`removed`、`modified`、`algorithms` 和 `warnings`，解析不完整时零差异不能证明一致。
5. 趋势一次最多 32 点、366 天，每点最多 2001 个网格值，null 表示断线。HTML 文件必须新建，悬停查看样本和操作标记。按需缩短时间窗提高分辨率，报告可能含操作员信息。

涉及工程修改时，须由用户明确要求，按主技能的备份、预览和副本流程执行。
