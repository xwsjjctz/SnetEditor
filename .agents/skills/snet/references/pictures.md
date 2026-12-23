# 画面：定位、绑定、风格与副本复核

本页只讲操作站画面（`DataNN/pic`）的任务流程。沿用[入口](../SKILL.md)所选的 `$snet`，不要重新选择能力较少的构建：

```powershell
& $snet version --json
```

- 参数以 `& $snet <cmd> --help` 为准；`--output json` 是全局参数。
- 画面键写作 `Data63/P_MAIN`。坐标原点在画布左上，单位是原画布像素；截图有滚动、缩放或边框时先换算。矩形格式是 `x,y,宽,高`，不是两个角点。
- 工艺拓扑、聚类候选与 `process graph` 详解见 [process-analysis.md](process-analysis.md)；人工确认与 `process knowledge` 见 [knowledge.md](knowledge.md)；批量修改与交付见 [batch.md](batch.md)；通用副本验收见 [validation.md](validation.md)；备份、回滚与写入边界见 [SKILL.md](../SKILL.md) 和 [editing.md](editing.md)。
- 默认只读，不执行事件、不写工程。只读导出/预览的 `--out` 用工程目录外尚不存在的新文件；导出内容含本工程信息，不入库、不跨工程套用。

## 1. 截图到结构化对象

```powershell
& $snet pic find CS01 --tag TAG_A --picture Data63/P_MAIN --output json
& $snet pic render CS01\Data63\pic\P_MAIN.pic P_MAIN.svg --output json
& $snet pic scene CS01 --picture Data63/P_MAIN --region "300,400,600,350" --output json
& $snet pic annotate CS01 --picture Data63/P_MAIN --labels object --out objects.svg --output json
& $snet pic hit CS01 --picture Data63/P_MAIN --at "470,602" --tolerance 3 --output json
& $snet pic select CS01 --picture Data63/P_MAIN --rect "300,400,600,350" --mode contained --output json
& $snet pic context CS01 --picture Data63/P_MAIN --object 231 --radius 60 --output json
```

- `pic find` 按位号找引用；已知画面时用 `pic scene`。`pic annotate --labels object|group|link|event` 只写新 SVG，`--region` 只筛选标注、不裁剪。无 ID 的图元按树路径标注。
- `scene` 不传 `--region` 返回整图，`summary` 始终对应整图；`objects` 按绘制顺序排列，`path` 是本次快照的树路径，不是编辑 ID。检查 `bounds`、`vertices`、`links`、`events`、`widget_tag`、`warnings`。
- `hit` 最上层优先；`select` 的 `--mode contained|intersects|center` 分别按完整包含、相交、边界框中心筛选，`scene --region` 按相交筛选。直线/折线/多边形按顶点，其余按边界框近似；不能据此断言运行时可见或可点击。
- `context` 三选一：`--at` 取最上层并列 `hit_paths`，`--object` 用唯一数字 ID，`--tag` 用工程索引的位号（可加 `--station`）。`objects` 是焦点及子树，`ancestors` 是上级，`nearby` 只按像素半径找邻近图元；`evidence` 单列引用和候选点/面板。无索引仍可查几何，但 `evidence.available=false` 不等于没有绑定；站号过滤不能证明重名位号归属，管线相交也不证明连通或流向。
- `pic render` 重画近似 SVG：实时值显示 `88.8`，系统窗口控件（类型 201）是虚线占位，无 `.dtx` 时按钮/数值框为洋红虚线框；语言标签默认画存盘文字，仅在已核对当前工程色表或文字表后用 `--point CN_En.AV=1` 等假设值查看映射，不假定 1 的语言含义。SVG 溢出的文字在运行时可能被截断。`render` 可覆盖目标文件，须另选新路径。`--dtx`、`--gallery` 可覆盖同目录默认值；`--output json` 返回 `output`、`bytes`、`dtx`、`gallery`、`summary`。
- 查属性、表达式和画面工程：`& $snet pic props <PIC> --system-dir "$env:SNET_UWIN_SYSTEM" --object 231 --output json`、`& $snet pic project CS01 --gallery --output json`、`& $snet pic expr ".AM==1" --instance P1001 --set P1001.AM=1 --output json`。`props` 不给 `--system-dir` 只有属性号；多行 `IF…THEN…ELSE…END IF` 脚本链接加 `--script`；`expr` 只报告赋值、不写值。

## 2. 错绑

先固定画面键和对象，再核对链接、事件与操作目标，别从颜色或名称猜。

