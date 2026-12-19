# 算法回归基线、回放与隔离

自动基线只冻结原工程在离线仿真中的行为，用于发现非预期变化；它不定义联锁、工艺约束、闭环模型或安全验收，也不操作控制器。块语义先读[引脚表](pin-tables.md)，副本流程见[副本编辑](editing.md)，
逐项验收见[验证](validation.md)和[副本对照清单](../../../../docs/offline-save-validation.md)。基线内容含工程信息，保存在本机工程外，不入 Git。

## 建立可信基线（原工程只读）

```powershell
$snet = & "$HOME/.agents/skills/snet/scripts/resolve-snet.ps1" -RequireCapabilities @('apu.generate-tests','apu.test','project.verify')
# 以下示例假设 C:\baseline 已存在，已配置 SNET_UWIN_SYSTEM；无块库时省略对应参数。
& $snet apu generate-tests CS01 --output json
& $snet apu generate-tests CS01 --data-directory Data01 --pou CALC --system-dir $env:SNET_UWIN_SYSTEM --max-cases 32 --output json
# 审核预览、确认需要保存后，保持同一站、程序、系统目录和用例预算
& $snet apu generate-tests CS01 --data-directory Data01 --pou CALC --system-dir $env:SNET_UWIN_SYSTEM --max-cases 32 --out C:\baseline\CS01-a --output json
```

- 默认只预览；只有 `--out <NEW_TEST_DIR>` 才写盘。目标目录必须尚不存在、父目录存在且位于原工程外；写出时先暂存再改名，目标是不可覆盖的整包。`--data-directory` 限定站，`--pou` 是**精确程序名**
  （大小写不敏感），`--max-cases` 为每程序尝试数（3..128，默认 32），`--system-dir` 提供块库名称。
- 只处理站级、语言为 FBD、含非空块的 PROGRAM；`Cfg` 子程序库不直接生成。点表读不出的站、名字歧义、缺少基本周期、无可用程序或没有可信场景会出现在 `skipped`；不能把 `skipped` 算作覆盖。
  成功文件按 `<DataNN>/program-NNNN.json` 写出，另有 `generation.json` 汇总。
- 报告字段：`mode`（`preview|written`）、`scope: isolated_program`、`max_cases_per_program`、`suites`、`cases`、`programs[]`（站、程序、文件、用例数、`omitted`、`notes` 或 `skipped`）。
  必须逐项查看 `skipped`、`omitted`、`notes` 和实际 `cases`；没有用例时不写 `--out` 并返回错误。
- `notes` 重点：所有采样输出恒定（先查输入可达性和块设置，不能仅凭回放通过认定功能已验证）；ALGFX 常量 FX 超出 1..12 时按 0 模拟；TON 超过观察窗；布尔组合仅按预算抽样；跨程序输入被当作
  外部刺激；ALARM/QUALITY 是合成状态位；反馈点初值一次给定并预运行；数值探针不是工艺限值。

## 覆盖缺口与生成方式

- 按站取点表，取有效引脚（连线优先于引脚记录），不按位号拼写猜用途。布尔/模拟输入由点类型、引脚类型、块类型和状态属性判定；模拟值采样低/中/高、0、-1、1 及 CMPR 常量阈值上下邻域
  （±step）；场景含低/高、上升复位、反馈备选初值、状态脉冲、AVLMT 限幅扫掠和布尔组合。
- 扫描长度由程序周期、TON 最长 PT 和反馈预热决定：`delay+3` 限制在 4..64，再加预热，且 `cycle * scans <= 8192`；输出样本预算过大时降低每程序用例上限，降到 3 以下则报错。生成器会对生成的 JSON 再回放验证，
  通过后才报告；单用例因未知块、隐式输入（未设点被读）、未写出输出、未知/非有限值等被列入 `omitted`。
- 生成基线只覆盖**单个程序隔离运行**，跨程序读写点按外部输入处理，不模拟程序间闭环或程序周期相位；没有受控对象。多程序联调、闭环、工艺/联锁/安全和不支持块的行为应另行定义场景或用 `apu test`。
  证据级别是 **[离线仿真]**；来源与未核对范围见[实现来源与验证边界](../../../../docs/implementation-evidence.md)。

## 站属性与预运行

- 同站记录点属性 4、5 的 InfoID 可作为独立的 `TAG.ALARM`、`TAG.QUALITY` 输入。只有引用的引脚属于同站（`DataNN` 对应站索引 n-1）、点表中存在基础位号且不与现有位号冲突时才建立映射；
  不推断实时值、不用别站同号点，缺失绑定要查报告。`apu sim`/`apu test` 中按 0/1 给定；属性 5 的状态位读法见[引脚表](pin-tables.md)。仅对工程实际引用的属性建立映射。
- 同一程序既读又写的点只作为反馈初值在开始时赋 0/1，不在事件中强行拖动；`snet_baseline.feedback` 记录这些点，`warmup_scans` 为 0 或 2（无反馈时为 0）。用例从 0/1 起步，预运行两个程序周期后
  再断言；未被程序写出的输出会被拒绝。`expect[].point` 和 `watch` 可用 `程序名:#块号.out序号`（从 1 起）；生成器额外观察 AVLMT 的 `Q` 和 `QS`（out1/out2）。
