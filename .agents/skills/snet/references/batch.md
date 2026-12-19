# 批量修改与交付

仅在用户明确要求修改离线工程时使用。先报告源工程、ID、站点、拟改点和画面、预计重算的校验及回滚方式。确认是允许使用的离线副本，预留多个完整工程的临时空间。批量流程会自动在系统临时目录和交付包中创建备份、源工程保持不变，禁止直接替换运行工程。验证、失败退出和交付清单见[验证与交付](validation.md)。

## 准备计划

用 `trace`、`pic find`、`pic props`、`apu inspect` 确认站点、POU、引脚和对象实例 ID。检查是否存在同名点及其他画面引用。将匹配实际工程的计划保存为 UTF-8 JSON。以下仅演示格式，各目标需在相应步骤执行时存在。

```json
{
  "kind": "batch",
  "steps": [
    {"kind":"points","station":"Data01","spec":{"set_points":[{"tag":"LV01","rename":"LV02"}]}},
    {"kind":"program","station":"Data01","spec":{"pou":"Demo","ops":[{"op":"set_input","block":1,"pin":2,"value":1}]}},
    {"kind":"pictures","ops":[
      {"op":"set_link","picture":"Main","object":42,"prop":120,"expression":"LV02.AV"},
      {"op":"set_popup_target","picture":"Main","object":42,"event":"left_down","from":"Old","target":"New"}
    ]}
  ]
}
```

- `steps` 为 1 至 32 步。后一步读取前一步的结果。支持 points、program、structure、pictures、hardware、history，禁止嵌套 batch。每步字段与工程 API 的单次预览一致，详见 [API 示例](../../../../docs/api/README.md)。算法库可用 `Cfg`，控制站用 `Data01` 等目录名。画面优先取 Data63，历史取首个可用组态目录，多站工程先核对目标。
- 点表改名和删除自动收集原位号，可用顶层 `"old_tags":["LV01_AM"]` 补充检查。引用需要在计划中显式修改。扫描不做全局替换。
- 计划按顺序在当前临时副本上执行，后一步看到前一步结果；步骤失败会报出第几步并中止。`--to` 交付包目录和单次编辑一样必须位于源工程外且尚不存在。
- `set_popup_target` 只修改打开画面动作（代码 1）。按画面、实例 ID、事件和原目标精确匹配一条，目标画面必须存在。事件可用 `left_down`、`left_click` 或数字字符串。赋值仍用 `set_event_target`。单独改画面时可将上例 pictures 的 `ops` 放进 `{"ops":[...]}` 交给 `pic edit`。

## 预览与导出

WebUI 单独编辑画面时也会校验源画面目录的文件内容。预览后文件变化会阻止导出，需重新核对对象和动作再预览。批量导出还会校验完整源工程和已预览的交付包。

```powershell
# 预览：只读源工程，报告内含最终副本的自动验证
& $snet project batch CS01 --spec plan.json --output json

# 明确授权后导出；CS02 必须尚不存在且位于 CS01 之外
& $snet project batch CS01 --spec plan.json --to CS02 --output json
& $snet project diff CS02/backup CS02/modified --output json
```

默认只预览。CLI 每次调用都会在新的临时目录重放全部步骤：预览不写目标（验证为 fail 时仍返回报告，`export_blocked: true`），`--to` 重新执行计划并只发布本次通过校验的包；步骤失败、`verification.status == fail`、源工程在运行期间变化或目标已存在时非零退出且不创建目标目录。修正计划后重新预览。WebUI 后端使用相同 JSON 调用 `POST /api/v2/engineering/preview`，确认后在 5 分钟内提交 `preview_id`（`confirm: true`）到 `/api/v2/engineering/copies`，客户端不传路径；导出目录由服务端配置且必须位于工程外。

1. 核对 `steps`、`files`、`diff`、`integrity.before/after`、`residuals`、`warnings`、`manual_review` 和 `verification.checks`。工具按完整文件清单逐项校验备份与源工程，源工程保持不变；备份损坏或源在运行中变化会中止。按编辑操作核对重算的 `.hash` 或 `rdb/*_c.db` CRC32。自动验证针对最终修改副本：任何检查为 `fail` 会置 `export_blocked: true` 并阻止导出；`pending` / `warn` / `skipped` 不阻止导出但必须逐项复核，尤其 `compiled_source` 观测 fail 在算法源变化时报告为 `pending`，仍须在编辑器编译后复查。状态、检查选择和回归规则见[验证与交付](validation.md)。
2. 查看 `residuals` 和 `warnings`。扫描解码后的完整位号候选（GB18030 / UTF-8 / UTF-16LE），忽略 ASCII 大小写，按词边界匹配，偏移以明文字节计。二进制命中带 `uncertain`，需人工核对；最多列出 1000 条但 `count` 是总数。跳过运行历史、事件、缓存、抓包、校验文件和大于 16 MiB 的文件，跳过项记入 warnings；零命中不能排除动态拼接或索引引用。
3. 交付目录 `CS02` 含 `backup/`、`modified/`、`变更记录.md`、`diff.json`。`diff.json` 保存完整报告，含 `warnings`、`manual_review` 和 `verification`；按 `manual_review` 在编辑器核对副本。算法改动需要重新编译（F9），`compiled_source` 非 `pass` 时不可宣称已验证。始终保留 `verified_against_vendor: false`：批量操作和报告未与厂商存盘核对。
4. 原工程保持不变，回滚可直接放弃 `modified/` 或交付包，保留原工程和 `backup/`。备份和报告可能包含完整工程信息，仅交给授权人员，禁止入库；算法基线见 [regression.md](regression.md)，画面前后核对见 [pictures.md](pictures.md)。
