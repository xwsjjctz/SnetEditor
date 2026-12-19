# HMI 后端设计（`snet-hmi`，`/api/v2`）

本文说明供独立 WebUI 使用的 HMI 后端设计。工程接口与权限见[接口说明](api/README.md)。
部署时分别核对 `/api/v2`、只读接口 `/api/snet/*` 与写值服务 `/api/write/*` 的启用条件。

## 1. 总体结构

```
组播接收 (snet-collect) ──批次──▶ 持久化 worker (snet-store, SQLite)
                          └─tap─▶ snet-hmi::live  ──▶ 事件总线 (broadcast) ──▶ /api/v2/ws 推送
工程目录 ──▶ tags（位号注册表） ──▶ alarms / ops / history / pictures
SF 写值 (snet-web-write::WriteService) ◀── ops（经 PointWriter 接口，默认关闭）
```

- 新 crate `crates/snet-hmi`：领域逻辑 + axum 路由，挂在 `snet web` 的 `/api/v2` 下（`--project` / `project` 给了才启用）。
- **客户端-服务端**：WebUI通过 HTTP + WebSocket 连 `snet web`，可多台、可远程；接收（UDP 46286 独占）只在服务端。
- `/api/v2` 自带认证（会话令牌），不经 v1 的读令牌中间层；v1 读令牌在 v2 里只换成 `viewer` 身份。
- 数据库：与 v1 同一个 SQLite；每个模块自建表（`CREATE TABLE IF NOT EXISTS`，前缀 `hmi_<模块>_`），由 `snet_hmi::migrate` 依次调用。

## 2. 模块与归属（并行开发的边界）

| 模块 | 文件 | 职责 | 依赖（只经 `core` 的类型/接口） |
|---|---|---|---|
| core | `core.rs` `state.rs` `lib.rs` | 共享类型、接口、错误、事件总线、状态装配、路由合并 | — |
| tags | `tags.rs` | 从工程建位号注册表；`/tags` | core |
| live | `live.rs` | 订阅接收 tap，维护按位号的实时值；`/live`、`/ws` 推送 | core, tags 的注册表 |
| auth | `auth.rs` | 用户/角色/会话/审计；实现 `Authenticator`、`AuditSink`；`/auth/*` `/users` `/audit` | core |
| alarms | `alarms.rs` | 报警配置、报警引擎、当前/历史报警、确认/搁置/切除（本地）；`/alarms/*` | core（`LiveSource`、`AuditSink`） |
| ops | `ops.rs` | 面板模型、操作准备/确认/执行、脉冲、单点写、强制；`/faceplates` `/ops/*` | core（`PointWriter`、`AuditSink`、`LiveSource`） |
| history | `history.rs` | 自有历史 + 厂商 `.hdb`、区间统计、趋势组；厂商操作/系统事件；`/history` `/trends/*` `/events` | core |
| pictures | `pictures.rs` | 画面清单、画面模型 JSON、动态属性求值、按钮动作解析成操作草稿；`/pictures/*` | core（`LiveSource`、`SymbolResolver`） |

**模块之间不直接引用对方的类型**，只用 `core` 里的接口：`LiveSource`、`Authenticator`、`AuditSink`、`PointWriter`、
`SymbolResolver`、`HmiEvent`。各模块的 `start(...)` 签名、`routes()`、`migrate()` 由骨架固定，实现方不改签名。

## 3. 共享类型（`core.rs`）

- `TagId { station, index }`（站号 + packed_index）；`Tag`（位号、注释、单位、值类型、量程、I/O 链接、点组、报警配置摘要）；
  `TagRegistry`（按位号不区分大小写、按 `TagId` 查）。
- `LiveValue { value, quality, alarm_word, updated_at, stale, source }`；`quality`/`alarm_word` 是**原始字**，不替用户解释。
- `HmiEvent`（`values` / `alarm` / `operation` / `audit` / `system`），经 `EventBus = broadcast::Sender<HmiEvent>` 发布。
- 认证：`Capability`、`Principal`（用户、角色、能力集、来源：会话 / 读令牌 / 本机匿名）；`Principal` 是 axum 提取器，
  经状态里的 `Authenticator` 校验 `Authorization: Bearer <token>` 或 `?token=`（给 WebSocket）。
