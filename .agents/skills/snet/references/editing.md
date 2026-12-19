# 离线工程副本编辑

仅在用户明确要求修改离线工程时使用。工程副本命令默认只预览（下文单文件转换另有规则）；`--to <NEW_DIR>` 才写位于源工程之外、尚不存在的新副本，源工程不动（复制或写出期间源文件变化会中止）。单次命令写出后会自动验证并在 stderr 报告，`fail` 时非零退出且副本仅供诊断；多项修改和完整交付用 `project batch`。验证项目、JSON stdout/stderr、失败退出、回滚与交付清单见[验证与交付](validation.md)；算法修改前按 [regression.md](regression.md) 建立外部基线，画面前后核对见 [pictures.md](pictures.md)。

以下 `snet` 代表已选定的 `& $snet`。`<PROJECT>` 等为占位符，`[...]` 表示可选参数，不能原样输入 PowerShell。编辑计划用严格 UTF-8 JSON，按需求挑选操作，不能把示例中的对象编号、站号或所有步骤原样套用。

### 改工程文件（离线副本实验，非分析）

优先使用专用工程命令。以下单文件工具会直接写输出文件，没有默认预览，必须另选副本中的新路径；它们不是只读排查步骤。

```powershell
snet project-file-decode <FILE> out.txt          # 解密成可读文本
# ...改 out.txt 里的字段...
snet project-file-encode <ORIGINAL> out.txt <COPY_FILE>   # 用原文件当模板重新封装（明文须等长）
snet project-file-encode --allow-resize <ORIGINAL> out.txt <COPY_FILE>   # 明文长度变了也能封装
```

- `project-file-encode` **拒绝** `DEST == TEMPLATE`，厂商原文件不可能被覆盖；永远写到别处。
- 默认**拒绝变长**（`must preserve plaintext length`）——对定长记录的 `rdb/*.db` 这是保护，别绕。
  文本容器（`Data63/pic/*.pic`、`PicGroup.cfg`、`CtrlPrjSrc.iec`）改完长度几乎必变，加
  `--allow-resize`：按 4096 字节重新分块、改写文件头里的块数/尾块长度，块密钥沿用模板同序号块。
  `.pic` 没有 `.hash` sidecar；专用控件（按钮/数值框）的文字、颜色、位号在同名 `.dtx`
  （定长二进制记录）里。验收时将两份文件一起核对。
- 写完必须重算 sidecar：`<COPY_FILE>.hash` = 该文件字节的 CRC32-IEEE，**小端 4 字节**
  （`project-file-encode` 会把 CRC32 打出来；`apu inspect` 的 `hash:*` 检查项可复核）。
- 分清站算法和 `Cfg/apu` 子程序库的作用范围。用专用命令确定要改的文件，不要向同名文件同步套用修改。
- `project-file-encode` 是手工底层封装，不走单次编辑的 `--to` 流程或自动验证；校验和需自行重算，并用 `project verify` 或 `apu inspect` 人工复查。

**改记录点的工程量程** → `snet project set-range`（默认只预览，`--to` 才写新副本）：

```powershell
snet project set-range <PROJECT> --data-directory Data01 --range TAG0201:0:15                 # 预览：旧量程 -> 新量程、会动哪些文件
snet project set-range <PROJECT> --data-directory Data01 --range TAG0201:0:15 --to <NEW_DIR>  # 写到新目录（不能在源目录里、不能已存在）
```

- 量程在 `dev_v1.db` 记录的转化块：u32 `+0x2C` 启用、f32 `+0x34` 上限、`+0x38` 下限；旧 `dev.db`
  对应 `+0x30/+0x34`，一起改。`_c.db` 按原来是“明文 CRC”还是“文件 CRC”重算，对不上就拒绝写。
- **只接受转化已启用的点**；启用 / 关闭转化仍在厂商数据库组态里做。`+0x3C/+0x40` 不动。
- 复制/写出期间源工程不能变化（工具按完整文件清单逐文件校验，包括 `curinfo.db`）；源变化会中止，先停止 UWin 编辑/保存再重试。
  副本只比源多出这 4 个文件的改动。改完要用 UWin 编辑器打开副本核对、编译后由现场人员处理后续步骤。

**加 / 改记录点和点组** → `snet project edit-points`（默认只预览，`--to` 写新副本）：

```powershell
snet project edit-points <PROJECT> --data-directory Data01 --spec points.json                 # 预览：分到的点号/组号、会动哪些文件
snet project edit-points <PROJECT> --data-directory Data01 --spec points.json --to <NEW_DIR>
```

