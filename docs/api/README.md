# WebUI 工程接口

前端可以独立构建。部署时建议由同源反向代理转发 `/api/` 和 WebSocket。后端仅提供 API，不托管静态资源或首页。服务端由 `snet web` 提供，配置工程并成功启动 HMI 后挂载 `/api/v2`。当前每个服务实例绑定一个工程，客户端不能切换本机目录。多工程可分别部署服务实例，不能让它们争用同一采集端口。

[OpenAPI 3.1](openapi.json) 描述本次新增的工程路由和主要字段。嵌套的厂商数据、操作明细和报告仍按 JSON 传递，参见下方的 Rust 类型。已有运行接口见 [HMI 设计](../hmi-backend-design.md) 和 [实时推送](websocket.md)。

## 权限与资源

用 `POST /api/v2/auth/login` 提交 JSON 字段 `user`、`password`，后续 HTTP 使用 `Authorization: Bearer <token>`。通过 `GET /api/v2/auth/me` 检查权限。工程接口需要登录会话和 `engineering` 权限，授予 engineer 和 sysadmin。匿名、只读令牌、普通查看用户均不能访问。工程数据和错误信息可能包含项目细节，应限于受信任的工程人员。

以下路径均相对于 `/api/v2/engineering`。所有 POST 使用 application/json。单个请求体上限 512 KiB，最多同时运行两个文件处理或仿真任务。

| 方法 | 路径 | 结果 |
| --- | --- | --- |
| GET | /projects | 当前工程的十六进制 ID、名称、注释、保存计数和站点 |
| GET | /index | 站点、点数、面板与画面引用统计、覆盖告警 |
| GET | /trace?tag=LV01&station=0 | 位号、辅助点、硬件、转换、算法读写、面板、画面和历史组态 |
| GET | /audit?kind=pid | 支持 all、pid、valve、motor、hardware、picture、apu，返回分级问题和检查范围 |
| GET | /picture-find?tag=LV01 | 对象实例、坐标、来源和弹窗引用，可传返回的 `picture` 标识获取标注 SVG 文本 |
| GET | /capture-summary | 固定离线抓包的来源、控制器状态、版本与覆盖 |
| GET | /project-diff | 从服务端基准工程到当前工程的语义差异 |
| POST | /project-snapshot | 操作站缓存、文件修改时间与版本 |
| POST | /pid-analysis | PID 引脚、偏差、限幅、模式和参数变化 |
| POST | /motor-diagnosis | 启动、停止、反馈、故障和可选抓包对时 |
| POST | /history-plot | 多点趋势数据与操作事件 |
| POST | /history-analysis | 从历史文件计算时间网格统计、QS 变化或相邻 24 小时比较 |
| GET | /checks | 工程 ID、算法和校验检查，包含跳过项 |
| GET | /points | 默认站点（最大 rdb/base.db）的点、组、量程和报警摘要 |
| GET | /hardware | 各站 I/O 设计、通道关联、问题 |
| GET | /history | 历史配置、点目录、显示限值 |
| GET | /pictures | 画面树、分组、启动画面、顺序 |
| GET | /programs | 数据集、程序和子程序摘要、检查结果 |
| GET | /fbd?station=Data01&pou=Demo | 指定 POU 的数据、块和连线几何、引脚信息，参数需 URL 编码 |
| POST | /simulation | 离线求值，返回列、采样行、周期、未建模块等 |
| POST | /preview | 模拟一次变更，返回报告、preview_id、export_enabled |
| POST | /copies | 确认当前用户的预览，在服务器生成新目录，返回 copy_id 和报告 |

仿真示例使用合成位号。时长单位为秒，采样间隔支持 ms、s、m、t（周期）。空 watches 采用程序写入的点。最多 100000 周期、512 个观察项、100 万个采样值。结果只表示离线模型，未知值可能为 null。

```json
{"station":"Data01","form":{"seconds":"10","every":"1s","sets":"DEMO=1","ats":"2s:DEMO=0","watches":"DEMO"}}
```

## 离线副本

每次预览提交一个变更集。以下各行是独立的请求示例，实际操作需匹配工程数据。

