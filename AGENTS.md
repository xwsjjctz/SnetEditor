# 给 agent 的说明（snet 仓库）

UWin DCS 的工具链：组播接收（`225.10.10.0/.1`、`225.10.11.0/.1`，UDP 46286）、
RDB / 物理 I/O 解码、SQLite 快照与历史、只读看板、离线工程解析（点表 / APU / FBD），
以及**写方向**（网页写值台、独立写值服务、工程离线改写）。现场背景与协议事实以 `docs/` 为准；另有本机内部笔记不入 Git，
clone 下来的副本里没有。

## 读和写都在仓库里 —— 默认只读，写是正式功能

默认路径只读：接收只收不发，看板只读，工程解析不写盘。

写方向已经实现，属于正式能力，不是禁止项：

| 写能力 | 入口 | 碰什么 |
|---|---|---|
| 网页写值台 | `snet web --enable-write` + `--controller/--project-id/--src-ip/--allow` + `SNET_WRITE_TOKEN` | 经 SF 会话（UDP 46601）写控制器点值 |
| 独立写值服务 | `snet-write` 二进制（`crates/snet-web-write`） | 同上 |
| 工程离线改写 | `snet project import / remap / set-range / edit-points / set-project-id / set-snet-address` | 写 `Data01/`、`Cfg/`，重算 CRC32 与 `.hash` |
| 算法离线改写 | `snet apu add-program / program-group / add-blocks`（新建程序、程序组、加块/连线/注释） | 写 `Data01/apu/CtrlPrjSrc.iec`、`ArithID.def` 与 `.hash`；之后须在编辑器里编译 |
| 库级创建 / 删除 / 编辑（**未与厂商存盘核对**，只用于实验副本） | `snet project station / new / hardware-edit`、`snet history config-edit`、`snet apu structure`、`snet pic edit`，以及 `edit-points` 的 `delete_*` / `point_attributes`、`apu edit` 的 `set_cycle` 等 | 站点 / 新工程骨架 / `DesignIO.cfg` / `his/hdb.cfg` / `CtrlPrjSrc.iec` / `pic/`；同样默认预览、`--to` 写新目录，输出带 `verified_against_vendor: false` |
| 写值脚手架 | `cargo build --examples --features sf-write` → `snet_ao_write_example` | 构造并发 SNet 写报文 |

做写操作时按这个来（不是禁止，是"先说清楚再做"）：

- 只在用户明确要求时执行；动手前说清目标站号/控制器、点、值范围、工程 ID、失败了怎么回滚。
- 写工程前先备份（或在副本上做），并说明会重算哪些校验文件（`*.hash`、`rdb/*_c.db` 的 CRC32）。
- 不要把写操作顺手塞进"排查/看看"的流程；给现场的操作单里默认不出现写命令。
- 写值台/服务缺 token 或显式目标会自动退回纯只读，别绕过这个约束。

## 现场约束（这部分是硬性的）

- 程序不再读取任何 TOML 配置文件（`example.toml` 已删）；接收参数全部走命令行
  （`--project` / `--interface-address` / `--connector` / `--allowed-sender`）。
  填 `--interface-address` 前先 `ipconfig` 核对（错了就是 `10049`）；不要把现场网卡地址、
  控制器 IP 或工程目录写进入库文件/示例。
- `snet web` 独占 `0.0.0.0:46286`，`doctor` / `scan` / 第二个 `web` 会 `10048`。结束别人的
  进程前先问。
- 真实现场抓包（`tests/fixtures/` 下的 `.bin` / `.snetcap` 和 JSON 夹具）只存本机、不入 Git；
  入库测试用 `snet_protocol::synthetic` 的合成数据，不要把现场报文、IP、工程名写进入库文件。

## 文档与净室边界（硬性）

本仓库按 `NOTICE.md` 的净室贡献规则开发。提交时遵守以下要求。

- **不出现厂商的中文名牌**：指着互操作对象时只写 `UWin` / `UWinTech` / `SNet` 这类拉丁
  产品名，不写汉化的厂商名。产品名只用来指明“与哪套系统互操作”。
