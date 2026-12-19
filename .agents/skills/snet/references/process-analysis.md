# 离线工艺关系、几何候选与证据图

只读分析，不写工程、不连控制器。先 `pic scene` / `pic context` 取得确定的画面键和唯一数字对象 ID；画面键如 `Data63/P_MAIN`，不能把树路径、对象名称或模板编号当 ID。以下例子统一使用 `$snet` 和 `& $snet ... --output json`；参数以 `snet <cmd> --help` 为准。JSON、DOT、HTML/SVG 等导出可能含工程信息，只留本机工程外新文件，不入库、不跨工程套用。

## 管线候选：`pic topology`

```powershell
& $snet pic topology CS01 --picture Data63/P_MAIN --tolerance 3 --output json
& $snet pic topology CS01 --picture Data63/P_MAIN --include-plain --output json
```

- 默认只取线型 10 的直线（kind 1）和折线（kind 5）；`--include-plain` 纳入普通线，可能带入装饰线。`--tolerance` 是原画布像素，默认 3，必须有限且非负。
- `connections[]` 表示端点相接（`endpoint_to_endpoint`）、端点落在另一管线内部（`endpoint_on_segment`）或靠近符号/组合/图库边界（`endpoint_to_boundary`）；`status` 是 `candidate`、`direction` 是 `unknown`，依据在 `evidence`。
- 交叉（`crossing`）与共线重叠（`collinear_overlap`）放在 `crossings[]`，`status=ambiguous`、`direction=unknown`，不能据此认定连通。端点接触优先归入 `connections`，不重复报成交叉。
- 三角箭头附近只写 `arrow_clue.reading=unknown`；不得按绘制顺序或箭头外形判断流向。`pipes` 只保留几何，管线不是设备。
- 查看 `warnings` 与 `truncated.pipes/connections/crossings`：超出上限（管线 1000、连接 2000、交叉 1000）或几何比较预算耗尽时结果不完整，未列出的对象不能当作无关系。无效顶点会在 warning 中计数。

## 局部聚类候选：`pic clusters`

```powershell
& $snet pic clusters CS01 --picture Data63/P_MAIN --radius 48 --output json
```

- 以未编组的动态链接、控件或点击动作对象为锚点，按包围盒边缘距离（默认半径 48 像素）寻找局部成员。锚点强度：控件（kind 104/201 或非空 `widget_tag`）优先于点击动作，点击动作优先于普通链接。
- 不跨已有组合（kind 100）或图库（kind 103），不做传递式扩张；结构层、容器、线性图元和整屏背景图元被排除。多个竞争锚点写入 `ambiguous`（`shared_target_tie` / `distance_tie`），不自动分配。
- `clusters[].anchor_path/member_paths/evidence` 仅列候选；`evidence[].relations` 区分 `proximity` 与 `shared_target`。脚本类链接不参与共享目标匹配，共享目标可能来自控件位号、非脚本链接的表达式文本或 `assign` 动作目标，文本一致不证明引用解析成功。
- 限制见 `limitations`：不判定设备类型或运行语义，不依据名称或颜色，同色、相邻、重叠不等于同一设备；聚类不是设备台数、真实编组或编辑选区。检查 `warnings`（缺少边界、成员/歧义超限 4096、对象告警被截断）。
- 不使用聚类结果批量改接、合并点或自动编辑画面。设备语义只能来自用户确认或工程其他证据，不能由几何候选升级。

## 综合证据图：`process graph`

```powershell
& $snet process graph CS01 --output json
& $snet process graph CS01 --picture Data63/P_MAIN --object 231 --depth 2 --no-candidates --output json
& $snet process graph CS01 --system-dir "$env:SNET_UWIN_SYSTEM" --out "$HOME\process-CS01.dot" --output json
```

- `--picture` 与 `--object` 必须成对，ID 必须唯一；`--depth` 取 0–12（默认 2），按无向邻接扩展邻域，但不改变原边方向。总节点/边数在 `coverage.total_*`，筛选后在 `coverage.returned_*`。
- `--no-candidates` 只排除两类空间候选边 `pipe_contact`、`cluster_member`，它们同时从遍历和结果中移除；其余证据边不变。图形参数默认与上面两条命令一致（容差 3、半径 48、不含普通线）。
- 节点包含画面对象、`point:<站>:<packed_index>`、`faceplate:*`、`apu:<站>:<程序>#<块>` 和画面键。边按证据种类分开：`contains`、`display_reference`、`control_target`、`opens_picture`/`closes_picture`、`panel_pin`、`panel_operation`、`apu_read`、`apu_write`，以及候选几何边和人工确认边。
- 查看 `coverage.indexed`、`warnings`、`knowledge_rejected`、`knowledge_project`。`--out` 只写工程外不存在的 DOT 文件：候选/歧义边为灰色虚线，`user_confirmed` 为加粗深绿，`direction=unknown` 不画箭头。导出不是工程修改。

### 设备语义

- 设备含义不能按对象名称、文字、颜色、形状模板推断；`pic topology` 只说明线端几何靠近，`pic clusters` 只给未编组候选，都不是设备类型或台数。
- 设备语义只有经用户确认并写入外部知识后，才在图中以节点 `user_device_type` 出现；未确认时保持未知，留意 `ambiguous` 和对象级 warning，不能当成无绑定或无设备。

### 跨画面

- `contains` 仅表示同一画面组合或图库中的父子关系。画面间跳转看 `opens_picture`（含 `open_gallery_window`）与 `closes_picture`；同名画面匹配多个时标 `ambiguous`，未加载到的目标画面节点带 `loaded=false`、边标 `external`，都不等于不存在。
- 缺索引时 `coverage.indexed=false`，退化为绘图证据图：仍保留画面对象、`contains` 和开/关画面边，但没有点名解析、控制目标、面板和 APU 边。索引构建失败会记入 `warnings`，不要据此断言无点或无条件逻辑。
- 跳转只连到目标画面节点；进入目标图后用 `pic scene`、`pic context` 重新定位对象。不要把画面跳转方向强加给数据流；`resolved` 只表示引用能解析，不证明工艺流向、操作结果或现场状态。

### 控制与物料证据

- `display_reference` 只取控件位号和非脚本单点链接；`control_target` 只取 `assign` 动作目标（并带事件类型），脚本及复杂表达式不展开、不执行、不回显，不作为直接绑定证据。
- `panel_pin` 按输出/输入方向连接面板与点，`panel_operation` 从面板指向操作写入点，`apu_read` 从点指向算法块、`apu_write` 从块指向点；同一名称匹配多个点时标 `ambiguous` 并写入 warning，解析失败只记 `unresolved ...` 警告，不生成边。
- 候选几何边 `pipe_contact`/`cluster_member` 始终是 `candidate`、方向 `unknown`；人工确认的 `feeds`/`standby_of` 是 `from_to`，`connected` 方向 `unknown`。`connected`、物料/控制方向必须有用户确认或独立工程证据，不能由名称、颜色、邻近或连线几何推定。