```json
{ "add_groups": ["PRG_CALC_2_6"],
  "add_points": [
    { "tag": "TAG1001_K",   "type": "float", "comment": "示例配比K", "initial": 2.6, "range": [0, 5], "group": "PRG_CALC_2_6" },
    { "tag": "TAG1001_ALM", "type": "int",   "comment": "示例配比偏离报警", "alarm": true, "group": "PRG_CALC_2_6" } ],
  "set_points": [ { "tag": "TAG1001_EN", "comment": "...", "initial": 0, "group": "...", "rename": "..." } ],
  "rename_groups": [ { "from": "OLD", "to": "NEW" } ] }
```

- 新点占**最小空闲点号**、新组占**最小空闲组号**（≥0x100），和数据库组态工具一致；已用 2026-11-11
  TAG1001_K/EN/ALM + 组 PRG_CALC_2_6 的实际存盘逐字节对过（只有保存计数器不同）。
- `alarm: true` 是开关量报警的默认记录（int 点）；模拟量报警用 `"alarm_like": "已有报警的点"` 复制。
  `range` 只给 float 虚点加转化块；已有硬件点改量程用 `set-range`。改名会提示：画面里按位号
  `"TAG.AV"` 引用的地方要手改（算法按点号引用，不受影响）。
- 动 `base/curinfo/info/dev_v1/dev/alarm/dgrp.db` 与 4 个 `_c.db`；之后厂商工具打开副本核对，算法要重新编译。

**删点 / 删点组 / 点属性（单位、掉电保持、特征标识、报警、转化）** — 同一个 `edit-points` 的 spec 字段，
**未与厂商存盘核对（只用于实验副本）**：

```powershell
snet project edit-points <PROJECT> --data-directory Data01 --spec attrs.json --system-dir <UWin\System> [--to <NEW_DIR>]
```

```json
{ "delete_points": ["OLD_TAG"],
  "delete_groups": ["EMPTY_GROUP"],
  "point_attributes": [
    { "tag": "TAG0601", "unit": "℃", "retain": true, "feature": "ABCD EFGH",
      "alarm": { "enabled": true, "level": "important", "high": 80.0, "low": false, "deadband": 0.5 },
      "conversion": { "low": 0.0, "high": 200.0, "k1": 1.0, "k2": 0.0, "reverse": false } },
    { "tag": "OLD_UNIT", "clear_unit": true } ] }
```

- 先删点（释放的点号可被同一 spec 的 `add_points` 重用），点组最后删（组必须已空）；`point_attributes` 的 `tag` 可以是同一 spec 新加的点。
  `unit` 是 `unit_0.ut` 的打包 id（如 `2049`）或符号（`"℃"`）；**符号需要 `--system-dir <UWin\System>`**（读其中的 `unit_0.ut`，同时核对 id），不给时只能写 id。
  `alarm` / `conversion` 里没写的字段保持原样；`conversion.enabled: false` 关转化且不能与其它字段同用。
- 输出会列出被删的点 / 组、每个点的属性改动，并在 `unverified_operations`（JSON 另有 `verified_against_vendor`）与文本的 `UNVERIFIED` 行里写明
  哪些操作未核对（`delete_points`、`delete_groups`、`point_attributes.*`）；这些告警和 `note:` 一并打印，别当没看见。
  需要的参考存盘清单见本机内部笔记（不入 Git）。

**子程序（ST / FBD）：读、单独仿真、改库** → `apu inspect` / `apu sim` / `apu test` / `snet apu subprogram`（docs §17）：

```powershell
snet apu inspect <PROJECT> --system-dir <UWin\System> --pou LPF --blocks        # 语言、三段变量、ST 源码、编译出的块（IF 列=条件块）与执行顺序
snet apu sim  <PROJECT> --system-dir ... --pou LPF --set LPF.INPUT=10 --at 10s:LPF.INPUT=20 --watch LPF.Y --watch LPF__TEST:#1.YM
snet apu test <PROJECT> lpf.tests.json --system-dir ...                          # spec 顶层 "pou": ["LPF"]
snet apu subprogram <PROJECT> --spec sub.json [--system-dir <UWin\System>]     # 预览 + 检查；--to <NEW_DIR> 才写副本（FBD 要 --system-dir）
snet apu activate <PROJECT> --data-directory Data01 --name LPF --to <COPY1>      # 激活（库里须已编译）
snet apu add-blocks <COPY1> --data-directory Data01 --system-dir ... --spec ins.json --to <COPY2>   # "type": "LPF" = 插入实例
snet apu edit <COPY2> --data-directory Data01 --spec links.json --to <COPY3>     # 实例输出连到下游块
```

