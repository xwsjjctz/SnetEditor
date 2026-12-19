# WebUI 实时订阅

运行数据使用 `/api/v2/ws`，由 HMI 提供，需要 view 权限。工程查询、仿真和副本操作走 HTTP。独立部署时转发 WebSocket Upgrade，使用 TLS。原生客户端使用 Bearer 头。浏览器可通过同源代理注入认证头。服务也接受 token 查询参数，避免将会话令牌写入代理日志或浏览器历史。

- 发送 `{"subscribe":["DEMO"]}`。服务返回 type 为 subscribed 的消息，tags 是接受的订阅，unknown 为未找到项。
- 新订阅中已有值的点会收到 type 为 values、snapshot 为 true 的快照。后续按约 250 ms 合并变化，values 是更新数组。按 tag 合并，未出现的点保留原状态。
- 发送 `{"unsubscribe":["DEMO"]}`，返回 unsubscribed。重连后重新订阅，重复订阅不会触发新快照。
- alarm、operation、system、audit 事件在 payload 中携带内容。audit 需要 audit.read。error 使用 message 字段。忽略未知消息类型以兼容后续版本。

服务端见 [live.rs](../../crates/snet-hmi/src/live.rs)，Rust 消息解析见 [LiveEvent](../../crates/snet-client/src/live.rs)。
