# 工程副本修改、验证与交付

只处理用户明确要求修改的离线工程副本，不涉及任何网络或控制器写方向。默认只读预览，`--to` 只写源工程外的新副本，原工程保持不变。除已记录过厂商存盘对照的操作外，库级创建/删除/编辑、画面对象操作、手工封装和批量交付均未与厂商存盘核对，必须保留并转述 `verified_against_vendor: false`。验收对照清单见[离线工程副本验收清单](../../../../docs/offline-save-validation.md)，来源与边界见[实现来源与验证边界](../../../../docs/implementation-evidence.md)。

## 授权、备份与副本

- 只在用户明确要求时执行写操作。动手前说明源工程路径、工程 ID、目标站/站目录、拟改对象和范围、预计重算的 `.hash` / `rdb/*_c.db`、备份位置与回滚方式。
- 如果涉及算法或其输入，改动前按[回归基线](regression.md)从已审核原工程建立可信用例，核实 `SNET_APU_TEST_DIR` 所属工程。在执行编辑命令前先备份完整原工程并确认可读。不要在原工程上操作；单次编辑的 `--to` 是工作副本，验证和人工核对完成前只使用该副本。
- 默认预览：不写副本，单次命令也不触发自动验证。`project batch` 例外：预览会在系统临时目录构建最终副本并给出验证结果，结束后清理临时目录，仍不写目标目录。
- `--to <NEW_DIR>` 必须位于源工程之外、父目录已存在且目标尚不存在；已存在或位于源工程内会拒绝，不覆盖任何现有目录。单次编辑命令的 `--to` 是新的工程副本；`project batch` 的 `--to` 是交付包目录。
- 复制和写出期间源工程不能变化（工具按完整文件清单逐文件校验，包括 `curinfo.db`）；源变化会中止并保留原工程。先停止 UWin 编辑/保存或其他会改源工程的操作再重试。
- 区分写出阶段和写出后的自动验证。失败时先核对实际目标目录、退出码和 stderr；不要假定目标一定未创建或自动覆盖后重试。
- 未与厂商存盘核对的操作以命令输出为准：`edit-points` / `apu edit` 在 JSON 中有 `unverified_operations`，文本有 `UNVERIFIED` 行，`verified_against_vendor` 仅在本次未使用未核对操作时为 true；库级创建/删除/编辑命令和 `project batch` 固定输出 `verified_against_vendor: false`。没有该字段的命令也仍以 UWin 编辑器打开副本、核对、存盘、编译为准。不要只报“成功”。

## 写出后的自动验证

带 `--to` 写出的单次命令会自动验证新副本，普通预览不触发：

- `project new | edit-points | remap | set-range | station | hardware-edit | set-project-id | set-snet-address`
- `apu add-program | program-group | add-blocks | edit | structure | subprogram | activate`
- `pic edit`、`history config-edit`

`project new` 没有源基线，按整份新工程检查；其余比较源工程与新副本的实际文件变化。`project batch` 在全部步骤完成后的最终副本上统一验证，结果写入报告的 `verification`（见下）。

### JSON stdout/stderr

单次命令写成功时：

```powershell
# 只预览：不写盘、不产生 verification
& $snet project edit-points CS01 --data-directory Data01 --spec points.json --output json

# 明确授权后写出新副本；stdout 保持命令原有报告，stderr 单独给出 verification
& $snet project edit-points CS01 --data-directory Data01 --spec points.json --to CS02 --output json
if ($LASTEXITCODE -ne 0) { throw "写出或验证失败；如已生成 CS02 则仅供诊断" }
```

- `--output json`：stdout 是命令原有 JSON 报告；stderr 多一行紧凑 JSON `{"verification":{...}}`。不要合并两个流后直接按单份 JSON 解析，也不要假定整个 stderr 只有一行 JSON。
- 文本模式：stderr 打印 `Verification <status> (<n> changed files)` 和逐项 check（非 pass 带 detail），stdout 不变。
- 自动验证失败时退出码非零，stderr 另有错误；`--to` 已写出的副本保留在目标位置仅供诊断，不是可交付副本，回滚时直接放弃即可。验证为 `pending` / `warn` / `skipped` 时退出码为 0，但仍需逐项复核。
- `project batch` 不走 stderr 的 `verification` 行；看 JSON 报告的 `verification`、`export_blocked` 和交付包里的 `diff.json`。

### 手工只读复查

```powershell
# 如需绑定外部用例，先按回归指南为本次任务设置环境变量并在 finally 恢复原值。
& $snet project verify CS02 --baseline CS01 --output json
if ($LASTEXITCODE -ne 0) { throw '检查报告与 stderr，不交付该副本' }
```

- `project verify <副本> --baseline <原工程> --output json` 只读检查，不改副本；报告写到 stdout，`status` 为 `fail` 时仍先输出完整报告再以非零退出并在 stderr 输出错误。可选 `--system-dir` 指定块库/单位表目录；缺失时相关检查可能被跳过或不完整。
- 省略 `--baseline` 会把全部文件视为新增并做全量检查，不等于证明“只改了预期文件”。检查前要求目录与基线都有 `ProjectCfg.cfg`。
- 逐项查看 `checks` 的 `kind` 与 `status`。总状态优先级：`fail` > `pending` > `warn` > `skipped` > `pass`。只有 `fail` 会阻止单次命令成功或批量导出；`pending`、`warn`、`skipped` 仍需人工处理，不能当作通过。

### 检查如何选择和判定

检查按实际变化的文件选择，不按计划操作名选择：