- 厂商界面：子程序只能在 **工程管理器 → 全局模块 → 工程子程序管理器**（= `Cfg/apu`）里建和改，根节点右键“新建程序”，类型选 文本语言(ST)；
  变量要**先左键选中段名行再右键“增加变量”**（加到选中的段）；站里“子程序”节点右键“激活子程序”，程序画布右键“插入子程序”。
- `--pou` 恰好是子程序名时，`sim`/`test` 生成测试程序 `<FB>__TEST`（一个实例，周期 10）：输入/输出是虚拟点 `LPF.INPUT`、`LPF.Y`（初值取声明），内部变量 `LPF__TEST:#1.YM`。
  只有在库或站里**编译过**的 ST 子程序才有块可跑（未编译的只有源码）。
- ST 编译成普通块：`MULADD`/`CMPR` + **`条件功能`（类型 90）** 做 IF/ELSE；块记录末字段 = 管它的条件块号，引脚 kind 11 = 直接引用 `块<<16|输出`，
  记录 16 = 执行顺序（与保存顺序相反；按依赖关系推断，**未用厂商仿真核对**，结果里会注明）。
- `sub.json`：`{"name": "LPF", "create": "ST", "inputs": [{"name": "INPUT", "type": "REAL"}, {"name": "A", "type": "模拟量", "initial": 0.0476}],
  "temps": [...], "outputs": [{"name": "Y", "type": "REAL"}], "source_file": "lpf.st"}`；不写 `create` = 改已有 ST 子程序，给出的段整段替换（顺序=引脚顺序）。
  预检会拦下踩过的坑：保留字（**`IN`** 不能当变量名，表见 docs §17.1）、未声明的名字、**读了 VAR_OUTPUT（输出变量不可读）**、写了 VAR_INPUT、`IF`/`END_IF` 不配对、变量名 `LO`（编辑器对话框不收）、**IF 分支里内层 IF 和普通语句混写**（编辑器报“嵌套的内层IF、CASE语句前后不能有其他普通语句”：一个分支要么全是 IF、要么全是普通语句，顶层随便）；
  有 error 时 `--to` 拒写。状态要跨周期保留就放 VAR_TEMP（`YM := …; Y := YM;`），别读输出。`ELSEIF`/`ELSIF` 都没编译验证，用两个独立 IF 最稳；ST 没有循环。
- 只动 `Cfg/apu/CtrlPrjSrc.iec(.hash)`，旧版本编译出的块会丢掉（结果是未编译形态）；站里副本不动：之后在工程子程序管理器编译，再到站里激活/更新、F9。
  新建结果已与编辑器存盘逐字符对过。
- **FBD 子程序**（docs §17.5）：`{"name", "create": "FBD", "inputs"/"outputs"/"temps", "blocks": [同 add-blocks 的块]}` + `--system-dir`；
  引脚写常量、`"$变量名"`（输入脚接 VAR_INPUT/VAR_TEMP，输出脚接 VAR_OUTPUT/VAR_TEMP）或 `{"from": "id", "out": n}`；**块按给出的顺序执行**（读后面块的会 warn）。
  与编辑器存盘逐记录一致（只差走线）；FBD 子程序**不用在库里编译**，直接 `apu activate`。已有的 FBD 子程序不能用 snet 改。
- **激活 / 插入实例 / 连线**（docs §17.4，按 S0→S3 四次编辑器存盘逐项核对）：`apu activate` 把库里**已编译**的子程序复制进站（新站号、新 arith id，定义与编辑器逐字节相同）；
  `apu add-blocks` 的块 `"type": "<子程序名>"` 生成实例（2 个 arith id、3 个 entries、最小空闲运行单元 + 展开，块记录与编辑器逐字节相同；`inputs` 按 `EN, VAR_INPUT…` 编号，
  未给的输入取声明初值）；实例输出连下游用 `apu edit link`（新线取最小空闲线号，目标块换新 arith id，与编辑器一致）。三步各写一个副本，最后在编辑器里打开、F9。
  ST、FBD 子程序都对过编辑器；删实例、断线换号尚无样本。
- **子程序注释**（实例悬停时显示的说明；变量注释不显示）：`{"name": "THALM", "comment": "第一行\n第二行"}` 只改注释，库和站里激活的副本一起改，不用删调用、不用重新激活。
  `"layout": {"块号": [x, y], …}`（可和 `comment` 一起）同样只改子程序内部块的位置并重画连线；排完用 `apu render --pou <子程序>` 看图（块高 ≈ 16 + 18×引脚数，左上角留给注释框）。
