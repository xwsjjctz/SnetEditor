//! SF 写值会话：持有绑定在 UDP 46601 的套接字，按"建链 → 数据帧 → 回执"收发。
//!
//! 报文构造与回执解析是纯函数，留在 [`snet_protocol::sf_write`]；这里只有收发。
//! 从 `snet-protocol` 挪到本 crate，是为了让协议 crate 保持"不含 socket"——
//! 能向控制器发写报文的代码只存在于显式开启写能力的进程里。

use snet_protocol::sf_write::{
    build_control, build_force_refresh, build_value_write, parse_reply, SfReply,
    ATTR_CURRENT_VALUE, CMD_CONNECT, CMD_CONNECT_ACK, CMD_CONNECT_DONE, DEFAULT_CONN_ID, DTYPE_TAG,
    MAX_WRITE_INDEX, SF_MASTER_PORT, SF_SLAVE_PORT, STATPDO_CMD,
};
use snet_protocol::{Error, Result};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;

/// 一个写值会话：持有绑定在 46601 的 UDP 套接字。
pub struct SfWriter {
    socket: UdpSocket,
    target: SocketAddr,
    project_id: u64,
    conn_id: u16,
    seq: u32,
    timeout: Duration,
    connected: bool,
}

impl SfWriter {
    /// 绑定本机 UDP 46601。`src_ip` 必须是落在控制器认可的网段里的地址
    /// （现场为 `192.0.2.0/24`）。
    pub fn bind(src_ip: Ipv4Addr) -> Result<Self> {
        Self::bind_with_timeout(src_ip, Duration::from_millis(1200))
    }

    pub fn bind_with_timeout(src_ip: Ipv4Addr, timeout: Duration) -> Result<Self> {
        let socket = UdpSocket::bind((src_ip, SF_MASTER_PORT)).map_err(|error| {
            Error::InvalidArgument(format!(
                "绑定 {src_ip}:{SF_MASTER_PORT} 失败（UWin 运行时会占用该端口）：{error}"
            ))
        })?;
        socket.set_read_timeout(Some(timeout))?;
        Ok(Self {
            socket,
            target: SocketAddr::from((Ipv4Addr::UNSPECIFIED, SF_SLAVE_PORT)),
            project_id: 0,
            conn_id: DEFAULT_CONN_ID,
            seq: 0,
            timeout,
            connected: false,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }

    pub fn conn_id(&self) -> u16 {
        self.conn_id
    }

    /// 建链：cmd=1 用 connID 0 申请，cmd=2/3 用本端提议的会话号。
    pub fn connect(&mut self, target: SocketAddrV4, project_id: u64) -> Result<u16> {
        self.target = SocketAddr::V4(target);
        self.project_id = project_id;
        self.seq = 0;

        // cmd=1 必须带 connID 0；从站回 0。之后由主站指定会话号。
        self.exchange(&build_control(project_id, CMD_CONNECT, 0), CMD_CONNECT)?;
        let proposed = self.conn_id.max(1);
        self.exchange(
            &build_control(project_id, CMD_CONNECT_ACK, proposed),
            CMD_CONNECT_ACK,
        )?;
        let reply = self.exchange(
            &build_control(project_id, CMD_CONNECT_DONE, proposed),
            CMD_CONNECT_DONE,
        )?;
        self.conn_id = reply.conn_id;
        self.connected = true;
        Ok(self.conn_id)
    }

    /// 写一个点的当前值。`index` 是已核对的点表 packed_index。
    pub fn write_value(&mut self, index: u16, value: f32) -> Result<SfReply> {
        self.write_value_with_attr(index, value, ATTR_CURRENT_VALUE)
    }

    pub fn write_value_with_attr(&mut self, index: u16, value: f32, attr: u16) -> Result<SfReply> {
        if index > MAX_WRITE_INDEX {
            return Err(Error::InvalidArgument(format!(
                "索引 {index} 超过协议上限 0x{MAX_WRITE_INDEX:04X}（要填 packed_index，不是 InfoID）"
            )));
        }
        if !self.connected {
            return Err(Error::InvalidArgument(
                "SF 会话未建立，先调用 connect".into(),
            ));
        }
        self.seq = self.seq.wrapping_add(1);
        let frame = build_value_write(self.project_id, index, value, attr, self.seq, self.conn_id);
        let reply = self.exchange(&frame, STATPDO_CMD)?;
        if reply.dtype != DTYPE_TAG {
            return Err(Error::InvalidArgument(format!(
                "回执 dtype={} 与请求的 Tag(1) 不一致",
                reply.dtype
            )));
        }
        Ok(reply)
    }

    /// 发一帧强制保持报文（与写值帧配合使用；普通写值不需要）。
    pub fn refresh_force(&mut self, controller_ordinal: u8) -> Result<SfReply> {
        self.seq = self.seq.wrapping_add(1);
        let frame =
            build_force_refresh(self.project_id, controller_ordinal, self.seq, self.conn_id);
        self.exchange(&frame, STATPDO_CMD)
    }

    fn exchange(&self, frame: &[u8], expect_cmd: u8) -> Result<SfReply> {
        self.socket.send_to(frame, self.target)?;
        let mut buffer = [0u8; 2048];
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            match self.socket.recv_from(&mut buffer) {
                Ok((len, from)) => {
                    if from.ip() != self.target.ip() {
                        continue; // 另一台的组播/回执，忽略
                    }
                    let Some(reply) = parse_reply(&buffer[..len], self.project_id) else {
                        continue;
                    };
                    if reply.cmd != expect_cmd {
                        return Err(Error::InvalidArgument(format!(
                            "回执 cmd={} 期望 {expect_cmd}（status={} {}）",
                            reply.cmd,
                            reply.status,
                            reply.status_text()
                        )));
                    }
                    if !reply.is_ok() {
                        return Err(Error::InvalidArgument(format!(
                            "控制器返回 status={}（{}）",
                            reply.status,
                            reply.status_text()
                        )));
                    }
                    return Ok(reply);
                }
                Err(error) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(Error::InvalidArgument(format!("等待回执超时：{error}")));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT_ID: u64 = 0x0123_4567_89AB_CDEF;

    /// 超过协议上限的索引在发送前就被拒绝。用临时端口的套接字构造会话，
    /// 不绑定 46601，也不会发出任何报文。
    #[test]
    fn index_above_firmware_limit_is_rejected_before_sending() {
        let mut writer = SfWriter {
            socket: UdpSocket::bind(("127.0.0.1", 0)).unwrap(),
            target: SocketAddr::from((Ipv4Addr::LOCALHOST, SF_SLAVE_PORT)),
            project_id: PROJECT_ID,
            conn_id: 1,
            seq: 0,
            timeout: Duration::from_millis(10),
            connected: true,
        };
        let error = writer.write_value(MAX_WRITE_INDEX + 1, 1.0).unwrap_err();
        assert!(error.to_string().contains("packed_index"));
    }

    #[test]
    fn writing_before_connect_is_refused() {
        let mut writer = SfWriter {
            socket: UdpSocket::bind(("127.0.0.1", 0)).unwrap(),
            target: SocketAddr::from((Ipv4Addr::LOCALHOST, SF_SLAVE_PORT)),
            project_id: PROJECT_ID,
            conn_id: 1,
            seq: 0,
            timeout: Duration::from_millis(10),
            connected: false,
        };
        let error = writer.write_value(15, 1.0).unwrap_err();
        assert!(error.to_string().contains("connect"));
        assert_eq!(
            writer.seq, 0,
            "a refused write must not consume a sequence number"
        );
    }
}