```jsonl
{"kind":"new","name":"Demo"}
{"kind":"station","action":{"rename_project":{"name":"Copy"}}}
{"kind":"points","station":"Data01","spec":{"add_groups":["Test"]}}
{"kind":"hardware","station":"Data01","ops":[{"op":"change_board","slot":2,"board_type":1}]}
{"kind":"program","station":"Data01","spec":{"pou":"Demo","ops":[{"op":"set_input","block":1,"pin":2,"value":1}]}}
{"kind":"structure","station":"Data01","spec":{"ops":[{"op":"rename_pou","from":"A","to":"B"}]}}
{"kind":"history","steps":[{"hdb":{"op":"add_period","seconds":30}}]}
{"kind":"pictures","ops":[{"add_group":{"parent":"Root","name":"Group"}}]}
```

变更类型见 [Change](../../crates/snet-engineering/src/service.rs)。points、program、structure 采用对应 CLI 的 PointsSpec、EditSpec、StructureSpec。硬件最多 32 步。画面支持原目录级操作，也支持带 `op` 的 [pic edit 操作](../../crates/snet-engineering/src/picture_admin/actions.rs)。明文配置可查询，预览和写入需要厂商容器模板。历史步骤用 hdb 或 dl 包装。程序库用 Cfg，站点用 Data01 至 Data63。可通过 SNET_UWIN_SYSTEM 指定厂商 System 目录。

1. 默认只支持查询、仿真和预览。若需要导出，服务启动前将 `SNET_ENGINEERING_EXPORT_DIR` 设为源工程外、已存在且仅服务账户可写的目录。不要将备份放入源工程。仅使用可信工程和离线实验副本，避免同时修改源文件。
2. 预览不会改动源工程。部分多步操作会创建临时副本。每个用户名仅保留最后一次成功预览，有效期 300 秒，重启失效。
3. 人工确认报告后向 /copies 提交 `{"preview_id":"<返回的 UUID>","confirm":true}`。服务消耗预览，重新计算并核对报告摘要，记录审计。单项操作比较报告摘要。批量操作还会对源文件和临时交付包逐文件核对 SHA-256。导出失败或结果不明时先查审计动作 engineering.copy 和导出目录，重新预览后才能重试。
4. 结果位于导出根目录下的 copy_id 子目录。原工程继续使用，回滚只需放弃副本。复用原离线库按操作更新 CRC32 和 .hash。返回 verified_against_vendor=false，需在厂商工具中复核，算法改动还需编译。接口不负责替换运行工程、启动程序或写控制器。

常见错误包括 400（参数或工程校验失败）、401/403（会话或权限不足）、404（资源不存在）、409（任务繁忙或预览失效）、413/422（请求体过大或格式不符）、503（未启用导出）。Rust 客户端入口见 [SnetClient](../../crates/snet-client/src/api/engineering.rs)。

## 批量交付

把下面的请求提交给 `/preview`。同一份 JSON 可直接作为 `snet project batch CS01 --spec plan.json` 的输入，CLI 加 `--to delivery` 才写出交付包。详细步骤见[批量修改与交付](../../.agents/skills/snet/references/batch.md)。

```json
{
  "kind": "batch",
  "steps": [
    {
      "kind": "points",
      "station": "Data01",
      "spec": {
        "set_points": [
          {
            "tag": "LV01",
            "rename": "LV02"
          }
        ]
      }
    },
    {
      "kind": "pictures",
      "ops": [
        {
          "op": "set_link",
          "picture": "Main",
          "object": 42,
          "prop": 120,
          "expression": "LV02.AV"
        },
        {
          "op": "set_popup_target",
          "picture": "Main",
          "object": 42,
          "event": "left_down",
          "from": "Old",
          "target": "New"
        }
      ]
    }
  ]
}
```

- `steps` 按顺序执行 1 至 32 步，可混用 points、program、structure、pictures、hardware、history。禁止嵌套、创建新工程或在批次内管理站点。画面站优先选 Data63，历史站按目录名取第一个含历史组态的站。操作前先核实目标。
- `set_popup_target` 要求对象实例 ID、事件和原目标唯一匹配打开画面动作，且新目标画面可读。保留其他动作及未建模字段，画廊窗口、赋值动作均不在此操作范围内。
- 点表改名和删除自动收集原位号，顶层 `old_tags` 可补充。查看 `residuals` 的候选、明文偏移及扫描范围。核对 `integrity.before/after` 的哈希、CRC32 和算法编译状态。新增校验失败时 `export_blocked` 为 true。已有问题、未验证项及算法编译差异需要人工复核。
- 批量预览需要多个完整副本的临时空间。导出启用时，服务在预览有效期内保留本次生成的文件，确认后直接交付已预览的内容。源文件变化或任何一步执行失败时没有交付包。预览到期或被替换后清理临时文件，服务异常退出可能留下临时目录。
- `/copies` 的 `copy_id` 目录内包含 `backup/`、`modified/`、`变更记录.md` 和 `diff.json`。后者含步骤、文件和语义差异、校验、警告及 `manual_review` 复核清单。副本和报告仅限授权人员访问，仍需在编辑器中核对、编译。工程服务不负责上线。