- 实例自己占 ⌈(1+输入+输出+临时)/8⌉ 个运行单元（1 = 隐含 EN）；错了编辑器报“初始化调度树失败”。
- **实例的执行时刻 = 它自己的运行单元号**，默认取最小空闲号，可能排到它读的块前面（晚一个周期）：实例块加 `"run_after": <块号>` 让它排在该块之后。
  替换旧逻辑后用 `apu sim --export` 新旧两份逐周期对比（docs §17.5 的 THALM 做法）。

**用子程序替换现有逻辑：完整流程**（THALM / LPF 走过的路，2026-11-15～16；每步 `--to` 一个新副本，原工程不动）：

1. **先读懂原逻辑**：`apu inspect --blocks` 看引脚；CMPR 用的是哪个输出（`>` `>=` `=` `<=` `<`）要按连线起点行号判断——严格 / 含等于直接影响等价性（停机时 e = 0、液位正好等于阈值）。
   控制器 CMPR 里 `<` ⇒ `<=`、`>` ⇒ `>=` 恒成立，可用来拼“INC 选严格 / 含等于”。
2. **选语言**：ST 编译出的块很多（THALM ST 版 49 块 / 实例，FBD 版 10 块），简单组合逻辑优先 FBD。
3. **建子程序** `apu subprogram`（FBD 带 `--system-dir`），**单测** `apu test <副本> x.tests.json --data-directory Cfg`（`"pou": ["名"]`）。
4. **激活** `apu activate` → **删旧块** `apu edit delete_block`（+ 需要时 `set_input` 重接）→ **插实例** `apu add-blocks`，读上游块的实例写 `"run_after": <上游块号>`。
5. **新旧对比**：同一组 `apu sim --set/--at … --every 0.5s --export` 跑原工程和副本，逐格比 CSV 要 0 差异；再跑现有 `apu test` 文件，结果应与原工程相同。
6. **用户在编辑器打开副本、F9、存盘**，然后复查 `apu inspect`（`compiled_source` = pass、实例数）并**重跑第 5 步**（F9 后单元号可能被改）。
   编辑器报错先查 docs §17：“初始化调度树失败” = 实例单元数，“嵌套的内层IF…” = ST 分支混写。
7. **交付**：`comment` 写子程序注释（悬停说明）、`layout` 排版并 `apu render --pou` 看图；用户换工程目录前先停运行环境，旧目录改名留作回退，
   需要的话把旧目录的 `Data63\hdata`、`Event` 带过去（副本里的历史只到复制那一刻）。大改动顺手写变更说明 + 现场测试记录表。

**协同操作站不会自动同步工程**：下装只更新控制器。另一台操作站要在工程管理器工具栏“操作站间数据管理”→ **工程同步**（推整个工程，厂商帮助 12.4），
或双击控制站 →“控制站模块及版本信息”→ 选节点 → **站点同步 → 全站同步**、对方点“接受”（帮助 13）。前提是“协同操作站配置”两边都是“正常”（帮助 12.1，配置在 `Cfg\InterStnSync.cfg`）。

**新建程序 / 往程序里加块** → `snet apu add-program` / `snet apu add-blocks`（同样预览 / `--to`）：

```powershell
snet apu add-program <PROJECT> --data-directory Data01 --name PRG_CALC_2_6 --cycle 10 [--group CALC] --to <NEW_DIR>
snet apu program-group <PROJECT> --data-directory Data01 --add CALC --place PRG_CALC_2_6:CALC --to <NEW_DIR>
snet apu add-blocks  <PROJECT> --data-directory Data01 --spec blocks.json --system-dir <UWin\System> --to <NEW_DIR>
```

- 程序名惯例 = 点组名；`cycle` 是基本周期倍数（10×50 ms = 500 ms，编辑器默认）。`--group` 把新程序放进
  FBD程序 下的程序组（没有就建）；`program-group` 单独建组、把已有程序放进组。spec 里写
  `"new_program": {"cycle": 10, "group": "CALC"}` 可一步完成“建程序（进组）+ 加块”。
- blocks.json：`{"pou", "blocks": [{"id","type","x","y","inputs": {"2": 2.6 | "@TAG" | {"from":"id","out":1} | {"block":12,"out":1}},
  "outputs": {"1": "@TAG"}}], "labels": [{"x","y","text"}]}`；引脚号同 `apu inspect`（输入 1 是 EN）。块从工程里
  同类型的块克隆（工程里没有的类型会拒绝），运行单元数按工程自己的 ArithID.def 实测。