```powershell
& $snet pic context CS01 --picture Data63/P_MAIN --tag TAG_A --station 0 --output json
& $snet pic props CS01\Data63\pic\P_MAIN.pic --system-dir "$env:SNET_UWIN_SYSTEM" --object 231 --output json
& $snet pic annotate CS01 --picture Data63/P_MAIN --labels event --out events.svg --output json
& $snet pic render CS01\Data63\pic\P_MAIN.pic check.svg --point CN_En.AV=1 --output json
$p = & $snet pic patterns CS01 --examples 3 --output json | ConvertFrom-Json
if ($p.patterns.Count -gt 0) { & $snet pic bindings CS01 --pattern $p.patterns[0].pattern --output json }
```

- `scene`/`context` 的 `links`、`widget_tag` 看动态链接与控件；`props --object` 逐条列出属性、事件和动作（赋值目标、方法、延时）。事件如 `left_down`（按下）与 `left_click`（弹起）语义不同；延时单位为 50 ms、上限 100（5 s），第一个执行的动作延时不起作用。开关量对话框按钮写 1 是按字段顺序推断的，须现场核对。
- `pic bindings` 要与生成 `pattern` 的 `patterns` 使用相同范围及相同 `--include-parts`。查看 `slots[].value_groups`、`missing`、`extra`、`different`、`shared` 和 `instances`；多数一致不等于正确值，模板编号不是跨工程设备标识。`pic devices` 只列候选，数量不是设备台数。
- 颜色表和动作只说明本画面事实：相同状态可能用相反颜色，数值不能直接当作运行或故障；`pic scene`、`context` 和原始 SVG 可能含脚本或事件内容，禁止外传。`pic conventions` 检查 `truncated`、`entries_truncated`；需要完整绑定链时回到 `pic scene`/`context`。
- 改接前用 `trace`、程序引脚和点属性交叉核对；不能以同形、同色或名称相似批量改绑。弹出的确认、赋值目标与反馈要逐条核实，弹出画面示例见 [batch.md](batch.md)。

## 3. 异构风格

只在当前工程内统计，不把别的工程的颜色、位号后缀或设备含义套过来。

```powershell
& $snet project profile CS01 --output json
& $snet pic conventions CS01 --picture Data63/P_MAIN --output json
& $snet pic patterns CS01 --examples 3 --output json
& $snet pic atlas CS01 --limit 24 --out atlas.svg --output json
& $snet pic similar CS01 --picture Data63/P_MAIN --object 231 --output json
& $snet pic devices CS01 --picture Data63/P_MAIN --output json
```

- `project profile` 按画面站目录统计尺寸、字体、颜色、线型、组合和交互频次；`tag_candidates` 是全工程点名的统计，不是点用途。查看 `coverage.warnings` 和 `objects_with_warnings`；缺单图或点表时仍可分析画面，指定单图失败不回退到别的图。
- `conventions` 按画面区分静态颜色、动态颜色表和事件。相同状态的颜色可能相反，色表数值不能直接当成运行或故障；用 `pic scene` 查完整链接。
- `patterns`/`atlas` 默认最少出现两次，`--min-count 1` 包含单例，`--picture` 只限一张，`--include-parts` 还查组合内部零件。匹配按图元类型、相对层级、绘制顺序和归一化几何（允许平移、等比缩放、镜像、90° 倍数旋转），忽略颜色、文字、ID 和绑定；不是模糊视觉识别，也不自动合并未编组图元。超出 2048 个对象或 8192 个顶点的单个候选、未知或无几何对象不参与归类。
- `atlas` 默认最多 48 类、每类只画首个样本，不加载外部图库图片；查看 `omitted_patterns` 和样本 `omitted`。`similar` 查全工程同形对象，含内部零件；`--same-picture` 只限本画面。
- `devices` 组合和内部图元可能同时出现，只是候选；不能用同形为由批量改接。

## 4. 只读计划与明确授权的副本编辑

### 只读计划（不写工程）

```powershell
& $snet pic layout CS01 --picture Data63/P_MAIN --objects "231,241,251" --mode center-x --output json
& $snet pic template extract CS01 --picture Data63/P_MAIN --object 231 --out reference.json --output json
& $snet pic template plan CS01 --template reference.json --params params.json --output json
```

