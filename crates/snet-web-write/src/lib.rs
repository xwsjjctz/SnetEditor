//! 写值服务：把「已验证的 SF 写值通道」包成一个可审计的 HTTP 接口。
//!
//! 与只读控制台的关系：
//!
//! * 只读取数完全复用 [`snet_web`]（组播 + SQLite + 只读 API），本 crate 不改它；
//! * 写能力只存在于本进程，且必须**三重显式开启**：
//!   1. 进程启动时带 `--enable-write`；
//!   2. 配置里给出了 `--controller`、`--project-id` 与 `--src-ip`（见 [`write_gate`]）；
//!   3. 要写的点在 `--allow` 白名单里，且每次请求都要带匹配的 `confirm`。
//!
//! 现场约束（决定性）：控制器把回执**硬编码发回 UDP 46601**，所以本进程必须
//! 独占 46601 —— 同一台机器上不能同时运行 UWin。推荐把本服务部署在第二台
//! 操作站（任意 `192.0.2.x` 地址），UWin 留在第一台。

pub mod routes;
pub mod session;
pub mod writer;

pub use routes::{build_write_router, PointView, WriteBody, WriteResult, WriteState};
pub use session::SfWriter;
pub use writer::{
    parse_allow, write_gate, write_token, AllowedPoint, AuditLine, WriteError, WriteService,
    WriteTarget, WriterOptions,
};
