# 批量修改与交付

仅在用户明确要求修改离线工程时使用。先报告源工程、ID、站点、拟改点和画面、预计重算的校验及回滚方式。确认是允许使用的离线副本，预留多个完整工程的临时空间。批量流程会自动创建备份，禁止直接替换运行工程。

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
- `set_popup_target` 只修改打开画面动作（代码 1）。按画面、实例 ID、事件和原目标精确匹配一条，目标画面必须存在。事件可用 `left_down`、`left_click` 或数字字符串。赋值仍用 `set_event_target`。单独改画面时可将上例 pictures 的 `ops` 放进 `{"ops":[...]}` 交给 `pic edit`。

## 预览与导出

WebUI 单独编辑画面时也会校验源画面目录的文件内容。预览后文件变化会阻止导出，需重新核对对象和动作再预览。批量导出还会校验完整源工程和已预览的交付包。

```powershell
& $snet project batch CS01 --spec plan.json --output json
# 核对后才导出，交付目录必须新建且位于工程之外
& $snet project batch CS01 --spec plan.json --to delivery --output json
& $snet project diff delivery/backup delivery/modified --output json
```

默认只预览。CLI 导出会重新执行计划，核对实际报告。步骤失败时修正计划再预览。WebUI 后端使用相同 JSON 调用 `POST /api/v2/engineering/preview`，确认后按原流程提交 `preview_id` 到 `/copies`，客户端不传路径。

1. 核对 `steps`、`files`、`diff` 和 `verification.checks`。备份与源的文件内容逐项核对。按编辑操作重算相应 .hash 或 RDB *_c.db，比较 `integrity.before/after`。自动验证针对最终副本。新增校验或解析错误、结构检查失败、回归用例失败会阻止导出。原有问题、待编译和跳过项需逐项复核。
2. 查看 `residuals` 和 `warnings`。扫描解码后的完整位号候选，忽略 ASCII 大小写，偏移以明文字节计。二进制命中需人工核对，最多列出 1000 条。跳过运行历史、事件、缓存、抓包、校验文件和大于 16 MiB 的文件。零命中不能排除动态拼接或索引引用。
3. 交付目录含 `backup/`、`modified/`、`变更记录.md`、`diff.json`。按 `manual_review` 在编辑器核对副本。算法改动需要重新编译，compiled_source 为 fail 或 skipped 时不可宣称已验证。始终保留 `verified_against_vendor: false`。
4. 原工程保持不变，回滚可直接放弃修改后副本。备份和报告可能包含完整工程信息，仅交给授权人员，禁止入库。
