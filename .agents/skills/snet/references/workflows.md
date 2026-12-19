# 只读工作流与参考


`snet <cmd> --help` is authoritative for every flag (it is generated from
`crates/snet-cli/src/args.rs`); the lines below are **combinations worth remembering**,
not the reference. When they disagree with `--help`, `--help` wins and this file is stale.

**改工程（离线副本）速览** — 全部先预览、`--to <NEW_DIR>` 才写新目录；「未核对」= 未与厂商存盘核对，只用于实验副本：

| 想做什么 | 命令 | 状态 |
|---|---|---|
| 改记录点量程 | `project set-range` | 已核对 |
| 加 / 改点、点组 | `project edit-points`（`add_*` `set_points` `rename_groups`） | 已核对 |
| 删点 / 删点组 / 单位·掉电保持·特征标识·报警·转化 | `project edit-points`（`delete_points` `delete_groups` `point_attributes`） | **未核对** |
| 新建程序 / 程序组 / 加块 / 改引脚·连线 | `apu add-program` `program-group` `add-blocks` `edit` | 已核对（删块、断线、`set_cycle` 等见下） |
| 删程序 / 删组 / 改名 / 调运行次序 / 删子程序 | `apu structure` | **未核对** |
| 删块、断线、周期、手动次序、程序控制变量、库内改功能块 | `apu edit`（对应 op） | **未核对** |
| 加 / 删 / 改名站、改工程名 | `project station` | **未核对** |
| 新建一个空工程骨架 | `project new` | **未核对** |
| 增删换板卡、改通道信号类型 | `project hardware-edit` | **未核对** |
| 历史记录组态（周期、记录组、记录点） | `history config-edit` | **未核对** |
| 画面增删改名复制移动、画面组、启动画面 | `pic edit` | **未核对** |
| 画面对象：克隆对象（含子对象/链接/事件/`.dtx`）、改属性、改链接、改点击动作、删事件 | `pic edit` 的 `clone_object` / `set_value` / `set_link` / `clear_link` / `set_event_target` / `clear_events` | **未核对** |

### "接口没有数据 / 采不到" → diagnose first, don't guess

```powershell
snet doctor --interface-address 192.0.2.239        # default port + 4 groups on that NIC
snet doctor --connector "id=front;interface=192.0.2.239;groups=225.10.10.0,225.10.10.1;bind=0.0.0.0:46286;senders=198.51.100.4"
snet doctor --connector "..." --json               # machine-readable (exit code 1 when the path is broken)
```

`--connector` 可重复（每个接收器探一次），格式同 `snet web --connector`；`--interface-address`、
`--group`、`--allowed-sender` 会覆盖每个接收器的对应字段。

Verdicts: `地址无效` (address not on a local NIC, or cable unplugged → Windows reports
10049 even though the static IP is configured), `端口被占用` (another snet holds
46286), `组播加入失败`, `链路无流量` (address+joins fine, zero frames → cable / switch
port / controllers not running), `报文被过滤` (source filter mismatch),
`报文无法解析`, `正常`.

If the NIC counters rise while the probe sees 0 frames, the wire is delivering junk
(bad cable / bad port / USB NIC through a hub) — check `dumpcap`/Wireshark on that NIC.

### "现在有没有数据、谁在发" → `snet scan`

```powershell
snet scan --interface 192.0.2.239 --duration-seconds 15
snet scan --interface 192.0.2.239 --group 225.10.10.0 --duration-seconds 10
```

Live table of sender / station / type / project ID / head bytes, plus undecodable
counters. Stop `snet web` first (same UDP port).

### Serve the HTTP API → `snet web`

With a configured project and HMI enabled, `/api/v2/engineering` serves the current project to authenticated engineer/sysadmin sessions. See `docs/api/README.md`, `docs/api/openapi.json` and `docs/api/websocket.md`. Export is off unless `SNET_ENGINEERING_EXPORT_DIR` names an existing directory outside the project. For explicitly requested offline edits only, preview first, review the report and confirm the latest preview within five minutes. The UUID-named copy is unverified. Keep the source and follow the backup procedure before any replacement.

```powershell
$env:SNET_READ_TOKEN = "<long random>"     # required for any non-loopback --listen
# 没有配置文件：接收器、通道量程、通道标签全从工程推导
snet web --project <PROJECT> --interface-address 192.0.2.239 --database $HOME\.snet\front.db --listen 127.0.0.1:8901
snet web --project <PROJECT> --interface-address 192.0.2.239 --allowed-sender 198.51.100.4 --allowed-sender 198.51.100.5
snet web --project <PROJECT> --listen 192.0.2.216:8901   # only the office NIC
# 多接收器 / 自定义组播：--connector 可重复（与 --interface-address / --allowed-sender 互斥）
snet web --project <PROJECT> --connector "id=front;interface=192.0.2.239;groups=225.10.10.0,225.10.10.1;bind=0.0.0.0:46286;senders=198.51.100.4" \
  --connector "id=back;interface=192.0.2.239;groups=225.10.11.0,225.10.11.1;bind=0.0.0.0:46287"
```