- **不搬手册原文**：不把厂商帮助文档（`Help\*.chm`）的句子、段落、整张表抄进入库文件；
  只写**转述**，需要指路时给“哪个 CHM 哪一节”。能自己实测的就写实测结果。
- **不写结论的获取手法和符号**：注释与文档里不点名反编译工具、不描述“怎么拆出来的”，
  也不写厂商二进制或固件里的函数名、类方法名、函数地址。只有存在对应证据时才写
  “按样本文件与报文对照”或“据样本推断”。来源未确认的项目明确标记待核实，
  保留内部依据，按 [实现来源与验证边界](docs/implementation-evidence.md) 补充验证范围。
- **不写现场样本名**：示例工程目录统一用 `CS01` / `CS02`，不写真实工程名。
- **不把厂商材料入库**：源码、二进制、安装包、固件、工程文件、现场报文一律不入库
  （本机样本目录、本机工具目录、本机内部笔记、现场工程目录与 `tests/fixtures/**/*.bin|*.snetcap`
  均由 `.gitignore` 排除）。
- 实验数据、现场复盘、阶段盘点和原始对照表放在 `docs/internal/`。公开文档只写可复用的说明、合成示例和验证边界。
- **收到外部 patch 时**：拒收带厂商源码 / 手册原文 / 固件 / 安装包的，也不提供把仓库内容
  与厂商材料合并的脚本。
- `tests/hygiene.rs` 只自动检查部分风险（厂商中文名牌、点名获取手法的说法、反编译函数符号、
  部分厂商模块名等）。这是提交门槛，不能取代人工来源审查。

## 提交前

不固定 rustc 版本，本机用 `stable` 即可。CI（`.github/workflows/ci.yml`）跟 `stable` 走，门槛只有
测试能过（外加 `cargo doc` 能生成）；`fmt` / `clippy` 不在 CI 里检查。

```powershell
cargo test --workspace
```

依赖本地抓包（`tests/fixtures/**/*.bin`、`*.snetcap`，不入 Git）的测试在缺文件时打印
`skipping ...` 后直接通过，所以 CI 绿不代表它们跑过。在放着这些抓包的机器上，提交前再跑一遍
"缺 fixture 即失败"：

```powershell
$env:SNET_REQUIRE_FIXTURES = "1"; cargo test --workspace; Remove-Item Env:SNET_REQUIRE_FIXTURES
```

`cargo fmt --all`、`cargo clippy --workspace --all-targets --all-features` 本机可以照常用来整理代码，
但不是硬性要求。rustfmt / clippy 的结论随 `stable` 版本变：升级后 `cargo fmt --all` 若重排了没动过的
文件，把这批纯格式改动单独提交，别混进功能提交。

## 改了 CLI 就同步技能（硬性要求）

`.agents/skills/snet/` 是给 agent 用的使用说明（`SKILL.md` + `references/pin-tables.md` +
`scripts/fbd-dump.mjs`）；`~/.agents/skills/snet` 是指向本目录的 junction，全机只有一份。

动到以下任何一处，**必须在同一次提交里**更新 `.agents/skills/snet/SKILL.md`：

- 子命令 / 参数 / 输出格式（`crates/snet-cli/src/args.rs`、`crates/snet-cli/src/command/`（`mod.rs` 总分发 + `web.rs` / `project.rs` / `apu.rs`））
- 配置键与默认值（`crates/snet-collect/src/config.rs`、`crates/snet-web/src/config.rs`）
- 端口、数据库、路径约定（`46286`、`46601`、`~/.snet/*.db`、`8898/8901`）
- `docs/` 下新增的排查 / 验收流程，或块语义（`references/pin-tables.md`）

注意：`SKILL.md` 里**控制器/网络写方向**仍不写进技能（写值台、`snet-write`、`sf-write` 都是用户明确要求才用）。
**工程离线副本编辑 + 备份/换名流程**已经在技能里（「改工程怎么落地：备份 → 副本 → 换回原名」），
那条"不要用写路径"是技能范围的自我约束，不是仓库限制；改到写方向能力或副本流程时，记得把技能里的边界说明一起更新。

自检：`snet <cmd> --help` 能跑通，命令速查表里的例子都能照抄执行。