- 生成的程序已和编辑器存盘逐记录对过；**仍须在编辑器里打开、编译（F9）**，eng/structctl 由编译生成，下装前复核。

**改已有程序里的东西（引脚值 / 连线 / 删块）** → `snet apu edit`（同样默认预览，`--to` 才写新副本）：

```powershell
snet apu edit <PROJECT> --data-directory Data01 --spec edit.json                  # 预览：每步效果、会动哪些文件
snet apu edit <PROJECT> --data-directory Data01 --spec edit.json --to <NEW_DIR>   # 写副本，原工程不动
```

```json
{ "pou": "PRG001",
  "ops": [
    {"op": "set_input", "block": 1, "pin": 2, "value": "@TAG0101_SV"},
    {"op": "delete_block", "block": 2},
    {"op": "set_negate", "block": 7, "pin": 3, "negate": true},
    {"op": "set_output", "block": 119, "pin": 1, "value": null},
    {"op": "link",   "from": {"block": 119, "out": 1}, "to": {"block": 200, "pin": 2}},
    {"op": "unlink", "to": {"block": 200, "pin": 2}},
    {"op": "move_block", "block": 7, "x": 400, "y": 200},
    {"op": "move_label", "label": 8800, "x": 20, "y": 15},
    {"op": "delete_label", "label": 8801},
    {"op": "set_cycle", "cycles": 20},
    {"op": "set_manual_order", "manual": true},
    {"op": "set_block_order", "block": 5, "position": 0, "manual": true},
    {"op": "set_program_tags", "run_enable": "@TAG", "run_time": null} ] }
```

- `set_input` 数字是常量，`"@TAG"` 是记录点，`null` 清空；有连线时会拆线。`set_output` 绑点或用 `null` 解绑，有线先 `unlink`。`set_negate` 加 `"output":true` 改输出脚。变量示例中的输入读 `VAR_INPUT`/`VAR_TEMP`，输出写 `VAR_OUTPUT`/`VAR_TEMP`，`var` 与 `value` 二选一。
- `delete_block` 连同关联线一起删除。`move_block` 的 x 是列中线、y 是顶部；注释编号看 `labels[].id`。`set_cycle` 用基本周期的 1、2、5、10、20、50 或 100 倍；`set_block_order` 用于手动排序，位置从 0 起。
- 块号是 `apu inspect` 的 `#N`，引脚 1 起（输入 1 是 EN，EN 不能接线）。**新块仍用 `add-blocks`**，两者串联
  （先 `edit`，再对它的 `--to` 副本 `add-blocks`）；“在连线中间插块” = 解绑/拆线 + 加块。
- `link`：新线取最小空闲线号（从 512 起），并给**目标块**换一个新 arith id（记录 15 槽第三字段，ids/entries 各 +1）——与编辑器 2026-11-15 的存盘一致（docs §17.4）；
  走线折点与编辑器不同（不影响逻辑）。`unlink` / `delete_block` 同样给下游块换版本并让计数器 **+1**（据样本推断，未经存盘核对）。
- 引脚/连线记录是 `add-blocks` 逐字节对过编辑器的布局；**删块 / 断线的计数器（记录 15/6、ArithID 段）是按样本文件与报文对照推出来的，没有对编辑器逐字节验证**，
  所以改完必须在编辑器里打开副本、F9 编译；`apu inspect` 的 `compiled_source` 在编译前会是 **fail**（预期）。自动验证在算法源变化时会把该观测值报为 `pending`，仍需编译后复查，见[验证与交付](validation.md)。
- 改前先用 `snet apu lint` / `apu xref` 看清影响面（谁读写这个点、哪些块是转手）；改后用 `apu inspect` 核对哈希、
  `arith_counts`、`links`、`block_slots`，再 `apu lint` 复查，最后用 `apu diff` 证明副本只改了该改的。
  细节与实例见本机内部笔记 §12（不入 Git）；删除 / 计数器 / 排序的依据见本机内部笔记（不入 Git）。
