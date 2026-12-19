# SNet 只读接收兼容性检查

先确定缺失的是报文、可解析的数据块，还是工程关联。三者分别需要不同的证据。
本页使用本项目的配置和合成回归，不提供现场抓包、地址或工程标识。

## 从已有文件开始

将 `sample.snetcap` 替换为本机获准查看的文件。下面两条命令只读，回放不带 `--persist`。

```powershell
snet capture summary sample.snetcap --output json
snet replay sample.snetcap --output json
```

| 看到的现象 | 下一步 |
|---|---|
| 时间窗口不覆盖故障 | 对照首末时间、时区和事件时刻。保留“未观测”结论 |
| 有状态帧，缺少数据 | 分开看状态组与数据组、发送端和报文类别。显式配置组列表时核对是否漏组 |
| 有报文，解析失败 | 核对错误统计、长度和格式支持范围，不以失败样本替代有效读数 |
| 有点值，缺位号或单位 | 先核对站号、工程身份和数据库版本。存在多份候选时用 `project match` 交叉检查 |
| 两路来源同一时刻都有值 | 分开核对来源与覆盖，再检查去重条件。不能据发送顺序推断主备 |

`capture summary` 的时间为 Unix 毫秒。帧工程标识和控制器自报标识分别查看
`project_id`、`controller_project_id`。无法确认的标识保持为空。
站号按报文头解释，不能从发送端地址末段或工程名称推导。

## 没有历史抓包时怎样复查

```powershell
cargo test --locked -p snet-collect --lib defaults_match_the_field_verified_network_layout
cargo test --locked -p snet-protocol --lib maps_every_legacy
cargo test --locked -p snet-protocol --lib rejects_malformed_legacy_lengths_and_unassigned_subtypes
cargo test --locked -p snet-store --test io_capture demo_scans_decode_identically_through_both_entry_points
```

确认每个过滤条件至少执行一项。四组检查分别验证默认接收组、旧格式当前值与质量块的映射、
不支持的子类型与错误长度、合成 I/O 在两个入口下的结果一致性。
它们不访问控制器，也不能证明实际网络收到过数据。

需要实时排查时，先按[接收诊断](snet-doctor.md)核对网卡和端口占用。
`snet web` 已经运行时优先查看现有服务。不要为测试启动第二个接收器或结束他人进程。
通道读数的判定见[通道核对](snet-check-channel.md)。