## 工程索引与历史查询

CLI 和服务端共用 `snet_engineering::index::ProjectIndex`。服务端首次查询时建立索引，后续按组态文件路径、长度和修改时间判断是否重建。历史查询每次读取对应时段的日文件。客户端不能提供工程路径、抓包路径或 System 目录。多目录发现和本机版本对照保留在 CLI。

`trace`、`audit`、`picture-find` 的可选 `station` 是从零开始的站号。点表和算法按站隔离。仅含名称的画面引用可能属于多个同名点，需对照画面上下文。检查返回的 warnings 或 coverage.warnings。缺少块库或部分文件时结果可能不完整。机理或命名推断的 review 项需现场确认。

`picture-find` 指定 `picture` 时，引用和 SVG 都限定在该画面，无匹配返回 400。单独预览画面修改后，源画面目录内容变化会使导出失败，需要重新预览。

历史请求示例

```json
{"mode":"quality","station":0,"module":6,"data":"Data63","last":"30m"}
```

`points` 为位号数组，至少指定它或 `module` 之一。模式为 analyze、quality 或 compare。时间戳使用 Unix 秒，`to` 默认取最新历史文件时间，`from`、`last`、`days` 互斥，最多 366 天。均值来自等时间网格，缺口不补值。首尾时刻、变化摘要上限及输出口径见 [诊断速查](../../.agents/skills/snet/references/diagnostics.md)。

分析结果中 `last_change_time` 和 `unchanged_at_end_seconds` 分别为最后一次可确认的存储值变化时间与窗口末尾连续恒值秒数，均可为 null。同秒 QS 变化另按站、模件和不同通道汇总到 `simultaneous_module_changes`。检查 `simultaneous_scan_truncated` 了解扫描是否完整。

## 离线设备诊断

`capture-summary` 保留帧的 `project_id` 与状态中的 `controller_project_id`、`snet_address`。控制器状态独立分组，跨地址或自报工程 ID 的记录不会累计为同一控制器的角色或版本变化。

以下接口沿用工程师会话和并发限制，只返回 JSON。服务启动时可用 `SNET_ENGINEERING_BASELINE_DIR` 指定可信的基准工程目录，用 `SNET_ENGINEERING_CAPTURE` 指定单个离线抓包文件。未配置时，对应查询返回 404。客户端无法指定本机文件。抓包和操作记录可能含来源地址、操作员等信息，报告仅供授权人员使用。

- `project-snapshot` 接受 `{"station":0,"points":["LV01"]}`，空对象查询全部。每次重新读取 curinfo.db，`modified_ms` 是文件时间。应同时检查版本、读取期间是否变化及可用性。
- `history-plot` 接受 `{"points":["LV01","PV01"],"last":"30m"}`。最多 32 点、366 天，每条曲线最多 2001 个采样值。点为 [Unix 秒, 值]，null 分隔缺口。客户端应断开连线，操作事件时间为 Unix 毫秒。单文件 HTML 可由 CLI 生成。
- `pid-analysis` 和 `motor-diagnosis` 接受 `{"tag":"LV01","station":0,"last":"30m"}`。电机可加 `"use_capture":true` 对照固定抓包。按一秒网格分析，最多 24 小时。检查引脚来源、原始 QS 计数、覆盖和警告。缓存单列，缺历史且无可用时间基准时 analysis 为 null。
- 趋势及设备查询可传 `data`（如 Data63）、`station`、Unix 秒 `to` 和 `from` 或 `last`。默认以历史末尾为终点取 30 分钟，历史不可用的电机分析可回退到抓包末尾。操作记录按文本中的标识匹配，最多返回最近 2000 条，不能单凭关联推定因果。详见[设备诊断速查](../../.agents/skills/snet/references/device-diagnostics.md)。