- **未与厂商存盘核对（只用于实验副本）** 的 op / 字段：`delete_block`、`unlink`、`delete_label`、`set_cycle`、`set_manual_order`、`set_block_order`、
  `set_program_tags`、变量绑定（`set_input` 的 `{"var": …}`、`set_output` 的 `"var"`，输出标为 `set_input(var)` / `set_output(var)`）、`"scope": "library"`（输出 `scope: library`）、`"bump_pin_edits": true`。命令输出（文本里的 `UNVERIFIED` 行、JSON 的
  `unverified_operations` / `verified_against_vendor`）会列出这次用到了哪几个，本次未用到时 JSON 的 `verified_against_vendor` 可为 true；库的 `note:` 告警照常打印。示例：

  ```json
  { "pou": "PRG001",
    "ops": [
      {"op": "set_input",  "block": 3, "pin": 2, "value": {"var": "TMP1"}},
      {"op": "set_output", "block": 2, "pin": 1, "var": "TMP1"},
      {"op": "set_cycle", "cycles": 20},
      {"op": "set_block_order", "block": 5, "position": 0, "manual": true} ] }
  ```

  `"scope": "library"` 改**子程序库**里功能块的内部（块号同 `apu inspect --pou <子程序>`，不写计数器；站里已激活的副本不变，要在站里取消激活再激活），
  此时 `--data-directory` 写 `Cfg`：

  ```powershell
  snet apu edit <PROJECT> --data-directory Cfg --spec libedit.json [--to <NEW_DIR>]     # libedit.json: {"pou": "THALM", "scope": "library", "ops": [...]}
  ```

  `"bump_pin_edits": true` 让引脚值编辑（`set_input` / `set_negate` / `set_output`）也像编辑器那样升版本计数器；默认不升，文本其余部分逐字节不变。
  删程序 / 程序组 / 子程序、改名、调程序运行次序见下面的 `apu structure`。

### 库级创建 / 删除 / 编辑（离线副本；**未与厂商存盘核对，只用于实验副本**）

下面六个命令是 2026-11 新加的库级操作（`snet_protocol::{project_ops, io_config_project, history_config, picture_edit}`、`snet_apu::crud`），
依据是对样例文件的格式分析，**没有一个拿厂商存盘逐字节对过**。共同约定：

- **默认只预览**；`--to <NEW_DIR>` 才写一个**新**目录（不能已存在、不能在源工程里面；原工程永远不动，复制后会逐文件校验）。
- `--spec` 是 UTF-8 JSON（可带 BOM），`{"ops": [...]}` 按顺序执行，后一个操作看得到前一个的结果；字段拼错 / 多余会直接报错。
- 文本输出带 `note:` 告警和一行 `未与厂商存盘核对 (verified_against_vendor: false)`；`--output json` 顶层带 `mode`（`preview|written`）和 `verified_against_vendor: false`，并各有 `warnings` / `output` / `next_steps` 等字段（多数另有 `command`；`apu structure` 等结构略有不同，以实际输出和 `--help` 为准）。**这些告警必须转述给用户**，不要只报“成功”。
- 单次命令带 `--to` 写出后会自动验证并在 stderr 输出 `verification`（见[验证与交付](validation.md)）；验证 `fail` 时非零退出，副本仅供诊断。写出后的下一步一律是：用 UWin 编辑器打开副本核对、需要时编译，再与原工程 diff；没做完这一步别把副本交给现场。

**工程 / 站点生命周期** → `snet project station` / `snet project new`（`snet_protocol::project_ops`）：

```powershell
snet project station <PROJECT> --spec ops.json                      # 预览：净效果（建/删目录、重写/新建的文件）+ 告警
snet project station <PROJECT> --spec ops.json --to <NEW_DIR>
snet project new --spec new.json [--template <PROJECT>] [--to <NEW_DIR>]   # 注意：新建没有源工程，所以也是 --to 才写
```

```json
{ "ops": [
    {"op": "add_station", "id": 1, "station_type": 100, "name": "CS2", "comment": "", "snet_address": 6, "controllers": 2},
    {"op": "rename_station", "id": 1, "name": "CS2B", "comment": "说明"},
    {"op": "rename_project", "name": "NewName", "comment": "..."} ] }
```

另外两种 op：`{"op": "add_station", "operator": true, "name": "OS"}`（操作站，工程里没有时才能加）和 `{"op": "remove_station", "id": 1}`。

```json
{ "name": "Demo", "comment": "", "stations": [
    {"id": 0, "station_type": 100, "name": "CS1", "snet_address": 4, "controllers": 2},
    {"operator": true, "name": "OS"} ], "link_files": true, "inter_stn_sync": false }
```

- 站 ID 0..61 = 控制站（`id 0` = `Data01`），操作站固定 ID 62 / `Data63`；`controllers` 1 单机 / 2 冗余（默认 2）；`snet_address` 必填且不能与别的站的地址段重叠（这条规则是 snet 自己的）。
  `remove_station` 会把控制站**整个 `DataNN` 文件夹**从副本里删掉（操作站的文件夹默认保留，`"delete_operator_folder": true` 才删），同时清理互访授权表；别的站里引用它的点**不检查**。
  `rename_station` 同步改 `DesignIO.cfg` 里的站名（点位号 `CS1_...` 是自由文本，不改）。多个操作合并成**一次**净计划（`ProjectCfg.cfg` 只写一次）。