- `AuditEntry` + `AuditSink`；`PointWriter`（`enabled/write/force/release`，按 `TagId`）；`SymbolResolver`（`S0_x_n.PIN` → 位号）；
  `OpRequest`（画面动作 → 操作草稿）。
- `ApiError { status, code, message }` → `{"error": {"code", "message"}}`。

## 4. 认证与权限（auth）

- 能力：`view`、`picture.operate`、`setpoint`（PID 设定/输出/手自动/参数）、`drive`（启停/开关）、`point.write`、`point.force`、
  `alarm.ack`、`alarm.shelve`、`alarm.suppress`、`user.admin`、`audit.read`。
- 角色（固定表，第一阶段不可自定义）：
  `viewer {view}`；`operator {view, picture.operate, setpoint, drive, alarm.ack, alarm.shelve}`；
  `engineer {operator + point.write, alarm.suppress, audit.read, engineering}`；`sysadmin {engineer + point.force}`；
  `useradmin {view, user.admin, audit.read}`（只管用户，没有工艺权限）；`auditor {view, audit.read}`。
- 区域（对应厂商“特征量”）：第一阶段只留字段（默认 `*`），不做匹配。
- 口令：PBKDF2-HMAC-SHA256（`ring`，≥ 600 000 次，随机盐）；会话令牌 32 字节随机数，库里只存 SHA-256；
  空闲超时（默认 30 min）+ 绝对超时（默认 12 h）；连续 5 次错误锁 15 min。
- 首个管理员：没有任何用户时，`SNET_HMI_BOOTSTRAP_ADMIN=用户名:口令` 启动时建 `sysadmin`+`useradmin`；
  或 `POST /auth/bootstrap`（只在没有用户、且服务只监听回环地址时可用）。
- 只读兼容：配置了 v1 读令牌时，带该令牌 = `viewer`；只监听回环且没有读令牌时，不带令牌 = `viewer`（与 v1 一致）。
  **任何写操作都要真实会话。**
- 审计表 `hmi_audit`：时间、用户、动作、目标、旧值/新值/明细（JSON）、确认级别、结果；写操作、登录/登出/失败、用户变更、
  报警确认/搁置/切除都记。

## 5. 位号与实时值（tags / live）

- 注册表来自 `parse_project_directory`（点表）+ `alarm_config`（报警摘要）+ 点组（dgrp）；只读，启动时建一次。
- live 订阅 `snet-collect` 的批次广播（tap），把 RDB 当前值块和状态块（质量 / 报警）按 `(station, index)` 并入内存表；
  超过接收器 `stale_after_seconds` 未更新标 `stale`。
- `GET /tags?q=&group=&limit=`、`GET /tags/{name}`、`GET /live?tags=A,B`（缺省 = 全部）。
- `GET /ws`（WebSocket）：客户端发 `{"subscribe": ["TAG", ...]}` / `{"unsubscribe": [...]}`；服务端先回一次快照，之后按
  250 ms 合并推送 `{"type":"values", ...}`；`alarm` / `operation` / `audit` 事件对所有已认证连接推送（按能力过滤审计）。

## 6. 报警（alarms）

- 配置：`alarm.db`（`snet_protocol::alarm_config`）。
- 计算路径：控制器上报“运行功能位 0”=1 时用组播状态字（`0x01 变差/0x02 LL/0x04 L/0x08 H/0x10 HH/0x20 数开/0x40 数关`）比新旧位产生事件；
  否则按 `alarm.db` 限值与死区在本机算（高类 `值>限` 置位、`值<限−死区` 清位，低类对称；变差 `|Δ|>|DT|×0.5`）。
  拿不到控制器标志时按“控制器计算”处理并在 `/alarms/status` 说明。
- 状态：`active`（未确认/已确认）、`returned`（已恢复未确认）、`shelved`（搁置到期自动恢复）、`suppressed`（切除）、`out_of_service`（停用）。
  **确认/搁置/切除/停用只在本系统内生效**（厂商这些动作也不下发控制器），不影响厂商操作站。