- `pic layout` 只生成移动建议：`left/center-x/right/top/center-y/bottom` 对齐第一个 ID；`distribute-x/distribute-y` 对至少三个 ID 排序、固定两端并均分边缘空隙。需要至少两个 ID；重复选择或同时选祖先和后代会被拒绝。输出 `picture`、`data`、`gap`、`changes`、`spec.ops`、`preview_only: true`、`verified_against_vendor: false`、`limitations`。空 `spec.ops` 表示无需移动；只按静态边界框计算，不检查相邻碰撞、动态可见性，不重接管线。`spec` 只是只读计划字段，不自动执行；只有用户明确要求并确认目标、核对 `data` 目录和最新实例 ID 后，才可把经确认的操作写入副本编辑 spec 并预览。
- `pic template extract` 只描述一个实例及其可配置槽位，`--out` 写工程外新 JSON；模板记录了工程绑定与画面指纹，画面变化后必须重新提取。不能修改模板原文，也不跨工程复用。
- `pic template plan` 是非执行建议：`--params` 只接受 `dx`、`dy`、`values` 三个字段，`values` 以模板 `slots[].name` 为键、值必须是字符串；`params.json` 可先写 `{"dx":120,"dy":0,"values":{}}`。输出 `scope: same_picture_only`、`reuse_advice`、`new_position`、`replacements`、`unresolved`、`must_review_copy_action: true`、`source_verified: true`、`preview_only: true`；与上面 layout 的 `spec.ops` 不同，它没有可执行的 `ops`，不能直接作为 `pic edit` 输入，不会克隆或预测复制后的 ID。按 `replacements` 和 `unresolved` 复查共用位号、弹窗、确认、赋值目标、脚本及 DTX；特殊控件不能跨图克隆。

### 明确授权的副本编辑（未与厂商存盘核对）

只在用户明确要求时执行：先备份，预览不带 `--to`，再用 `--to <新目录>` 写到源工程外尚不存在的新目录；不改原工程。`--data Data63` 指定含 `pic/` 的目录，`picture` 填画面名（不带 `.pic`），spec 为 UTF-8 JSON `{"ops":[...]}`。检查返回的 `mode`、`steps[].result`、`warnings`、`written_files`、`deleted_files` 和 `verified_against_vendor: false`；`--to` 的验证结果在 stderr，失败时保留副本仅供诊断。

先将下列经复核的布局计划保存为 `layout.json`，以下两步分开执行：

```powershell
& $snet pic edit CS01 --data Data63 --spec layout.json --output json
# 明确授权且备份、预览和源版本均已核对后才写新副本
& $snet pic edit CS01 --data Data63 --spec layout.json --to CS02 --output json
```

布局类操作示例（`object` 必须是唯一数字实例 ID；移动包含子树，不能同时选祖先与后代；框选只产生候选，不自动移动管线或改绑定）：

```json
{"ops":[
  {"op":"move_object","picture":"P_MAIN","object":231,"dx":10,"dy":0},
  {"op":"move_objects","picture":"P_MAIN","objects":[241,251],"dx":0,"dy":15},
  {"op":"restyle","picture":"P_MAIN","object":241,"style":{"line_color":255,"line_width":2}},
  {"op":"add_shape","picture":"P_MAIN","shape":{"kind":"text","x":10,"y":20,"width":100,"height":25,"text":"供水泵"}}
]}
```

- `add_shape` 的 `parent` 默认画布；`rect`/`ellipse` 用 `x/y/width/height` 和可选 `fill/line_color`；`text` 另给 `text`，可选 `font/size_pt/color/align`；`line` 用 `x1/y1/x2/y2`，可选 `width/color`。`restyle.style` 支持 `fill/line_color/line_width/line_style/text_color/font_name/font_size/bold/align/visible`，颜色为 COLORREF；静态样式可能被动态链接覆盖。

对象、链接和事件示例（`object` 可写 `7:192` id 或 `7:191` 屏显名称；`set_event_target` 改写该事件下的赋值动作，`method` 默认 `preset`，可为 `add/sub/mul/div/and/or/xor/not`，`not` 不传 `value`；保留确认标志、原参数类型和尾部字段，对话框或记录不完整时整次失败）：

```json
{"ops":[
  {"op":"clone_object","picture":"P_MAIN","from_id":101,"dx":193,"dy":190,"width":60,"height":24}
]}
```

先单独预览克隆，核实实际 ID 和子树。以下为**独立操作示意**，ID 仅作占位，并非上一例分配结果。按需选取，不能将整段套用到克隆结果。

