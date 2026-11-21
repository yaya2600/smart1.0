//! KCP 段头编解码。
//!
//! 线格式固定小端，总长 24 字节，后面直接跟载荷：
//!
//! ```text
//! 0   conv  u32  连接号，由会话标识派生
//! 4   cmd   u8   81=push 82=ack 83=wask 84=wins
//! 5   frg   u8   分片号；未分片为 0
//! 6   wnd   u16  接收端剩余窗口（段数）
//! 8   ts    u32  发送时刻（毫秒，相对会话起点）
//! 12  sn    u32  段序号
//! 16  una   u32  对端尚未确认的最小序号
//! 20  len   u32  载荷长度
//! 24  payload
//! ```
//!
//! 这里只做字节与结构体的互转和范围校验：不排队、不重传、不看时钟，
//! 便于 agent 与 teamserver 两侧共用同一套单测。

use std::fmt;

use super::KCP_MSS_BYTES;

/// 段头固定长度，单位字节。
pub const KCP_SEGMENT_HEADER_LEN: usize = 24;

/// 段命令字。线上取值与 KCP 参考实现一致，抓包时可对照公开文档解读。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KcpCommand {
    /// 81：数据段，携带用户字节。
    Push,
    /// 82：确认段，`sn` 是被确认的序号，载荷为空。
    Ack,
    /// 83：窗口探测段，对端窗口为 0 时用来要一次窗口通告。
    WindowAsk,
    /// 84：窗口大小通告段，载荷为空。
    WindowSize,
}

impl KcpCommand {
    /// 线上命令字取值。
    pub const fn to_wire(self) -> u8 {
        match self {
            Self::Push => 81,
            Self::Ack => 82,
            Self::WindowAsk => 83,
            Self::WindowSize => 84,
        }
    }

    /// 从线上命令字解析；未知取值返回 `None`，由调用方按协议错误丢包。
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            81 => Some(Self::Push),
            82 => Some(Self::Ack),
            83 => Some(Self::WindowAsk),
            84 => Some(Self::WindowSize),
            _ => None,
        }
    }
}

/// 已解析的 KCP 段头。
///
/// 载荷长度不放进结构体：它已经体现在 [`KcpSegment::decode`] 返回的切片
/// 长度里，存两份迟早会不一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KcpSegment {
    /// 连接号，收发两侧必须一致。
    pub conv: u32,
    /// 段类型。
    pub cmd: KcpCommand,
    /// 分片号：一次用户写入被切成多段时从大到小编号，未分片为 0。
    pub frg: u8,
    /// 发送端当前可接收的窗口，单位段。
    pub wnd: u16,
    /// 发送时刻，单位毫秒。
    pub ts: u32,
    /// 段序号，同一连接内单调递增。
    pub sn: u32,
    /// 发送端尚未收到确认的最小序号。
    pub una: u32,
}

impl KcpSegment {
    /// 把段头与载荷追加到 `out`。
    ///
    /// 载荷超过 [`KCP_MSS_BYTES`] 时返回错误而不是悄悄截断：截断后的流
    /// 在对端看来是合法数据，坏在应用层，比发送端直接报错难查得多。
    pub fn encode(&self, payload: &[u8], out: &mut Vec<u8>) -> Result<(), KcpSegmentError> {
        if payload.len() > KCP_MSS_BYTES {
            return Err(KcpSegmentError::PayloadTooLarge { actual: payload.len() });
        }
        // 上面已排除超限，`u32` 转换不可能失败；改用 `as` 会掩盖将来的上限放宽。
        let len = u32::try_from(payload.len())
            .map_err(|_| KcpSegmentError::PayloadTooLarge { actual: payload.len() })?;

        out.reserve(KCP_SEGMENT_HEADER_LEN + payload.len());
        out.extend_from_slice(&self.conv.to_le_bytes());
        out.push(self.cmd.to_wire());
        out.push(self.frg);
        out.extend_from_slice(&self.wnd.to_le_bytes());
        out.extend_from_slice(&self.ts.to_le_bytes());
        out.extend_from_slice(&self.sn.to_le_bytes());
        out.extend_from_slice(&self.una.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(payload);
        Ok(())
    }

    /// 从缓冲区头部解析一个段，返回段头与载荷切片。
    ///
    /// 载荷切片只覆盖 `len` 声明的字节；缓冲区尾部多余字节原样留给调用方，
    /// 便于将来在一个数据报里并排多个段。
    pub fn decode(buf: &[u8]) -> Result<(Self, &[u8]), KcpSegmentError> {
        if buf.len() < KCP_SEGMENT_HEADER_LEN {
            return Err(KcpSegmentError::TooShort { actual: buf.len() });
        }

        let cmd_raw = buf[4];
        let cmd = KcpCommand::from_wire(cmd_raw).ok_or(KcpSegmentError::UnknownCommand(cmd_raw))?;
        let len_raw = read_u32(buf, 20);
        let declared = usize::try_from(len_raw).unwrap_or(usize::MAX);
        if declared > KCP_MSS_BYTES {
            return Err(KcpSegmentError::PayloadTooLarge { actual: declared });
        }
        let available = buf.len() - KCP_SEGMENT_HEADER_LEN;
        if declared > available {
            return Err(KcpSegmentError::TruncatedPayload { declared, actual: available });
        }

        let header = Self {
            conv: read_u32(buf, 0),
            cmd,
            frg: buf[5],
            wnd: u16::from_le_bytes([buf[6], buf[7]]),
            ts: read_u32(buf, 8),
            sn: read_u32(buf, 12),
            una: read_u32(buf, 16),
        };
        let payload = &buf[KCP_SEGMENT_HEADER_LEN..KCP_SEGMENT_HEADER_LEN + declared];
        Ok((header, payload))
    }
}

/// 读一个小端 `u32`。
///
/// 调用点都在「已经校验过 24 字节头」之后，偏移固定，不会越界。
fn read_u32(buf: &[u8], offset: usize) -> u32 {
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&buf[offset..offset + 4]);
    u32::from_le_bytes(bytes)
}

/// 解析或编码段时的错误。
///
/// 全部是「本端或链路送来了坏字节」，调用方应当丢包并计一次协议错误，
/// 不要重试同一份缓冲区。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KcpSegmentError {
    /// 缓冲区连一个段头都装不下。
    TooShort {
        /// 实际收到的字节数。
        actual: usize,
    },
    /// 命令字不是 81..=84。
    UnknownCommand(u8),
    /// 载荷超过 [`KCP_MSS_BYTES`]。
    PayloadTooLarge {
        /// 实际（或声明）长度。
        actual: usize,
    },
    /// 段头声明的载荷长度超过缓冲区剩余字节。
    TruncatedPayload {
        /// 段头里写的载荷长度。
        declared: usize,
        /// 缓冲区里真正剩下的字节数。
        actual: usize,
    },
}

impl fmt::Display for KcpSegmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { actual } => {
                write!(f, "kcp segment too short: {actual} < {KCP_SEGMENT_HEADER_LEN}")
            }
            Self::UnknownCommand(value) => write!(f, "unknown kcp command: {value}"),
            Self::PayloadTooLarge { actual } => {
                write!(f, "kcp payload too large: {actual} > {KCP_MSS_BYTES}")
            }
            Self::TruncatedPayload { declared, actual } => {
                write!(f, "kcp payload truncated: declared {declared}, available {actual}")
            }
        }
    }
}

impl std::error::Error for KcpSegmentError {}
