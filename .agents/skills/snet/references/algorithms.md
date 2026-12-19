# FBD 算法分析与离线仿真

只读分析 `DataNN/apu/CtrlPrjSrc.iec`、`ArithID.def` 与点表。参数以 `snet <cmd> --help` 为准；先运行
`resolve-snet.ps1` 并用 `version --json` 核对能力。引脚和块语义先读[引脚表](pin-tables.md)，
修改走[副本编辑](editing.md)，验收见[验证](validation.md)与[回归基线](regression.md)。

```powershell
# 沿用入口已选择的 $snet，不要切回缺少所需能力的旧构建。
$env:SNET_BIN = $snet
& $snet version --json
& $snet project inspect CS01 --output json          # 点表：tag/packed_index/info_id/模件通道/量程/注释
& $snet apu inspect CS01 --system-dir $env:SNET_UWIN_SYSTEM --blocks --output json
& $snet apu xref CS01 TAG0101_SV --output json      # 谁读、谁写；也可查 0x1400071
& $snet apu lint CS01 --level warn --output json
```

## 解析与反查

- `apu inspect` 输出 POU、块类型统计、块/引脚/连线/画布注释、`VAR_*`，以及 hash/CRC32、工程 ID、`arith_counts`、链接与槽位完整性；文本模式下 `--pou` 按名字子串过滤，`--blocks` 展开引脚。JSON 返回整份报告，按 `datasets[]`、程序名和站筛选。
- `compiled_source` 比较源程序与 `rdb/structctl.db`；**fail 表示源与编译结果不一致**（可能尚未重新编译），下装前须在 UWin 编辑器编译、存盘后复查；完整差异在 JSON 的 `compiled_comparison.differences`。
- `apu xref` 列出绑定记录点的每个块引脚及读写方向，点表没有的 `0x...` InfoID 也可查；`--contains` 按位号/注释子串匹配，`--data-directory Data01` 选站。它**不搜画面和历史**：
  算法结果称为未引用时仍可能被 HMI 或历史使用。单点追踪可配合 `trace`，批量盘点用 `project audit`。
- `apu lint` 只做静态检查、不执行程序，结果标 **[工程数据]**。warn 规则：`pid-bool-pin-self-output`、`pid-param-linked`（块输出接 PID1 参数脚）、`mux5-spare-channel`、`multi-writer`、`dangling-point`。
  info 规则：`ton-pt-cycles`（TON 的 PT 是周期数，不是秒）、`move-passthrough`、`pid-ps-constant`、`pid-range-mismatch`。可用 `--rule`、`--pou` 筛选；缺 `--system-dir` 时块名退回库 id，点表相关规则可能跳过。
- 报告静态结果时注明站、程序、块号和引脚；需要推演假设输入时用 `apu sim`/`apu test`，两者都是 **[离线求值]**，不能冒充实测或控制器当前状态。

## 引脚、连线和局部变量

- 普通记录点引脚的 `reference` 按同站 `base.db.packed_index` 查位号。先确认 `project inspect` 的 `data_directory`，不同站不能按数字直接关联；数值 `>= 0x01000000` 是点表通常没有的原始 InfoID
  （如算法变量、系统变量），按原值报告，不要猜成普通点。
- `apu inspect` JSON 的连线 `target_pin` 是 **0 起的引脚序号**：`target_pin=1` 对应画面上第二个引脚（例如 PID1 的 `SV`）。引脚记录仍可能显示 `unconnected`，**以连线为准**。
- 编辑器里的块标签 `S0_A_<hex>` 对应 JSON 的块号 `0x<hex>`。局部变量引脚 `kind_code` 决定变量区：`4` = `VAR_INPUT`（**1 起**）、`5` = `VAR_OUTPUT`（**0 起**）、`6` = `VAR_TEMP`
  （**0 起**）；`reference` 是区内索引。脚本、`apu render/lint` 都按此解析。
- 常用块的真实引脚顺序、SV/MV 写回、MUX5 的 1 起选择、MULADD 选通、ALGFX 数学函数与 SUMX 累计、AVLMT 限幅、MotorA/ValveD/TPr 变量和状态码，统一查[引脚表](pin-tables.md)；解释时区分
  **[帮助页]**、**[工程数据]** 与 **[推断]**，不要摘抄手册原文。

## 可读接线与图形

```powershell
node "$HOME/.agents/skills/snet/scripts/fbd-dump.mjs" CS01 PRG001
node "$HOME/.agents/skills/snet/scripts/fbd-dump.mjs" CS01 PRG002 --links
node "$HOME/.agents/skills/snet/scripts/fbd-dump.mjs" CS01 MotorA --json --system-dir $env:SNET_UWIN_SYSTEM
& $snet apu render CS01 --pou PRG001 --out PRG001.svg
& $snet apu render CS01 --pou PRG001 --tile a3 --scale 0.5 --out print-CS01
```

- `fbd-dump.mjs` 只读，内部调用两次 `snet --output json apu inspect ... --blocks` 和 `project inspect`，用点表把引脚解析成位号；文本的 `p1/q1` 从 1 起，`--links` 末尾附连线表，
  `--json` 输出数组（多个 POU 名子串匹配时逐项列出）；`--system-dir` 不存在时不传。