| 变化/条件 | 检查 |
|---|---|
| `.hash`、`rdb/*_c.db` | `checksum`（`hash` / `rdb_crc32`）；新增校验失败为 `fail`，基线已有同样失败降为 `warn`；另有 `integrity` 汇总 |
| 业务内容变化 | `parse`（新增不可解析段为 `fail`）、`diff`（语义差异及 warnings） |
| 无文件变化 | `changes` 为 `skipped` |
| `ProjectCfg.cfg` | `configuration`（缺少可比较的工程配置时 `fail`）、`project_id`（工程 ID 全副本扫描）；无点表时 `project_id` 可能 `skipped` |
| 点表、硬件、算法、画面、历史变化 | `audit`（有 issue 或 coverage warning 为 `warn`，错误为 `skipped`） |
| 点表、硬件、算法变化 | 受影响站的算法结构/哈希/引脚与 `apu_lint`（警告为 `warn`）；`Cfg/apu` 共享库变化覆盖全部算法站；画面/历史变化不触发算法回归 |
| 算法源 `CtrlPrjSrc.iec` / `ArithID.def` 变化 | `vendor_compile` 提示待编译；有可比较的基线且该站源发生变化时，新增的 `compiled_source: fail` 可报为 `pending`；基线已有同样失败可降为 `warn`，不等于编译通过 |
| 设置 `SNET_APU_TEST_DIR` 且该站有测试 | `apu_test` 逐文件运行；根目录不存在、JSON 无效、用例失败或没有任何被断言的检查均为 `fail`；未设置或无测试文件为 `skipped` |

- 算法回归用例放在工程外的可信目录，按站子目录存放（`Data01/*.json`、`Cfg/*.json` 等）；测试沿用 `apu test` JSON 格式。缺少测试或算法资料不能当作通过，`skipped` 不能宣称已覆盖。
- 自动验证只检查离线文件：不执行编辑器编译、不证明厂商存盘兼容、不连接控制器或执行下装。算法源修改后仍需用户在 UWin 编辑器打开副本、编译（F9）、存盘并复核 `compiled_source`；`compiled_source` 为 `fail` / `pending` / `skipped` 时不能宣称源与编译产物一致。
- 算法修改前先按 [regression.md](regression.md) 从已审核原工程建立外部回归基线；画面修改前后核对见 [pictures.md](pictures.md)。回归基线和前后核对不能替代 UWin 编辑器验证。

## 批处理交付与回滚

计划格式、步骤限制、`old_tags`、残留扫描和画面/历史步骤字段见[批量修改与交付](batch.md)。

- `project batch` 预览只读源工程，报告包含每步结果、文件差异、语义 diff、`integrity.before/after`、`residuals`、`verification`、`export_blocked`、`warnings`、`manual_review`。预览即使 `verification.status == fail` 仍返回报告（退出码 0，`export_blocked: true`）。
- 带 `--to CS02` 时重新执行计划并发布本次生成、通过校验的包。`verification.status == fail` 时返回非零、不创建 `CS02`；源工程在计划执行或发布期间变化也会中止。目标已存在或在源工程内会拒绝。
- 交付包含 `backup/`（与源逐文件校验的完整备份）、`modified/`（最终修改副本）、`变更记录.md`、`diff.json`；`diff.json` 保存完整报告及 `warnings` / `manual_review` / `verification`。`backup/`、`modified/`、报告可能包含完整工程信息，只交给授权人员，禁止入库。
- 按 `manual_review` 和 `变更记录.md` 在 UWin 编辑器核对副本；算法改动需重新编译后再复查。原工程保持不变，回滚时放弃 `modified/` 或整个交付包，保留原工程和 `backup/`；不要覆盖运行工程。
- WebUI 后端使用 `POST /api/v2/engineering/preview` 预览并保留预览包，确认后在 5 分钟内提交 `preview_id` 与 `confirm: true` 到 `/api/v2/engineering/copies`；导出目录由服务端配置且必须位于工程外，客户端不传路径，未配置导出目录时不能导出。预览后源工程或已预览内容变化会拒绝导出，需重新预览。

## 交付前核对与报告

1. 记录源工程路径、ID、目标站、计划变化和回滚方式；复制完整备份（批量包自动生成并校验）。
2. 先预览；用户明确授权后用 `--to` 写新副本/交付包。多项修改优先一次 `project batch`。
3. 核对 `files`、`diff`、`integrity.before/after`、`manual_review`、`residuals`、`warnings` 和 `verification.checks`；按操作核对 `.hash` / `rdb/*_c.db`。
4. 需要时 `project verify` 手工复查；算法按 [regression.md](regression.md)、画面按 [pictures.md](pictures.md) 核对；未 pass 项逐项复核。
5. 保留备份和副本；换名、编译、下装由用户或现场人员执行。换回正式目录名前先停止运行环境；目录占用时保留副本并询问用户，不能杀进程。大改动按需带入历史目录并写变更说明和测试记录。

检查结果应说明：

- 源工程和备份的位置；
- 新副本/交付包的位置及预览、验证结果；
- 改动的站点、点、程序或画面；
- 实际变化的文件及重算的校验（`.hash`、`rdb/*_c.db` CRC32）；
- 哪些操作尚未与厂商存盘核对（转述 `unverified_operations` / `verified_against_vendor: false`）；
- 算法源和编译产物是否一致（`compiled_source` 等检查）；
- 还需要用户完成的核对、编译和换名步骤；历史目录和协同操作站等现场事项由用户处理。