**从工程推导什么**（`--project`）：通道量程/作用方向（`dev_v1.db` 转化块），以及通道标签——
板卡型号与信号类型来自 `DataNN/cfg/DesignIO.cfg`，每路位号/名称来自点表里链到该槽位/通道的点（同 `snet project hardware --channels`）；
接收器的 id/名称与工程 ID 也取工程。
手工覆盖仍可用：`--io-module "station:module[:model[:signal]]"`、`--io-label "station:module:channel:tag[:name]"`、
`--point-scale "packed_index:low:high:invert"`（均可重复）；不写 `--interface-address` 时用 `0.0.0.0`（多网卡不可靠）。
`--allowed-sender` 只作用于按工程生成的接收器（不给 = 不限来源；两个柜共用同一网卡/组播组时必须给）；
用了 `--connector` 就把 `interface=` / `senders=` 写进 spec。
控制器 IP 不从工程推（工程只有 SNet 地址，两个柜都是 4）。`--allow-ao` 用工程推导（含 `--io-module` / `--io-label` 覆盖）后的 AO 信号模件生成白名单。
有工程时还会挂 **`/api/v2`**（新 HMI 后端 `snet-hmi`，给独立客户端用；**开发中**，设计见 `docs/hmi-backend-design.md`）：
自带会话认证，不走 v1 读令牌层；首个管理员用环境变量 `SNET_HMI_BOOTSTRAP_ADMIN=用户名:口令`。`--no-migrate` 时不挂。
接口：`/auth/*` `/users` `/audit`、`/tags` `/live` `/ws`、`/alarms/*`、`/faceplates` `/ops/*`、`/history` `/trends/groups` `/events`、`/pictures/*`。
`/api/v2` 的写（面板操作、单点写、强制）**只在写值服务也启用时**才有（同一个写服务、同一份白名单与审计 JSONL），
另需登录会话 + 能力 + 两段式确认（prepare → commit）+ 审计成功；`--allow-faceplates` 把面板操作用到的**浮点**点按工程量程
加入白名单。**整型点（电机启停脉冲 SR1/SP1、手自动 AM）一律拒写**：写值记录对整型点的编码（flags 值类型位）尚未现场验证。

The backend serves no pages or static assets. Use `GET /api/snet/controllers` to check the read API. When a read token is configured, send `Authorization: Bearer $SNET_READ_TOKEN` for `/api/snet/*`. Deploy the WebUI separately. Windows Firewall must allow the
program on the **network profile in use** — the existing rules for `snet.exe` are
`Public` only, while the WLAN is `Private`:

```powershell
New-NetFirewallRule -DisplayName "SNet console (snet.exe)" -Direction Inbound `
  -Program "%USERPROFILE%\.cargo\bin\snet.exe" -Action Allow -Profile Private,Domain
```

### 上电验收 → `snet check`

```powershell
snet check --interface-address 192.0.2.239 --project %USERPROFILE%\Documents\projects\CS01
snet check --input field.snetcap --json      # offline replay, same checks
```

### 单个通道对不对 → `snet check-channel`

```powershell
snet check-channel --module 0 --channel 8 --interface-address 192.0.2.239 --project ...\CS01
```

Compares the physical channel (mA / diagnostic) with the linked point value.

### 抓包与单包解码 (offline)

```powershell
snet replay field.snetcap --output json       # dry run, no database
snet replay field.snetcap --persist --connector-id field-test
snet inspect packet.bin ; snet rdb packet.bin ; snet io packet.bin
snet snapshot --limit 50 ; snet io-snapshot --module-index 3 --channel 13
```

### 工程解析 (read-only)

```powershell
snet project inspect  <PROJECT> --output json        # 736 points for CS01: tag, packed_index, info_id, 模件/通道, 量程
# PowerShell 示例使用用户自行提供的 System 目录。未配置时省略 --system-dir 并核对缺失项。
snet apu inspect <PROJECT> --system-dir "$env:SNET_UWIN_SYSTEM"
snet apu inspect <PROJECT> --system-dir ... --blocks --pou PRG001
snet apu lint <PROJECT> --system-dir ...             # 静态检查：AM 接了输出、MUX5 越界选到 0、TON 的 PT 折秒、记录点多处写入…（--level warn 只看缺陷）
snet apu lint <PROJECT> --system-dir ... --pou CALC --rule ton-pt-cycles
snet apu xref <PROJECT> TAG0101_SV 0x1400071 --system-dir ...   # 谁写谁读这个点（位号或点表里没有的 InfoID）；--contains 按位号/注释子串
snet project id-scan <PROJECT>                        # every project-ID copy, mismatches
snet project config <PROJECT> --system-dir "$env:SNET_UWIN_SYSTEM"     # ProjectCfg.cfg：工程名/注释/创建·修改时间/站表（类型、SNet 地址、控制器数、SNet 工作模式）、GPS 时钟
snet project hardware <PROJECT> --system-dir "$env:SNET_UWIN_SYSTEM"   # I/O 组态：槽/总线地址/板卡/端子座/信号类型 + 点链接核对
snet project hardware <PROJECT> --channels           # 每路一行：AI/AO、量程类型、挂的位号/注释/工程量程
```

`project config` shows the SNet work mode **stored in the project** (1 = 运行操作), not the live controller
state; the masked user-account file in it is never decoded (docs/uwin-project-config.md).
`project hardware` reads `DataNN/cfg/DesignIO.cfg` (格式细节见本机内部笔记，不入 Git). The module number that
points store (`module_address` in `project inspect`) is the **slot** (0..63), not the bus address
(slot 0 = bus 8). Its link check covers empty slot / channel out of range / float point on a digital board /
two points on one channel — not AI vs AO direction, and not the boards actually fitted (use a Type-1 scan).

`apu inspect` gives POUs, block-type histogram, FBD blocks with pins, links, canvas
labels, `VAR_*` declarations, plus a cross-check table (hash/CRC32, project ID,
arith counts, link/slot integrity). `--pou` filters by substring, `--blocks` dumps pins.
Check `compiled_source` compares every program block's constants / point pins / links with the
compiled `rdb/structctl.db`: **fail = the source was saved but not compiled** (the controller would get
the old logic on download); the full list is `datasets[].compiled_comparison.differences` in JSON.

`apu lint` / `apu xref` analyse the parsed program (本机内部笔记 §11，不入 Git): lint rules are
`warn` (likely defect: `pid-bool-pin-self-output`, `pid-param-linked` (a block output wired into a PID1 parameter pin KP..ML — the vendor compiler rejects it), `mux5-spare-channel`, `multi-writer` of a record point or FB variable,
`dangling-point`) or `info` (`ton-pt-cycles` — **TON's PT counts cycles, not seconds**: PT=20 at a
10×50 ms cycle is 10 s —, `move-passthrough`, `pid-ps-constant`, `pid-range-mismatch`). They never execute the logic, so quote findings as **[工程数据]**; for runtime behaviour
use `apu sim` (**[离线求值]**). `xref` only searches algorithm pins — pictures and history may still use
a point it reports as unused.

**操作员面板模型** → `snet apu faceplates`（只读，只描述写操作，什么都不发）：

```powershell
snet apu faceplates <PROJECT> --system-dir ...                    # 每个 PID1/MVDRV/DVDRV 块与电机/阀类功能块实例一行：关键引脚→记录点、厂商面板能否绑定、可用操作数
snet apu faceplates <PROJECT> --system-dir ... --kind pid         # 只看 PID（pid|mvdrv|dvdrv|motor|valve）
snet apu faceplates <PROJECT> --system-dir ... --target LOOP01     # 某个对象：全部引脚绑定 + 每个操作写哪个点、写什么、延时
```

依据对厂商面板行为与弹窗画面的样本对照（本机内部笔记，不入 Git）：**厂商面板只认 PID1 和 MVDRV**，
DVDRV/MotorA/ValveD 没有面板、靠弹窗赋值；面板的写都是“引脚所链记录点的实时值”，引脚接常量/块输出就写不了。
`SV` 前有 `MOVE` 时厂商 PID 面板绑不上（两个现场工程的 PID 全是这样），模型改写 `MOVE` 前面那个点并标 `经 MOVE#n`
（同时意味着自动/手动无扰切换会被 `MOVE` 覆盖，见 `apu sim` 的说明）。电机启停 = `SR1/SP1` 置 1、2 s 后置 0。
PID 面板手/自动到底写哪个点、0/1 含义仍待现场确认。