- `project new` 只生成骨架：`ProjectCfg.cfg`、`DataServiceCfg.cfg`、站文件夹，外加（`link_files`）站间授权表与每个控制站的空 `StnLinkSf.cfg`；点表、`DesignIO.cfg`、算法文件要之后在编辑器里或用 snet 自己的编辑命令建。
  **工程 ID 高 32 位每次随机**（厂商用网卡地址，snet 从不读本机网卡），低 32 位是创建时间；写完文本模式会打印新 ID。
  `--template <PROJECT>` 只读地从已有工程取懒创建的根文件（`Cfg/Odb/General.cfg`、`Cfg/Ft.cfg`、`Event/CtlSys.st`、`VSConfig.dat`、`Cfg/struct.tmp`）并盖上新工程 ID。
  无用户账号、保存计数器等细节见输出里的告警。

**I/O 硬件组态** → `snet project hardware-edit`（`snet_protocol::io_config_project`，改 `DataNN/cfg/DesignIO.cfg` + `.hash` 和 `CfgPos.cfg`）：

```powershell
snet project hardware-edit <PROJECT> --data-directory Data01 --spec hw.json [--to <NEW_DIR>]
```

```json
{ "ops": [
    {"op": "add_module", "slot": 2, "board_type": 6, "terminal": 17, "redundancy": "single", "cabinet_position": 3, "poll_time": 100},
    {"op": "set_channel_signal", "slot": 2, "channel": 0, "signal_type": 4},
    {"op": "set_poll_time", "slot": 2, "poll_time": 50} ] }
```

- op：`add_module` `delete_module` `change_board` `set_redundancy` `set_terminal` `set_poll_time` `set_channel_signal` `set_channel_blk`（字段见 `snet project hardware-edit --help`）；
  对象是 `slot` 所在的**整个冗余组**。多个 op 用临时副本串起来，只有最后一步写到 `--to`。
- **点库（`rdb/*.db`）不会被改**：预览里每步都打印 `affected_links`（哪些点的模件 / 通道链接会断、方向或量程类型变了、要 `unlink` 还是复核）和
  `rdb_requirements`（点库侧应该怎么跟着改，厂商组态工具自己也不写点库）。**不要把一份有 `affected_links` 的副本当成可用工程**——先用 `project edit-points` 之类处理这些点，或让用户在厂商工具里重新链接。
- 板卡类型号 / 端子码 / 信号类型号对照 `project hardware --system-dir …` 打印的组态，别猜。

**历史记录组态** → `snet history config-edit`（`snet_protocol::history_config`；`--to` 在这个子命令里是**输出目录**，不是 `query` 里的结束时间）：

```powershell
snet history config-edit <PROJECT> --spec hist.json [--data Data63] [--to <NEW_DIR>]
```

```json
{ "ops": [
    {"op": "add_period", "seconds": 60},
    {"op": "add_group", "name": "G1", "period": 0},
    {"op": "add_point", "station": 0, "packed": 5, "group": 0, "qs_follow": true, "precision": 0.0},
    {"op": "set_file_keep", "keep": 30} ],
  "dl_ops": [ {"op": "set", "info_id": 16777217, "max": 100.0, "min": 0.0} ] }
```

- `ops` 改 `<data>/his/hdb.cfg`（`add_period` `delete_period` `add_group` `rename_group` `delete_group` `add_point` `remove_point` `set_point_group`
  `set_point_qs_follow` `set_point_precision` `set_file_keep` `set_save_path`；`station` = 站 ID，`Data01` 是 0，`packed` = `project inspect` 的 `packed_index`），
  `dl_ops` 改工程根目录的 `Cfg/dl.db`（显示上下限；不存在就新建）。`--data` 默认 `Data63`（操作站）。`add_group` 的 `period` 和各 `*_point` 的 `group` 是
  已有记录类型 / 记录组的序号（`snet history info` 列出）；一次 spec 里先 `add_period` 再用它的序号是否可行，以预览输出的 `-> index N` 为准。
- 副本是完整工程复制，只有这些文件不同；输出里有记录点数前后、版本计数器前后和 `counter_problems`（计数器与记录对不上时才有内容）。已写进 `hdata/` 的历史数据不动。

