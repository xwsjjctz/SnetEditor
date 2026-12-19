# SNet 写值服务（`snet-write`）

本服务提供带鉴权的 HTTP API，可独立运行或挂载到 snet web。前端独立部署。

```
crates/snet-web-write/      ← 新 crate，产出 target/{debug,release}/snet-write.exe
  src/writer.rs             ← 独占 UDP 46601 的写线程 + 审计
  src/routes.rs             ← /api/write/*
  src/session.rs            ← SfWriter：绑定 UDP 46601 的建链 / 写值 / 回执会话
crates/snet-protocol/src/sf_write.rs
                            ← SF 写值帧（纯函数、不含 socket），使用固定输入进行单元测试
```

## 1. 点索引和会话约束

1. 记录 `+0x00` 使用点的 **packed_index**。从目标工程核对，不能用 InfoID 或物理通道公式代替。
2. 数据帧应保持建链时约定的连接标识。
3. 本服务独占本机 UDP 46601。同一主机有其他客户端占用该端口时，请先协调。

响应状态、组播点值和物理测量代表不同的证据。收到回执不能证明设备已动作，读回相同的值也不能证明是本次操作造成的。

## 2. 部署位置

部署前核对接收端口与写值端口的占用。不同进程可能分别占用两个端口。
不要为释放端口自行关闭正在运行的操作站或采集服务。

## 3. 启动

```bat
set SNET_WRITE_TOKEN=换成很长的随机串

snet-write.exe --project C:\DCS\CS02 --interface-address 192.0.2.240 ^
  --listen 0.0.0.0:8899 ^
  --src-ip 192.0.2.241 ^
  --controller 198.51.100.4 ^
  --project-id 0x0123456789ABCDEF ^
  --allow 15:AO0015:0:100 ^
  --audit snet-write-audit.jsonl ^
  --enable-write
```

* `--project` 给工程目录（量程与通道标签从它推导）；`--interface-address` 是接收用的本机 DCS 网卡地址；
  多接收器/自定义组播可用可重复的 `--connector "id=...;interface=...;groups=...;bind=..."`；
* `--allow index:位号:下限:上限` 可重复，带真实量程，优先级最高；
* `--allow-ao`（`snet web --enable-write`）：把工程推导（含 `--io-module`/`--io-label` 覆盖）后
  **所有 AO 输出模件**（`signal` 以 `AO` 开头）的有位号通道批量加入白名单。
  此选项假设 `index = module*16+channel`、量程 `0..100`，不会验证实际点表是否满足这两个条件。
  未逐点核实前不要启用。显式 `--allow` 里已出现
  的 index 不会被覆盖；两者可叠加。`--allow` 与 `--allow-ao` 都为空才等于谁都不能写；
* 不加 `--enable-write`（或缺 `--controller`/`--project-id`/`--src-ip`）→ 进程仍可启动，
  但所有写请求返回 403；
* 没有 `SNET_WRITE_TOKEN` 直接拒绝启动（写服务不允许无鉴权）；
* `--probe` 只建链不发数据帧，用来单独验证网络。

## 4. 安全设计

| 层 | 机制 |
|---|---|
| 令牌 | 必须设置 `SNET_WRITE_TOKEN`，全程 Bearer 校验 |
| 点位 | 只有 `--allow` 白名单里的点可写 |
| 量程 | 值必须落在这条白名单的 `[min,max]` 内 |
| 二次确认 | 请求体 `confirm` 必须等于 `index` |
| 节流 | 两次写之间至少 800 ms（`--min-interval-ms`）|
| 串行 | 所有写在一个线程里排队，永不会并发 |
| 审计 | 每次写（含失败）追加一行 JSONL：时间/控制器/源 IP/点/值/目标 mA/结果/status/耗时 |

## 5. 接口

```http
GET  /api/write/points      → {"enabled":bool,"points":[{index,tag,min,max,unit,value,expected_milli_amps,observed_at}]}
POST /api/write/value       → {"index":15,"value":50,"confirm":15}
GET  /api/write/audit       → 最近 50 行审计
```

返回：

```json
{"ok":true,"index":15,"value":50.0,"expected_milli_amps":12.0,
 "status":0,"conn_id":1,"seq":3,"error":null}
```

## 6. 保持与释放

`/api/write/value` 对应单次请求。保持期间，服务会重复提交指定值。
`/api/write/release` 和保持到期都会停止后续提交。停止提交不会自动恢复先前数值。
其他写入来源和控制程序仍可能改变点值。审计日志只在本地保存。

## 7. 在 snet web 中挂载写值 API

```bat
set SNET_READ_TOKEN=<令牌>
set SNET_WRITE_TOKEN=<同一个令牌>

snet web --project C:\DCS\CS02 --interface-address 192.0.2.240 --listen 0.0.0.0:8900 ^
  --enable-write --controller 198.51.100.4 ^
  --project-id 0x0123456789ABCDEF --src-ip 192.0.2.241 ^
  --allow-ao --audit audit.jsonl
```

`--allow-ao` 会把工程推导（或 `--io-module` / `--io-label` 覆盖）后所有 AO 模件的已接线 AO 通道设为可写；
需要给某个点更贴合的量程时，再额外 `--allow index:位号:下限:上限` 覆盖它。