- 基线包含 `snet_baseline.version=1`、`station`、`scope`、`feedback`、`warmup_scans` 和
  `interface`（程序名、周期、基本周期、输入/输出位号）。回放前会检查站、程序唯一性、反馈点、
  接口绑定和周期；绑定或周期改变会直接拒绝，必须审查并重新建立基线，不能静默沿用旧答案。
- 手工 `apu test` 规格可含 `common`、`pou`、`watch`、`tests[]` 的 `set`、`events`（`at` 时间改点）、
  `plants`（一阶对象 `gain/bias/tau/delay/initial/min/max`）和 `expect`；断言支持 `equals`（1e-9）、
  `approx`+`tol`（默认 0.01）、`between`、`min`/`max`，时间窗 `at`/`from`/`to`；时间可用
  `30s`、`500ms`、`2m`、`40t` 或裸秒数。生成基线使用逐周期精确 `equals`，手工规格可用容差。

## 回放、环境隔离与恢复

- 基线根目录放在工程外且按工程分别管理，只放可信本地 JSON。`project verify` 只读
  `SNET_APU_TEST_DIR` 下的 `<station>/*.json`（如 `Data01\program-0001.json`、`Cfg\*.json`），
  按文件名排序、只取该层 `.json`；目录不存在报 fail，某站无子目录则为 `skipped`。
  某测试通过但断言数为 0 会被强制判 fail（`no assertions evaluated`）。
- 单文件回放不改工程。按 `generation.json` 的 `programs[].file` 取实际文件名，以下仅示例；`--only` 要用真实用例名片段，`--export` 另写本地 CSV：

```powershell
& $snet apu test CS02 C:\baseline\CS01-a\Data01\program-0001.json --data-directory Data01 --system-dir $env:SNET_UWIN_SYSTEM --output json
& $snet apu test CS02 C:\baseline\CS01-a\Data01\program-0001.json --data-directory Data01 --only 阈值 --export C:\tmp\csv --output json
```

  失败退出码为 1；`--export` 每个用例导出基本周期 CSV。测试 JSON 顶层 `"pou": ["LPF"]` 只写一个子程序名时可单独仿真
  ST/FBD 子程序；子程序场景用 `<FB>.<变量>` 和 `<FB>__TEST:#1.<变量>`，未编译的 ST 子程序只有源码。
- 在 PowerShell 中显式设置、隔离并恢复环境变量，避免污染后续命令：

```powershell
$old = $env:SNET_APU_TEST_DIR
try {
  $env:SNET_APU_TEST_DIR = "C:\baseline\CS01-a"
  & $snet project verify CS02 --baseline CS01 --system-dir $env:SNET_UWIN_SYSTEM --output json
  if ($LASTEXITCODE -ne 0) { throw '复核失败，检查报告和 stderr' }
} finally {
  if ($null -eq $old) { Remove-Item Env:SNET_APU_TEST_DIR -ErrorAction SilentlyContinue }
  else { $env:SNET_APU_TEST_DIR = $old }
}
```

- 不同工程使用不同基线根，切换工程后更新或清除环境变量；不要把基线目录放进工程或仓库。
  `project verify <COPY> --baseline <ORIGINAL> --output json` 可单独只读复查，省略 `--baseline`
  时全量检查。它按**实际变化的文件**选择检查项：点表、硬件、算法源触发对应站；共享算法库
  `Cfg/apu` 变化覆盖所有算法站；只改画面或历史配置不触发算法回归。省略环境变量时 `apu_test`
  为 `skipped`，不能当作通过。`compiled_source` 在算法源变更后为 `pending`（未编译预期），
  同一失败若基线已存在则降为 `warn`；`pending`、`warn`、`skipped`、`fail` 都要逐项查看。
- 验证不执行编译或下装。算法源改动后仍需用户在 UWin 编辑器打开副本、编译、存盘，再复查
  `compiled_source` 并重跑回归；F9 会生成新的编译产物和运行单元，可能改变执行顺序。

## 预期行为变化与交付

- 回归失败先核对需求：区分非预期回归、有意行为变化、测试缺口（`omitted`/`skipped`）和环境
  不匹配（错站、错工程、错基线根）。**不能用修改后的运行结果自动覆盖旧预期**；先记录需求依据、
  旧预期和新旧差异，再决定是否接受。
- 确认是有意变化时：保留旧基线，不覆盖。先用独立于新仿真结果的预期断言验收，经用户审核后方可从认可的版本用新的 `--out <NEW_TEST_DIR>` 生成新基线，
  审查 `notes`、`omitted`、覆盖率和用例差异后再切换环境变量，并在交付说明中写明变更原因与范围。
  若只是改引脚/周期/反馈绑定，旧基线会因接口检查失败；这应触发重新评审，而不是绕过检查。
- 工程改动按[副本编辑](editing.md)备份、预览、`--to` 写新副本；用 `project verify`、`apu diff`、
  `apu lint`、`apu inspect` 汇总文件变化、语义差异、`compiled_source` 和回归结果，最后按
  [验证](validation.md)与[副本对照清单](../../../../docs/offline-save-validation.md)交付；
  换名、编译、下装由用户或现场人员执行，目录被占用时不要强行处理。