```json
{"ops":[
  {"op":"set_link","picture":"P_MAIN","object":202,"prop":10256,"expression":"TAG_LV.AV"},
  {"op":"set_value","picture":"P_MAIN","object":203,"prop":100,"value":"投"},
  {"op":"clear_link","picture":"P_MAIN","object":202,"prop":10257},
  {"op":"clear_events","picture":"P_MAIN","object":202},
  {"op":"set_event_target","picture":"P_MAIN","object":201,"event":"left_down","target":"TAG_RUN.AV","value":1}
]}
```

- 换静态外壳：`{"op":"replace_appearance","picture":"P_MAIN","object":101,"from_id":102,"dx":0,"dy":0,"behind":103}`。101 和 102 必须是同父级的图库实例（103 类）。取 102 的尺寸和图形，左上角对齐 101 原位置再偏移（默认零），保留 101 的 ID、名称、提示（含 7:193 链接）和根事件，子图元重新编号。可选 `behind` 将外壳排在同级状态图元之前，省略则保留原层次。拒绝源事件、动态子图元、控件、图库参数和其他动态链接。另用 `move_object` 对齐独立的状态、文字和模式层。
- `{"op":"delete_object","picture":"P_MAIN","object":104}` 连子树及其特殊控件的 DTX 记录一起删除，结果分别列出数量。先确认不是状态或点击层，核对副本的事件目标和剩余绑定。
- `clone_object` 复制子对象、链接和事件，结果行 `cloned 101 as 201` 给出新 ID（子对象用紧邻的后续 ID）；可加 `from_picture` 跨画面、`parent` 指定父级、`width/height` 改尺寸。新链接和新动作不会自动生成，克隆后另用 `set_link`/`set_event_target` 修改。`104` 特殊控件只支持同画面克隆，跨画面克隆请由用户在画面编辑器处理。
- `set_event_target` 的 `event` 可用 `left_down`、`left_click` 等名称或原事件号；只改写所选对象、指定事件下的数值赋值动作，不支持对话框动作。改打开画面动作用 `set_popup_target`（`picture`、数字 `object`、`event`、`from` 旧目标、`target` 已存在的新目标）。
- 画面级增删改名、复制移动、画面组和启动画面也在 `pic edit` 的 `ops`：`new_picture`（`name`、`kind: popup|main`、`width`、`height`，可选 `group/position/background/comment`）、`delete_picture`、`rename_picture`、`copy_picture`、`move_picture`、`add_group`/`delete_group`/`rename_group`、`set_startup`、`set_order`。

## 5. 原图与副本同工况复核

```powershell
& $snet pic preview CS01 --picture Data63/P_MAIN --scenarios cases.json --out cases.html --output json
& $snet pic preview CS02 --picture Data63/P_MAIN --scenarios cases.json --output json
& $snet pic render CS01\Data63\pic\P_MAIN.pic CS01.svg --output json
& $snet pic render CS02\Data63\pic\P_MAIN.pic CS02.svg --output json
& $snet pic diff CS01 CS02 --picture Data63/P_MAIN --out changes.html --output json
```

`cases.json` 的每项是一个独立假设场景（最多 32 个场景、每场景 256 个有限数值），点名写单点链接的完整表达式：

```json
{"scenarios":[{"name":"A","points":{"M.AV":0}},{"name":"B","points":{"M.AV":1}},{"name":"缺值","points":{}}]}
```

- `pic preview` 每个场景都从源图独立计算；检查 `applied`、`unknown`、`limitations`、`placeholders`。未给点值、映射表不匹配、脚本、复杂表达式等保留设计属性，不代表正常或零；预览不执行事件、不加载外部图库，也不是现场采样或厂商运行效果（`simulated: true`、`measured: false`、`live_verified: false`）。原图与副本使用同一份 `cases.json` 和同一组 `--point` 假设再对比。
- `pic diff` 按唯一实例 ID 比较基线与副本的同一画面键，查看 `counts`（`added/removed/modified/ambiguous`）和 `changes`；缺失或重复 ID 标为歧义，不按名称猜配。可选 `--out` 生成并排 HTML，须是工程外新文件。
- 改完画面先复查 `pic props` 的事件/动作和 `pic render` 的外观，再用 `pic scene`/`context` 核对链接、事件、控件未发生意外变化；静态预览不验证现场运行、外部图库内容或厂商存盘兼容性。副本的通用文件、校验和与回归验收见 [validation.md](validation.md)，批量交付见 [batch.md](batch.md)；最后由用户在编辑器里独立核对副本，不自动重启任何服务。