**算法结构** → `snet apu structure`（`snet_apu::crud`）：

```powershell
snet apu structure <PROJECT> --data-directory Data01 --spec struct.json [--to <NEW_DIR>]    # 站里的程序
snet apu structure <PROJECT> --library --spec struct.json [--to <NEW_DIR>]                  # 工程子程序库 Cfg/apu
```

```json
{ "ops": [
    {"op": "rename_pou", "from": "OLD", "to": "NEW"},
    {"op": "move_program", "name": "PRG003", "to_index": 0},
    {"op": "delete_program", "name": "UNUSED"},
    {"op": "delete_group", "name": "CALC", "delete_members": false},
    {"op": "delete_subprogram", "name": "TPf"} ] }
```

- `--data-directory` 与 `--library` 二选一。`move_program` 给 `to_index`（从 0 起）/ `before` / `after` 三者之一；`delete_group` 的组里还有成员时拒绝，除非 `delete_members: true`（子程序组加 `"subprogram": true`）；
  被调用的子程序不能改名、有实例的不能删；删程序会释放它的运行单元。
- 只动 `CtrlPrjSrc.iec(.hash)` 与 `ArithID.def(.hash)`；**编译产物（`structctl.db`、`eng0000*.prj*`）还是旧的**，所以 `apu inspect` 的 `compiled_source` 在编辑器里重新编译前是 fail（预期；自动验证在算法源变化时报告为 `pending`，见[验证与交付](validation.md)）。
  下装前必须在编辑器里打开、检查程序树、F9。

**画面（程序级）** → `snet pic edit`（`snet_protocol::picture_edit::PictureProject`）：

```powershell
snet pic edit <PROJECT> --spec pic.json [--data Data63] [--to <NEW_DIR>]
```

```json
{ "ops": [
    {"op": "add_group", "parent": "Root", "name": "NewGroup"},
    {"op": "new_picture", "name": "P_NEW", "kind": "popup", "group": "NewGroup", "width": 300, "height": 200},
    {"op": "copy_picture", "from": "P_OLD", "to": "P_COPY", "group": "NewGroup"},
    {"op": "rename_picture", "from": "P_COPY", "to": "P_COPY2"},
    {"op": "move_picture", "name": "P_NEW", "group": "Root"},
    {"op": "delete_picture", "name": "P_OLD", "check_references": true},
    {"op": "set_startup", "name": "P_COPY2"} ] }
```

- op：`new_picture`（`kind` `popup`（默认，需要 `group`）/ `main`（进 `Root`）；可选 `position: [x, y]`、`background`（COLORREF）、`comment`）、`delete_picture`、`rename_picture`、`copy_picture`、
  `move_picture`、`add_group`、`delete_group`（组里的画面一起删）、`rename_group`、`set_startup`、`set_order`（`names`：主画面标签顺序）。
  `delete_picture` 默认检查别的画面里还有没有“打开 / 关闭这张画面”的动作（有就打印告警，仍然会删）；`rename_picture` 默认同步改这些动作和 `PicProject.cfg` 里的引用。
- 预览列出会写 / 会删的文件（`.pic` `.dtx` `.wtx`、`PicGroup.cfg`、`PicProject.cfg` + `.tmp`）；`--to` 得到的是整个工程的副本，只有这些文件不同。
  对象级编辑支持克隆、属性、链接和事件，操作均未与厂商存盘核对；`new_picture` 新建的是空画面，之后在画面编辑器里画。画好后用 `pic render` 出前后对比图。
- 画面里按位号写的 `"TAG.AV"` 链接不会随点改名更新。用 [project batch](batch.md) 排列点表、算法和画面步骤，显式修改链接并复查残留。打开画面的目标用 `set_popup_target`，赋值目标用 `set_event_target`。画面前后核对见 [pictures.md](pictures.md)，写出后的自动验证和交付见[验证与交付](validation.md)。

**对比改前改后** → `snet apu diff`（只读）：

```powershell
snet apu diff <原工程> <副本> --system-dir <UWin\System>                 # 程序（块/引脚/注释框）+ 点表
snet apu diff <原工程> <副本> --system-dir ... --pou CALC --layout       # 只看某程序；--layout 含位置
snet apu diff <原工程> <副本> --system-dir ... --exit-code               # 有差异退出码 1
```

块按 `#N`、程序按名字、点按位号匹配；输入引脚比“有效来源”（连线 / 常量 / 点名 / open），所以连线 id、点号重排、
运行单元号不会出现在差异里。不比 `structctl.db` / `eng0000*.prj` / 哈希。见 §13。