**离线求值（模拟程序逻辑）** → `snet apu sim`（只读）：

```powershell
snet apu sim <PROJECT> --pou CALC --system-dir <UWin\System> --set TAG1001_EN=1 --set TAG1001_K=2.6 --set LOOP01_F=10 `
  --at 30s:LOOP01_F=20 --seconds 60 --every 5s --watch TAG0110_SV --watch CALC:#1.out1 [--export out.csv]
```

按周期运行解析出的程序，输出被观察点/块引脚随时间的变化（`--watch TAG` | `POU:#N.outK` | `POU:#N.inK`；`inK` 是块**上次执行时读到的**
值）。**模拟**手册语义完整的块：`MULADD MUX5 ALGFX CMPR AND6 OR6 TON DELAY SUMX LTCH MOVE`、`条件功能`（ST 的 IF/ELSE 编译出来的块），以及 `DVDRV`（手动模式 `AM=0`）和功能块实例
（`MotorA`/`ValveD`/`TPr`/ST 子程序，带自己的变量；`--watch POU:#N.变量名` 看内部变量；**`--pou` 只写一个子程序名就单独仿真它**，见下文“子程序（ST）”）；`PID1`（行为按控制器侧实测对齐：PID + `DE` 死区 + `IS` 积分分离 + `MH/ML` 限幅 + 无扰切换与 `SV/MV` 写回，本机内部笔记 §14.8，不入 Git）；`DVDRV` 的行为按控制器侧实测对齐（含 `AM=1`、`STP`，本机内部笔记 §15.2，不入 Git）；**不模拟**列表之外的块——输出是未知，显示 `?` 并向下游传播，不会编数。`apu sim` 本身**没有被控对象**（PID 输出不会改 PV，要用 `--set/--at` 给 PV）；要闭环或写回归测试用 `snet apu test <PROJECT> spec.json`：JSON 里设点、定时改点、挂一阶对象（`gain/tau/delay`）、写 `expect` 检查，失败退出码 1，`--export` 导 CSV，格式见 docs §16。
切自动时 `SV` 只在切换那步被当成 `PV`，下一周期又读回引脚值，所以 `SV≠PV` 切入会出现阶跃（`apu sim` 会复现这一点）。**`SV` 引脚前有 `MOVE` 时，PID 写回的 `PV` 会被 `MOVE` 覆盖；`SV` 直接绑记录点则写回会改写该点，切自动才真正无扰。**`--fb-order`（功能块内部块序，默认 `file`）和 `--dot-unit`（DVDRV 的 DOT，默认 `seconds`）
已用厂商仿真验证，其它取值已排除、只供对照；DVDRV 的 ESD 释放后行为、成功与超时同一步的优先级仍未验证（docs §14.6 / §14.7）。
`TON` 的 PT 是**周期数**（PT=20、周期 500 ms = 10 s）。执行顺序取 `ArithID.def` 运行单元号（`--order index` 对照；**程序之间、程序内、功能块内部的顺序都已用厂商仿真验证**）；没人设的点按 0 读，
结尾会列出。`DELAY` 的 `Q1` 手册自相矛盾，按帮助页读（`current`，默认）——**已用厂商单周期仿真验证**（CALC 的 F滤前三个周期 0.476/0.929/1.361）；`--delay-q1 previous`（块库读法）已被排除，只供对照。
结论引用时标 **[离线求值]**，别当成控制器实测。细节见本机内部笔记 §14（不入 Git）。

### 打印程序画面 (read-only) → `snet apu render`

厂商这版算法管理器**没有打印命令**（`文件` 菜单只剩 6 项，13 个顶级菜单逐项读过，程序资源里
只剩 MFC 默认菜单/提示串和“算法块压在打印线上”这类排版校验）。要纸面/PDF 就用：

```powershell
# 一个程序一张矢量图（浏览器/Inkscape 打开即可打印，或“打印到 PDF”）
snet apu render <PROJECT> --system-dir "$env:SNET_UWIN_SYSTEM" `
  --pou PRG_CALC_2_6 --out PRG_CALC_2_6.svg

# 整个工程每个 POU 一张（--out 给目录）
snet apu render <PROJECT> --system-dir ... --out C:\DCS\render

# 一整张放不下：按 A3 分页、50 % 缩放，按 r行c列 拼贴
snet apu render <PROJECT> --system-dir ... --pou PRG001 --tile a3 --scale 0.5 --out C:\DCS\print