- `GET /alarms/active`、`GET /alarms/history?from&to&tag`、`GET /alarms/config?tag`、`GET /alarms/status`、
  `POST /alarms/{id}/ack`、`POST /alarms/ack` `{ids}`、`POST /alarms/shelve` `{tag, minutes, reason}`、
  `POST /alarms/suppress` / `unsuppress` `{tag, reason}`。历史表 `hmi_alarm_event`。

## 7. 操作（ops）

- 面板清单来自 `snet_apu::faceplate::enumerate`；`GET /faceplates?kind=&q=`、`GET /faceplates/{key}`（引脚绑定 + 当前值 + 可用操作）。
  `key` = 弹窗符号 `S0_<程序号hex>_<块号>`。
- **两段式**：`POST /ops/prepare {target, operation, value}` → 校验能力、量程、写能力开关，返回 `{op_id, summary, confirm, expires_at}`；
  `POST /ops/{op_id}/commit {reenter?}` 才真正写。确认级别：`ack`（PID 设定/输出/手自动/参数、启停）；
  `reenter`（单点写、强制：再输一次值，必须一致）。op 60 s 过期、只能提交一次、只能由创建者提交。
- 执行：每步经 `PointWriter`；脉冲（置 1 → 等 → 置 0）在服务端按步骤执行，第二步失败要报警式上报并审计；同一目标同时只允许一个操作在执行。
- `POST /ops/point-write`（`point.write`，经两段式）、`POST /ops/force` / `release`（`point.force`）。
- 写能力关闭（没开 `--enable-write` 等）时，`prepare` 返回 503 `writes_disabled`；**不绕过** `WriteService` 自己的白名单/量程门。
- `GET /ops/recent`。表 `hmi_op`。实现 `SymbolResolver` 给 pictures 用。

## 8. 历史、趋势、事件（history）

- `GET /history?tags&from&to&step&mode&fill&source=snet|vendor`：`vendor` 读工程的 `.hdb`（`query_grid` / `aggregate`，与 CLI 同语义），
  `snet` 读 v1 的 SQLite 历史；默认 `vendor` 有就用、否则 `snet`。行数上限（默认 50 000/位号，与厂商趋势一致）。
- 趋势组：`GET/POST/PUT/DELETE /trends/groups`（命名的笔组：位号、颜色、Y 轴范围），表 `hmi_trend_group`，按用户存。
- `GET /events?kind=op|sys&from&to&grep&limit`：厂商 `OP_/SY_` 事件（`snet_protocol::events`）。

## 9. 画面（pictures）

- `GET /pictures`：画面工程（主画面/弹窗、尺寸、分组、启动画面）。
- `GET /pictures/{name}`：画面模型 JSON（图元树、几何、静态属性、`.dtx` 控件、动态连接已类型化、事件动作已类型化、
  图库实例展开），给前端渲染；静态部分可缓存（带 `etag`）。
- `GET /pictures/{name}/state?lang=`：用实时值求每个动态连接的结果（表达式 / 线性 / 查表 / 格式），只返回动态属性。
  脚本类链接按“简单表达式超集”求值，求不了的标 `unsupported`。
- `POST /pictures/{name}/objects/{id}/resolve {event}`：把该事件的动作解析成 `OpRequest` 草稿列表（赋值目标解析成位号，
  `S0_x_n.PIN` 经 `SymbolResolver`；打开/关闭画面等返回 `navigate` 指令），**不执行**——前端拿草稿走 `/ops/prepare`。

## 10. 安全底线

- 默认只读；写要同时满足：服务端写能力开启（沿用写值服务的开关、目标、工程 ID、源地址、`SNET_WRITE_TOKEN`）、会话有能力、两段式确认、审计成功落库。
- 所有写都经 `PointWriter`（底层 `WriteService` 白名单 + 量程门）；ops 不直接拼报文。
- 不在后端实现任何“自动写”；规则/脚本类自动动作不在本阶段。
- 入库测试只用合成数据；读本机工程的验证用 `#[ignore]` + 环境变量。

## 11. 不在本阶段

报表、配方、脚本引擎、OPC/Modbus、关系库导出、区域（特征量）匹配、自定义角色、WebUI。
