# 外部人工知识：确认、校验与图接入

知识文件是工程外的独立 JSON，不是工程产物，也不自动修改画面或点表。只接收可信的本地文件；工具不会自动学习、推断或把几何候选升级为人工确认。`identity_check=version_review_not_authentication` 表明指纹只做版本复核，不认证填写人或文件来源。只使用用户明确确认的事实，不能编造 `note`、`source` 或 `confirmed_at`。

## 创建与填写

```powershell
& $snet process knowledge init CS01 --out "$HOME\knowledge-CS01.json" --output json
```

`init` 要求画面扫描完整（有 `survey_warnings` 会失败），只写工程目录外尚不存在的新文件。生成文件含 `schema_version=1`、`kind=snet.picture_knowledge`、规范路径摘要 `root_binding`、`ProjectCfg.cfg` 指纹、每张画面的 DTX/未解析字段/场景对象指纹和空的 `confirmations` 数组；不存脚本或表达式正文。移动、复制工程或配置变化后须重建并重新确认；单图变化只影响引用该图的条目，但必须重新检查。

在 `confirmations` 数组手工追加条目（不要改 `pictures`、`root_binding`、`project_cfg`，也不要添加 `status` 字段——信任状态由 `check` 计算，自己填的顶层 `valid` 会被忽略）：

```json
{"from":{"picture":"Data63/P_MAIN","object":231},"relation":"feeds","to":{"picture":"Data63/P_MAIN","object":241},"note":"人工确认的物料去向","source":"人工复核","confirmed_at":"2026-01-02T03:04:05+08:00"}
```

```json
{"from":{"picture":"Data63/P_MAIN","object":231},"relation":"device_type","note":"人工确认的设备类型"}
```

- `from`/`to` 只能有 `picture`（非空字符串）和 `object`（u32 整数，唯一实例 ID）；不允许额外字段。`note` 必须是非空人工确认说明。`source` 可选非空字符串；`confirmed_at` 可选，须为带时区的 RFC 3339 时间。
- 关系只有四种：有向 `feeds`、`standby_of`，无向 `connected`，以及 `device_type`（需要 `from` 和 `note`，允许可选来源和时间，不允许 `to`）。对象不能指向自身。
- 冲突由用户修改文件解决，不要靠调换顺序或篡改指纹绕过：同一对象对的关系不同（`device_type` 例外）双方均不采纳；`feeds`/`standby_of` 反向视为成环冲突，`standby_of` 同源多目标冲突，同一对象 `device_type` 说明不同冲突；`connected` 反向属重复。重复条目只保留先出现的一条，后者报 `duplicate`。冲突条目无论文件顺序都全部拒绝，其余有效条目不受影响。

## 校验：`process knowledge check`

```powershell
& $snet process knowledge check CS01 --knowledge "$HOME\knowledge-CS01.json" --output json
```

- 检查 `project`（`root_matches`、`project_cfg_matches`、`changed_pictures`、`missing_seed_pictures`、`added_pictures`）、`valid`、`rejected`、`stats`（含 `valid_by_relation`、`rejected_by_reason`）和 `survey_warnings`。`valid[]` 条目标为 `user_confirmed`，只在此时产生。
- 拒绝原因包括 `malformed`、`malformed_reference`、`illegal_field`、`illegal_relation`、`missing_note`、`invalid_provenance`、`root_mismatch`、`project_changed`、`picture_unknown`、`picture_missing`、`fingerprint_changed`、`object_missing`、`object_id_not_unique`、`self_loop`、`conflict`、`duplicate`。缺工程、模板或对象引用不清时不猜配。
- `check` 在以下任一情况返回非零：存在任何 `rejected` 条目、工程根或 `ProjectCfg.cfg` 指纹不匹配、画面扫描不完整（`survey_warnings` 非空）。能完成校验时先输出明细再以非零退出；文件不可读、格式错误或没有可读画面时，可能只有错误而没有报告。

## 接入关系图：`process graph --knowledge`

```powershell
& $snet process graph CS01 --knowledge "$HOME\knowledge-CS01.json" --no-candidates --output json
```

- `process graph --knowledge` 内部仍执行同一套校验，但只把 `valid` 中 `status=user_confirmed` 的条目接入：`device_type` 写入节点 `user_device_type`，`feeds`/`standby_of` 生成 `from_to` 边，`connected` 生成方向 `unknown` 的边，状态均为 `user_confirmed`。被拒条目只出现在 `knowledge_rejected`，工程匹配情况在 `knowledge_project`，不会自动变成几何候选或有效关系。
- 与 `check` 的非零退出不同：指纹不匹配、冲突或引用错误只会让条目进入 `rejected`，`graph` 仍成功返回不含这些条目的证据图；只有文件无法读取或 Schema/JSON 文档结构错误（如 `schema_version`/`kind` 不符、缺少必需顶层字段）导致校验整体报错时命令才失败。不要把 `graph` 成功退出理解为知识全部有效，必须查看 `knowledge_rejected` 和 `knowledge_project`。
- 图上确认边仍只是人工断言，工具不验证关系正确性；工程没有运行时实测含义。`--no-candidates` 仅去掉空间候选，不能替代人工复核。仅将用户明确确认的记录填入外部文件，不能自动学习，也不能把未确认的候选、同名点、颜色或几何接近写入 `confirmations`。

## 检查失效与降级

- 工程被移动或复制后 `root_binding` 不再匹配，所有确认条目会以 `root_mismatch` 拒绝；须在真实工程位置重新 `init`，再人工核对迁移已确认的记录，不能只替换路径字符串。
- `ProjectCfg.cfg` 变化会报 `project_changed`；画面内容、DTX 或未解析字段变化会使引用该图的条目报 `fingerprint_changed`。`check` 报告中的 `changed_pictures`、`missing_seed_pictures`、`added_pictures` 只是版本提示，不等于关系失效或有效。
- 画面未加载或工程扫描不完整时可能报 `picture_missing` 或带 `survey_warnings`；此时检查结论不可用，先解决画面读取范围，再重新校验。缺少对象、对象 ID 重复分别报 `object_missing`/`object_id_not_unique`，不能猜配邻近对象。
- 不因文件带 `schema_version` 或指纹就信任其内容；指纹只防工程版本错配，不防伪造确认。修改文件后必须重新运行 `check`，变更工程后重新运行 `check` 和 `graph`，并查看全部 `rejected` 明细。
- 外部文件、JSON、DOT/HTML 导出和人工备注都可能包含工程画面与点位信息，只留本机、不入 Git；不要把一份工程的知识文件直接套到另一工程。