# 缩到一张 A3（小 POU 用）
snet apu render ... --pou PRG_FLOW --page a3 --out PRG_FLOW.svg
```

画的是 `DataNN/apu/CtrlPrjSrc.iec` 里的块（类型、引脚名、常量）、连线折点、注释框，记录点画成
`TAG.AV`（点表来自 `project inspect`，`--no-tags` 可关）。1 画布单位 = 2 px，`--scale` 调物理尺寸。
`--tile` 会把切线挪进块/注释框之间的空档，不会把块切成两半。**正好切成两张 A4 横向**：让画布宽度
占满一张 A4（宽 561 单位）——`--tile a4 --scale 0.47`（画布 1184 宽时）→ `-r1c1`/`-r2c1` 两张上下拼。
**不画**实例名 `S0_11_x`（只在 `eng00002.prj.ext` 调试符号区，未解析）、分页虚线/网格线、仿真值。
只读，不写工程。几何常量、引脚名来源与限制见本机内部笔记 §9（不入 Git）。

### 画面预览 (read-only) → `snet pic render`

```powershell
snet pic render <PROJECT>\Data63\pic\画面A.pic A.svg          # 直接读加密 .pic，同目录 .dtx / Gallery 自动带上
snet pic render out.txt A.svg --dtx 画面A.dtx --gallery <PROJECT>\Data63\pic\Gallery   # 也吃 project-file-decode 的明文
snet pic render <PIC> A.svg --output json                     # 附带对象/链接/事件/控件统计
snet pic render <PIC> A-en.svg --point CN_En.AV=1             # 按假定点值查 <r_st> 映射表：画英文界面
```

按解析出的图元和 `.dtx` 控件记录重画成 SVG（浏览器打开；鼠标悬停能看到该图元的点链接/动作）。
是**近似图**：实时值画成 `88.8`，系统窗口控件（报警窗/工具条，类型 201）是虚线占位，厂商 3D 边框不还原；
没有 `.dtx` 时按钮/数值框画成洋红虚线框。只读，不写工程。改画面前后各出一张对比用。
中英双语标签是文本属性链到语言点（CS01(_Next) 是 `CN_En.AV`，0 中文 / 1 英文）再查值→字符串表，
默认画存盘时的中文；`--point 点名=值`（可重复）按给定值查表，核对英文是否放得下就用它。
SVG 不裁字，运行态会按文本框宽度截断，所以字比框宽的地方 SVG 上看是溢出、现场看是缺字。


### 跨工程画面分析（只读）

先用 `snet version --json` 核对命令能力。只在当前工程内统计，不套用别的工程的颜色、位号或设备含义。以下示例的画面键、实例 ID 要换成查询结果；导出文件必须是不存在的新文件，保存在本地工程目录外。

```powershell
snet project profile CS01 --output json
snet pic conventions CS01 --picture Data63/P_MAIN --output json
$list = snet pic patterns CS01 --examples 3 --output json | ConvertFrom-Json
if ($list.patterns.Count -gt 0) {
    $template = $list.patterns[0].pattern
    snet pic bindings CS01 --pattern $template --output json
}
snet pic atlas CS01 --limit 24 --out atlas.svg --output json
snet pic similar CS01 --picture Data63/P_MAIN --object 231 --output json
snet pic devices CS01 --picture Data63/P_MAIN --output json
snet pic layout CS01 --picture Data63/P_MAIN --objects "231,241,251" --mode center-x --output json
snet pic diff CS01 CS02 --picture Data63/P_MAIN --out changes.html --output json
```

1. `profile` 按画面站目录列出常见尺寸、字体、颜色、线型、组合与交互频次，`tag_candidates` 是整个工程点名的统计，不是点用途。缺点表时仍能分析画面。查看 `coverage.warnings`（跳过的画面、缺失点表等）和 `objects_with_warnings`。指定单图失败时不会回退到其他图。
2. `conventions` 按画面区分静态颜色、动态颜色表和事件。查看 `truncated`、`entries_truncated`；脚本链接不展开脚本正文。相同状态的颜色可能相反，表中的数值不能直接当作运行或故障。通过 `pic scene` 查完整链接。
3. `patterns` 和 `atlas` 默认最少出现两次，`--min-count 1` 包含单例，`--picture` 仅看一张。按图元类型、相对层级、绘制顺序和归一化几何匹配；允许平移、等比缩放、镜像、90° 倍数旋转，忽略颜色、文字、ID 和绑定。不等同于模糊视觉识别，也不自动合并未编组图元。超出 2048 个对象或 8192 个顶点的单个候选、未知或无有效几何的对象不参与归类。默认只看外层组合和独立图形，`--include-parts` 也查内部零件。`atlas` 默认最多 48 类，每类仅画首个样本，不加载外部图库图片。查看 `omitted_patterns` 和样本 `omitted`。
4. `similar` 按源画面唯一 ID 查全工程同形对象，含内部零件，`--same-picture` 限本画面。`bindings` 要与来源命令使用相同范围和 `--include-parts`；按相对路径对比链接、控件和事件。看 `slots[].value_groups`、`missing` 和 `instances`，不要以多数为正确值。模板编号不作为跨工程设备标识。
5. `devices` 从链接、数值控件、交互中找候选，组合和内部图元可能同时出现，数量不是设备台数。用 `pic context`、`trace` 核对位号、弹窗和反馈，不能以同形为由批量改接。
6. `layout` 按显式且不重叠的对象子树生成 `spec.ops` 建议。`left/center-x/right/top/center-y/bottom` 对齐第一个 ID；`distribute-x/distribute-y` 对至少三个对象按坐标排序，固定两端，均分边缘空隙。空操作表示不需移动。不检查邻近碰撞、动态可见性，不重接管线。只有用户明确要求并确认目标后才进入副本编辑流程，核对 `data` 目录与最新实例 ID。
7. `diff` 比较基线和副本的同一画面键，查看 `counts` 和 `changes`，可选 `--out` 生成并排 HTML。缺失/重复 ID 标歧义，不按名称猜配。静态预览不验证现场运行、外部图库内容或厂商存盘兼容性。仍需 `project verify` 和人工复核。

### 离线工艺关系与预览

先用 `pic scene`、`pic context` 找到确定的 **画面键和唯一实例 ID**，不能把树路径或模板编号作为 ID。以下命令不写工程；所有 `--out` 均需在工程目录外使用不存在的新文件。JSON、DOT、HTML 和人工备注可能含本工程信息，不能入库或跨工程套用。

```powershell
snet pic topology CS01 --picture Data63/P_MAIN --tolerance 3 --output json
snet pic clusters CS01 --picture Data63/P_MAIN --radius 48 --output json
snet process graph CS01 --picture Data63/P_MAIN --object 231 --depth 2 --out focus.dot --output json
snet process graph CS01 --no-candidates --output json
```

- `topology` 默认只找线型 10 的直线和折线，普通线绘图的工程加 `--include-plain`，可能带入装饰线。容差单位为原画布像素，默认 3。先看 `warnings`、`truncated`，再看 `connections[].evidence` 的端点、投影与包围盒距离。交叉及共线重叠见 `crossings`，不能由此确认连通；三角形只是线索，`direction:unknown`。同一对折线可能在不同位置既接近又交叉。
- `clusters` 找未编组图元的动态链接、点击或控件锚点。默认半径 48，按包围盒边缘距离计算；不跨已有组合或图库，不传递扩张。核对 `member_paths` 和 `evidence`，竞争归属看 `ambiguous`。不把候选当成设备台数、真实编组或编辑选区。
- `process graph` 不给焦点时返回全部，给焦点时按无向邻接取 0–12 跳（默认 2），原边方向不变。检查 `coverage.indexed` 和 `warnings`；无工程索引时只能看图元、编组、画面跳转等画面证据。点名和属性按直接引用解析，脚本和复杂表达式不展开。区分 `contains`、`display_reference`、`control_target`、`opens_picture`、`panel_pin`、`panel_operation`、`apu_read`、`apu_write`；同名点或弹窗看 `ambiguous`。`resolved` 表示引用可解析，不能证明工艺流向。可用 `--system-dir` 指定本机系统目录。几何边 `pipe_contact`、`cluster_member` 始终是候选，`--no-candidates` 只排除这两类边；图形参数与前两条命令一致。

**离线状态与复用**：把以下两段 JSON 分别存为本地 UTF-8 的 `cases.json`、`params.json`，点名替换为实际单点链接的完整表达式。第二段的 `values` 可先留空，看完模板后按 `slots[].name` 逐项填字符串，不修改模板原文。

```json
{"scenarios":[{"name":"A","points":{"M.AV":0}},{"name":"B","points":{"M.AV":1}},{"name":"缺值","points":{}}]}
```

```json
{"dx":120,"dy":0,"values":{}}
```

```powershell
snet pic preview CS01 --picture Data63/P_MAIN --scenarios cases.json --out cases.html --output json
snet pic template extract CS01 --picture Data63/P_MAIN --object 231 --out reference.json --output json
snet pic template plan CS01 --template reference.json --params params.json --output json
```

- 每个场景从源图独立计算，最多 32 个场景、每场景 256 个有限数值。检查 `applied`、`unknown`、`limitations` 和 `placeholders`。未提供点值、不匹配的映射表、脚本、复杂表达式等保留设计属性，不代表正常或零。预览不执行事件，不加载外部图库，也不是现场采样或厂商运行效果。
- 模板按工程根、配置及整张画面版本复核，画面变化后重新提取。按 `replacements` 与 `unresolved` 复查保留的共用位号、弹窗、确认、赋值目标、脚本及 DTX；特殊控件不能跨图克隆。`preview_only:true`，没有可直接执行的 `ops`，不猜复制后的 ID。需要真正改图时另走明确授权的副本流程。

**人工确认**：只在用户确认后，将记录手工加入 `process knowledge init` 创建的外部 JSON 的 `confirmations` 数组，不篡改项目或画面指纹。可选 `source` 记依据，`confirmed_at` 用实际带时区的 RFC 3339 时间。支持有向 `feeds`、`standby_of`，无向 `connected`，以及只用 `from` 和 `note` 的 `device_type`。单条结构示例：

```json
{"from":{"picture":"Data63/P_MAIN","object":231},"relation":"feeds","to":{"picture":"Data63/P_MAIN","object":241},"note":"人工确认的去向","source":"人工复核"}
```

```powershell
snet process knowledge init CS01 --out knowledge.json --output json
# 在外部文件填写已核实的记录，再执行以下两步
snet process knowledge check CS01 --knowledge knowledge.json --output json
snet process graph CS01 --knowledge knowledge.json --no-candidates --output json
```

只接收可信的本地文件。指纹仅用于版本复核，不认证填写人。移动、复制工程或配置变化后重建文件、重新确认；单图变化影响引用该图的记录。检查 `project`、`valid`、`rejected`，冲突双方均不采纳；有拒绝、项目不匹配或画面扫描不完整时 `check` 返回非零。图中只纳入有效的 `user_confirmed`，查看 `knowledge_rejected`、`knowledge_project`，不会自动把几何推测升级为人工确认。

### 区域框选与上下文（只读）

先检查 `version --json` 是否列出 `pic.scene`、`pic.hit`、`pic.select`、`pic.annotate`、`pic.context`。用 `pic find` 的画面键，例如 `Data63/P_MAIN`。位置以画布左上为原点；截图有缩放、滚动或边框时先换算。矩形格式是 `x,y,宽,高`，不是两个角点。

```powershell
snet pic scene CS01 --picture Data63/P_MAIN --region "300,400,600,350" --output json
snet pic annotate CS01 --picture Data63/P_MAIN --labels event --out events.svg --output json
snet pic hit CS01 --picture Data63/P_MAIN --at "470,602" --tolerance 3 --output json
snet pic select CS01 --picture Data63/P_MAIN --rect "300,400,600,350" --mode contained --output json
snet pic context CS01 --picture Data63/P_MAIN --object 231 --radius 60 --output json
snet pic context CS01 --picture Data63/P_MAIN --tag LV01 --station 0 --output json
```

- `scene` 不带区域返回整图，`summary` 始终对应整图。`objects` 按绘制顺序排列，`path` 是本次快照内的树路径，不是编辑 ID。检查 `bounds`、`vertices`、`links`、`events`、`widget_tag` 和 `warnings`。`annotate --labels object|group|link|event` 只新建 SVG；`--region` 仅筛选标注，不裁剪。无 ID 的图元以路径标注。
- `hit` 最上层优先。`select --mode contained|intersects|center` 分别按完整包含、相交、边界框中心筛选；`scene --region` 按相交筛选。直线、折线和三角形、多边形使用顶点，其余支持类型按边界框近似，不能据此断定运行时可见或可点击。
- `context` 三选一：`--at "470,602"` 取最上层且列出 `hit_paths`，`--object` 用唯一数字 ID，`--tag` 使用工程索引的位号及辅助点。`objects` 是焦点及其子树，`ancestors` 是上级，`nearby` 只按像素范围寻找；`evidence` 列出焦点子树中的引用和候选点、面板。缺少工程索引时坐标和 ID 查询仍可返回几何信息，`evidence.available=false` 不等于没有绑定。站号过滤不能证明重名位号的实际归属；管线相交也不能证明连通或流向。

### 画面对象级改动（未核对）→ `snet pic edit`

布局示例（仅用户明确要求并核对源画面后，在实验副本使用）。编辑时 `picture` 改填画面名、`--data` 指定对应站目录。先 `snet pic edit CS01 --data Data63 --spec layout.json` 预览，不带 `--to`。

```json
{"ops":[
  {"op":"move_object","picture":"P_MAIN","object":231,"dx":10,"dy":0},
  {"op":"move_objects","picture":"P_MAIN","objects":[241,251],"dx":0,"dy":15},
  {"op":"restyle","picture":"P_MAIN","object":241,"style":{"line_color":255,"line_width":2}},
  {"op":"add_shape","picture":"P_MAIN","shape":{"kind":"text","x":10,"y":20,"width":100,"height":25,"text":"供水泵"}}
]}
```

移动和改样式只接受唯一数字实例 ID。移动包含子树，不能同时选中祖先和后代；框选只产生候选，不自动移动邻接管线或改绑定。`add_shape` 的可选 `parent` 默认画布；`rect`、`ellipse` 用 `x/y/width/height` 和可选 `fill/line_color`；`text` 另给 `text`、可选 `font/size_pt/color/align`；`line` 用 `x1/y1/x2/y2`、可选 `width/color`。`restyle.style` 支持 `fill/line_color/line_width/line_style/text_color/font_name/font_size/bold/align/visible`，颜色为 COLORREF。静态样式可能被动态链接覆盖。复查前后图、链接、事件、控件及副本差异。

```powershell
# 1) 克隆一个对象（子对象、链接和事件随对象复制；104 控件仅支持同画面复制）
snet pic edit <P> --spec clone.json --to <P>_pic
# clone.json:
# {"ops":[{"op":"clone_object","picture":"画面A","from_picture":"画面B","from_id":101,
#          "dx":193,"dy":190,"width":60,"height":24}]}
#   -> 结果行 "cloned 101 as 201" 给出新 id（子对象是紧邻的后续 id）