- 使用前把 `SNET_BIN` 设为已核验的 `$snet`。脚本在未找到指定路径时尝试 PATH，不负责筛选版本。多站时脚本的单份点表可能不覆盖目标站，须用同站 `apu xref --data-directory` 复核。
- `apu render` 只读重画 `CtrlPrjSrc.iec` 的程序画面为 SVG：块、引脚、常量、连线折点、注释框，记录点画成 `TAG.AV`（`--no-tags` 关闭）。`--pou` 可重复；`--out` 单程序给文件、多程序给目录；
  `--page a3` 缩放到一张，`--tile a3` 按纸分页，`--scale`/`--no-header` 调整输出。1 画布单位 = 2 px；不画实例名 `S0_x_n`、网格、分页虚线或仿真值。只读，不写工程。

## 操作员面板模型

```powershell
& $snet apu faceplates CS01 --system-dir $env:SNET_UWIN_SYSTEM --output json
& $snet apu faceplates CS01 --system-dir $env:SNET_UWIN_SYSTEM --kind pid --output json
& $snet apu faceplates CS01 --system-dir $env:SNET_UWIN_SYSTEM --target LOOP01 --output json
```

- 只读模型，只描述写操作，不向任何对象发送写命令。按 PID1/MVDRV/DVDRV 块及电机/阀类功能块
  实例列出关键引脚到记录点的映射、厂商面板能否绑定和可用操作；`--kind` 可选 `pid|mvdrv|dvdrv|motor|valve`，
  `--target` 按位号、程序、标签或弹窗符号子串查详情，列出操作的目标点、写入值/延时和阻塞原因。
- 当前面板模型支持 `PID1` 与 `MVDRV` 的面板绑定；`DVDRV`、MotorA、ValveD 另查实际画面弹窗与赋值事件。面板写入最终
  落到引脚所链记录点的实时值，引脚接常量、块输出或画线时不能直接写；`MOVE` 串联的设定点
  按“经 MOVE#n”改写其前面的点，自动/手动无扰切换可能被 MOVE 覆盖。
- 电机类启停须核对实际请求、延时、复位和反馈路径；PID 面板手自动写哪个点、
  0/1 含义及极性仍需按现场确认，不要从模型擅自推定。

## 离线求值（`apu sim`）

```powershell
& $snet apu sim CS01 --pou CALC --system-dir $env:SNET_UWIN_SYSTEM `
  --set TAG1001_EN=1 --set TAG1001_K=2.6 --at 30s:LOOP01_F=20 `
  --seconds 60 --every 5s --watch TAG0110_SV --watch CALC:#1.out1 --output json
```

- 按基本周期逐周期求值，输出观察点随时间的变化。`--watch` 支持 `TAG`、`POU:#N.outK`、
  `POU:#N.inK`（块**上次执行时读到**的值，`EN` 是 in1）和 `POU:#N.变量名`（功能块实例内部变量）。
  省略 `--pou` 时运行所选站全部程序；`--seconds` 填数值秒数，`--every` 可用 `1s`、`500ms`、`2m` 或 `10t`（基本周期）。
- 已建模：`MOVE ALGFX AND6 OR6 MULADD MUX5 CMPR TON DELAY SUMX LTCH AVLMT`、`条件功能`（ST 的
  IF/ELSE 块）、`PID1`、`DVDRV`（手动模式），以及功能块实例（MotorA/ValveD/TPr/ST 子程序，带自有变量）。
  列表之外的块输出是未知，显示 `?` 并向下游传播，不会编数。`apu sim` **没有被控对象**，
  PID 输出不会改变 PV；要闭环请用 `apu test` 的 `plants` 或 `--set/--at` 给 PV。
- 执行顺序默认取 `ArithID.def` 运行单元（`--order index` 仅对照）；程序按自己的周期每 n 个基本
  周期执行。`TON` 的 PT 是周期数（如 PT=20、周期 500 ms = 10 s）。没人设的点按 0 读，结尾列出。
  `--fb-order file`、`--dot-unit seconds`、`--delay-q1 current` 是已验证默认值；其他取值只供对照。
- 证据边界：PID1 初始状态按下载后 `Q=0`、上次手动假定；`DELAY` 帮助页读法已对照；功能块内部
  顺序按存盘顺序；ST 编译出的条件块按保存顺序执行、内部顺序由数据依赖推断，**尚未经厂商仿真核对**；
  AVLMT 的组合限幅/时序假设见[引脚表](pin-tables.md)；DVDRV 未覆盖路径和 ESD/超时优先级待核实。
  结果引用统一标 **[离线仿真]**，来源范围见[实现来源与验证边界](../../../../docs/implementation-evidence.md)。

## 改动前后

- 改动前用 `apu lint`、`apu xref`、`apu inspect --blocks` 核对影响，并从已审核的原工程建立[回归基线](regression.md)；按[副本编辑](editing.md)先备份、
  预览、`--to` 写新副本，再用 `apu diff <原工程> <副本> --exit-code` 核对程序与点表差异。
- 算法源修改后区分 `apu inspect` 的 `compiled_source: fail` 和副本验证的 `pending`，不能直接判通过；由用户在 UWin 编辑器打开、编译、
  存盘后复查。需要自动回归时按[回归基线](regression.md)建立或回放外部基线，并按[验证](validation.md)
  逐项检查，不把 `skipped`、`pending` 或缺少测试当作通过。