# 2) 改链接 / 改属性 / 清链接
# {"op":"set_link","picture":"画面A","object":202,"prop":10256,"expression":"TAG_LV.AV"}
# {"op":"set_value","picture":"画面A","object":203,"prop":100,"value":"投"}
# {"op":"clear_link","picture":"画面A","object":202,"prop":10257}
# {"op":"clear_events","picture":"画面A","object":202}

# 3) 改按钮点击动作（方法/目标/预设值）
# {"op":"set_event_target","picture":"画面A","object":201,"event":"left_down",
#  "target":"TAG_RUN.AV","value":1}      # method 默认 preset，可 add/sub/mul/div/and/or/xor/not
```

- `object` 写 **7:192 id** 或 **7:191 屏显名称**；`picture` 是画面名（不带 .pic）。
- `clone_object` 只改 id/父 id/屏显名称，**新链接和新动作不会自己生成**，克隆完再用 `set_link`/`set_event_target` 改。
- `set_event_target` 作用于所选对象、事件中的所有赋值动作。方法默认 `preset`，保留原方法时显式指定。修改数值时只改第二个参数的值，保留确认标志、原参数类型和尾部字段。`not` 不传 value。对话框、参数类型不兼容或记录不完整时整次修改失败。
- 跨画面克隆 **104 特殊控件**（带 `.dtx`）不支持；请由用户在画面编辑器处理。
- 全部 **未与厂商画面编辑器的另存核对**：改完在 UWin Maker 里打开该画面确认，再重启画面运行系统。

**画面属性 / 画面工程** → `snet pic props` / `snet pic project`（只读）：

```powershell
snet pic props   <PIC> --system-dir "$env:SNET_UWIN_SYSTEM"            # 图元类型、每个属性号的厂商名/组/取值/render 画不画；.glr 图库也行
snet pic props   <PIC> --system-dir ... --object TAG0101       # 单个对象（7:191 名称子串或 7:192 id）的全部属性 + 事件/动作逐条
snet pic project <PROJECT> [--gallery]                         # 启动画面、画面组（主画面/弹窗、尺寸、id）、.wtx、运行设置、图库
snet pic expr ".AM==1" --instance P1001 --set P1001.AM=1       # 检查/求值画面表达式（只读，赋值只报告不写）
snet pic expr "IF A>1 THEN B ELSE C END IF" --script           # 脚本类链接（多行 IF）用 --script
```

属性名来自安装目录 `Language/0/14.ini`（编辑器属性页同一张表），不给 `--system-dir` 只有号。
`<P>` 头第 1 个数 = 属性组、第 2 个 = 值类型。
**按钮动作已解码**（`snet_protocol::picture_runtime`，按报文与画面文件对照）：总览末尾一张“event / action (decoded) / delay”表，
`--object` 逐条列出，例如 `赋值 X_CLR.AV ← 开关量对话框(清零=1 / 退出=0)，二次确认` 然后 `1000 ms` 后 `预设值 0`。
事件 `LeftDown`=左键按下、`LeftClick`=左键点击（弹起）；**延时单位 50 ms、上限 100（5 s）**，每个动作执行前先等、
第一个被执行的动作的延时不起作用；电机弹窗的启停脉冲是 `SR1/SP1` 置 1、40（=2 s）后置 0。
开关量对话框哪个按钮写 1 是按字段顺序推断的（现场核对）。表达式文法、点属性（`AV QS AS TG FC UN CM HS LS HH HI LO LL DT DB`；
`.AM/.ALARM` 是模板引脚不是点属性）见本机内部笔记（不入 Git）；画面里的链接多数是**脚本类型**，
个别多行 `IF…THEN…ELSE…END IF` 要 `--script`。
用操作记录中启动后打开的第一张画面辅助核对启动配置。缺少记录时不要猜测。

### 报警配置 (read-only) → `snet project alarms`

```powershell
snet project alarms <PROJECT>                       # DataNN/rdb/alarm.db：哪些点有报警、等级、开关量类型 / 模拟量限值与死区
snet project alarms <PROJECT> --output json         # 带原始记录（掩码、等级字、六个限值）
```

`alarm.db` 有记录就是该点报警使能；开关量看 `数开/数关/数变`，模拟量看 HH/H/L/LL/变差（只列使能的）和死区；
等级 一般/较重/严重/紧急。**确认/复位/切除/停用/隐藏都不下发控制器**，只在操作站之间同步（按样本文件与报文对照，
本机内部笔记，不入 Git）。报警状态字位：`0x01 变差 / 0x02 LL / 0x04 L / 0x08 H / 0x10 HH / 0x20 数开 / 0x40 数关`；
QS 质量字的位语义仍未确认。

### 历史曲线 / 事后追查 (read-only) → `snet history`

```powershell
snet history info  <PROJECT>                                        # 日文件起止时间、记录组/周期（his/hdb.cfg）、哪些点记历史
snet history query <PROJECT> --point TAG0601 --from "2026-11-11 08:00" --to "2026-11-11 09:00"
snet history query <PROJECT> --point TAG0601 --point TAG0101 --from 2026-11-11 --step 60 --export ti.csv
snet history query <PROJECT> --point FI0101 --step 3600 --mode avg   # 每小时平均（avg|max|min|prespan|nextspan，要 --step）
snet history query <PROJECT> --point TAG0601 --step 1 --fill hold     # 旧行为：空洞也保持上一个值
snet history query <PROJECT> --export all.csv                       # 全部记录点、全部时间（CS01 两天约 26 万行，<1 s）
```

读操作站的 `DataNN/hdata/<n>/<m>.hdb`（一天一个文件）和 `DataNN/his/hdb.cfg`，不用开厂商
客户端。时间按本机时区显示（`--from/--to` 也按本机时区解释，或给 RFC 3339）。不加 `--step` 输出的是
**存盘的变化点**（值变了才记一条，外加每 200 秒块的首尾）。加 `--step N` 按厂商历史读端的网格查询
（按样本文件与报文对照）：保持上一个值（线性压缩的块线性插值），**块间空洞超过一个采样周期就不出行**
（服务停、站离线那段是空的，不再填平）；要旧的“全程保持”用 `--fill hold`。`--mode` 按 `[t, t+step)` 区间出统计：
`avg`（逐槽平均，f32 累加）、`max`/`min`（行时间 = 该样本时间）、`prespan`（首−尾）、`nextspan`（尾−首）。
`qs` 列是原始质量字（和组播 QS 同一个字：`0x04/0x44/0x204` 常见），位语义未确认，不要替用户解释成“好/坏”；
**`0xFFFF` 是历史服务在控制器未运行或工程 ID 不符时强制写的**。`history info` 另列保留天数、质量戳跟随点数、
死区（精度≠0，线性压缩）点数。正在写的当天文件可以直接读（末块不完整会给 warning）。`UW00` 布局之外，
老的 `UWin` 布局与老的稠密 `hdb.cfg` 也能读（只有合成样本验证过）。格式见本机内部笔记（不入 Git）。

### 操作记录 / 系统事件 (read-only) → `snet events`

```powershell
snet events info  <PROJECT>                                         # OP_*.dat / SY_*.dat 条数、起止时间、重复条与未对时条数
snet events query <PROJECT> --system-dir "$env:SNET_UWIN_SYSTEM"   # 全部事件按时间排（文本默认显示最后 200 条）
snet events query <PROJECT> --kind op --grep 实时值 --from "2026-11-12 08:00" --system-dir ...    # 谁在什么时候改了哪个点
snet events query <PROJECT> --kind sys --system-dir ...              # 控制器上报的系统事件（工程重载、时钟同步报警/恢复 …）
snet events query <PROJECT> --export events.csv                     # 导出全部（CSV/JSON 按扩展名）
```

读工程根目录下 `Event/0/OP_<n>.dat`（操作站写的操作记录：登录、开画面、**记录点实时值设定**带位号和新值）
和 `Event/7/SY_<n>.dat`（控制器上报的系统事件），UWin 运行中也能直接读。`--system-dir` 给安装目录的
`System`（读 `InfoEvent_0.ini`、`InfoEventEx_0.ini`、`../Language/0/7.ini` 取名字），不给就只显示代码。
`node` 是 SNet 地址后两段（`3.239` 操作站、`0.4/0.5` 主/备控制器）。系统事件时间是**控制器时钟**：
标 `(uptime)` 的值按上电秒数解释，不能直接当作日历时间。控制器重连会把
事件再发一遍，逐字节相同的重复条只保留一份（stderr 有提示）。`CtlSys.st` 不解析。格式见本机内部笔记（不入 Git）。

## Reading FBD output (important, learned the hard way)

- **Pin `reference` for `record_point` = `base.db.packed_index`.** Join against
  `snet project inspect --output json` (`points[].packed_index`) to get the tag name.
  Values `>= 0x01000000` are raw InfoIDs (class 5 algorithm vars, class 1 group 0x40
  system vars) that base.db usually does not contain — report them as such.
- **Link `target_pin` is 0-based**: `target_pin=1` = the **second** drawn pin (e.g.
  PID1 `SV`), `target_pin=2` = third (`PV`). A pin record may still say
  `unconnected` while a link wires it — links win.
- **Block label** `S0_A_<hex>` in the UWin editor = `0x<hex>` block index in JSON.
- Block pin tables (PID1, MUX5, MULADD, ALGFX, DVDRV, MotorA, ValveD, TPr) and the
  `DS` status-code list are in `references/pin-tables.md` — read it before explaining a
  program, and cite it as **[帮助页]** (facts from the shipped help files, paraphrased — never
  paste the help text itself) rather than guessing.
- **Local variables** (`kind=local_variable`): the pin's `kind_code` names the variable area and the
  `reference` indexes into it — `4` = `VAR_INPUT` (**1-based**), `5` = `VAR_OUTPUT` (**0-based**), `6` = `VAR_TEMP`
  (**0-based**). Checked on MotorA/ValveD/TPr: `DVDRV`'s `QOC QOP QCL DS` write `DVDO SRDO SPDO DS`, `DVDRV`'s `OP1/CL1`
  read `OP_TEMP/CL_TEMP` (built by the `OR6` blocks from the SR/SP pulses). The script and `apu render/lint` resolve it
  (`ApuPou::local_variable`). *Before 2026-11-13 this file said outputs are 1-based with 0 = unconnected; that was wrong
  and made `DVDO`/`SRDO` look double-driven.*
- `scripts/fbd-dump.mjs` prints one POU as readable wiring with tag names resolved
  (needs `node`; read-only, it only runs `snet project inspect` / `apu inspect` twice):

  ```powershell
  node scripts/fbd-dump.mjs <PROJECT> PRG001
  node scripts/fbd-dump.mjs <PROJECT> PRG002 --links   # 附连线表（链接压过 pin 的 unconnected）
  node scripts/fbd-dump.mjs <PROJECT> MotorA --json        # 解析后的结构化输出
  node scripts/fbd-dump.mjs <PROJECT> MotorA --system-dir <DIR>
  ```

  Binary resolution order is `SNET_BIN` → `snet` on PATH → the usual install paths;
  set `SNET_BIN` when the PATH binary is stale or you are testing a `target/debug`
  build:

  ```powershell
  $env:SNET_BIN = "%USERPROFILE%\workspace\SnetEditor\target\debug\snet.exe"
  ```

## Answering style for DCS questions

- Separate **[工程数据]** (what `CtrlPrjSrc.iec`/`base.db` literally contain),
  **[帮助页]** (interface facts from the shipped help files, 转述，不摘录原文), and
  **[推断]** (process meaning). Say which is which.
- Map tags to I/O: `module_address`/`channel` in base.db + the I/O design (`snet project hardware --channels`)
  give "站0 模件7 CH12 = 4~20 mA AI". A live current reading from
  `snet check-channel` is much stronger evidence than the project alone.
- Flag project **inconsistencies** instead of smoothing them over (e.g. a PID whose
  `AM` pin is wired to the loop output `TAG0301` instead of `TAG0301_AM`; `_PS` points
  that exist but are not wired; `MH=50` output caps). Say "现场确认" where the process
  direction (正/反作用) cannot be decided from the project.
- Deeper protocol background: `%USERPROFILE%\workspace\SnetEditor\docs\` —
  `snet-power-on-validation.md`, `snet-doctor.md`; some further local-only notes are
  not in Git (本机内部笔记，不入 Git).

## Cheap sanity checks before blaming the software

```powershell
netstat -ano | findstr 46286           # who holds the multicast port
ipconfig | findstr /i "IPv4"           # is the DCS NIC address still there
ping 198.51.100.4                        # "无法访问目标主机" = no L2 path at all
snet doctor --interface-address 192.0.2.239 --seconds 3
```

If `snet web` is already running, `doctor` will report `端口被占用` and still show the
NIC counters — that combination ("port busy + RX rising") usually means the data path
is fine and the question is a UI/filter one.

**报警或事件时间落在 1970 年**时，分别检查控制器时间、操作站时间和采集时间。
先确认时间单位、时区和 `(uptime)` 标记。画面上的本机时钟正常不能证明控制器已经对时。

## Maintenance (keep this file in step with the code)

The **canonical** copy of this skill lives in the repo: `<repo>\.agents\skills\snet\`.
`%USERPROFILE%\.agents\skills\snet` and `%USERPROFILE%\.claude\skills\snet` are directory junctions to it, so
edit the repo copy once and every location stays in sync (no drift, nothing to copy around). If the repo folder
moves, recreate both junctions (`cmd /c rmdir <link>` then `cmd /c mklink /J <link> <repo>\.agents\skills\snet`).

Whenever the CLI surface changes, update this file **in the same commit**:

- add/rename/remove subcommands or flags (`crates/snet-cli/src/args.rs`)
- config keys or defaults (`crates/snet-collect/src/config.rs`, `crates/snet-web/src/config.rs`)
- ports / database / path conventions, or a new troubleshooting write-up under `docs/`

Sections most likely to rot: “Task → command”, the pin tables in
`references/pin-tables.md`, the machine facts in `references/field-local.md` (NIC
address, controller IPs, project paths), and `scripts/fbd-dump.mjs` when the JSON shape
of `inspect` changes. Verify with `snet <cmd> --help` before trusting a command line in
this file.
