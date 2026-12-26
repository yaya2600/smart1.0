//! SmartLink Native Wire v3 控制帧：16 字节小端明文头（AAD）+ AES-256-GCM 密文。
//!
//! 线格式固定为：
//!
//! ```text
//! 0   ver        u8    固定 3
//! 1   flags      u8    bit0=方向（0 agent→server，1 server→agent），其余保留写 0
//! 2   cmd        u16   小端，帧类型（见 [`NativeCommand`]）
//! 4   agent_id   u32   小端，会话所属 agent
//! 8   seq        u64   小端，发送方向内单调递增
//! 16  ciphertext        AES-256-GCM 密文
//! ..  tag        16B   AES-256-GCM 认证标签
//! ```
//!
//! 整条 16 字节头作为 GCM AAD；nonce 由 `(方向, seq)` 确定性构造为
//! `direction(u32 LE) || seq(u64 LE)`，正好 96 bit。请求与响应使用不同方向位，
//! 因此同一 seq 下两个方向的 nonce 不会重复；调用方必须保证同一方向内
//! seq 单调递增、同一会话密钥不回绕。

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use thiserror::Error;

/// Native Wire v3 固定版本号。
pub const NATIVE_WIRE_VERSION: u8 = 3;

/// 明文头固定长度，单位字节。
pub const NATIVE_HEADER_LEN: usize = 16;

/// AES-256-GCM 认证标签长度，单位字节。
pub const NATIVE_TAG_LEN: usize = 16;

/// 一条合法控制帧的最小长度（空载荷：头 + 标签）。
pub const NATIVE_MIN_FRAME_LEN: usize = NATIVE_HEADER_LEN + NATIVE_TAG_LEN;

/// 会话密钥长度，单位字节。
const NATIVE_KEY_LEN: usize = 32;

/// 方向标志位：置位表示 server→agent 响应，清零表示 agent→server 请求。
const FLAG_SERVER_TO_AGENT: u8 = 0b0000_0001;

/// 当前版本允许的全部 flags 位；未定义位必须在解析时拒绝。
const FLAG_KNOWN_MASK: u8 = FLAG_SERVER_TO_AGENT;

/// 控制帧传输方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeDirection {
    /// agent → teamserver 请求。
    AgentToServer,
    /// teamserver → agent 响应。
    ServerToAgent,
}

impl NativeDirection {
    /// 线上方向位取值（flags bit0）。
    pub const fn flag_bit(self) -> u8 {
        match self {
            Self::AgentToServer => 0,
            Self::ServerToAgent => FLAG_SERVER_TO_AGENT,
        }
    }

    /// 编码到 nonce 的方向字（小端 u32）。
    const fn nonce_word(self) -> u32 {
        match self {
            Self::AgentToServer => 0,
            Self::ServerToAgent => 1,
        }
    }
}

/// Native Wire v3 帧类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCommand {
    /// 控制会话请求（agent → teamserver）。
    Session = 1,
    /// 控制会话响应（teamserver → agent）。
    SessionResponse = 2,
}

impl NativeCommand {
    /// 线上 `cmd` 字段取值。
    pub const fn to_wire(self) -> u16 {
        self as u16
    }

    /// 从线上 `cmd` 字段解析；未知类型返回 `None`。
    pub const fn from_wire(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::Session),
            2 => Some(Self::SessionResponse),
            _ => None,
        }
    }

    /// 该帧类型要求的传输方向。
    pub const fn direction(self) -> NativeDirection {
        match self {
            Self::Session => NativeDirection::AgentToServer,
            Self::SessionResponse => NativeDirection::ServerToAgent,
        }
    }
}

/// Native Wire v3 明文头。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeHeader {
    /// 协议版本，固定为 [`NATIVE_WIRE_VERSION`]。
    pub version: u8,
    /// 原始 flags 字节；当前只定义 bit0 方向位。
    pub flags: u8,
    /// 帧类型。
    pub command: NativeCommand,
    /// 会话所属 agent 标识。
    pub agent_id: u32,
    /// 发送方向内单调递增的序号。
    pub seq: u64,
}

impl NativeHeader {
    /// 构造一个符合当前版本约束的头。
    pub const fn new(
        direction: NativeDirection,
        command: NativeCommand,
        agent_id: u32,
        seq: u64,
    ) -> Self {
        Self { version: NATIVE_WIRE_VERSION, flags: direction.flag_bit(), command, agent_id, seq }
    }

    /// 从 flags 推导传输方向。
    pub const fn direction(&self) -> NativeDirection {
        if self.flags & FLAG_SERVER_TO_AGENT != 0 {
            NativeDirection::ServerToAgent
        } else {
            NativeDirection::AgentToServer
        }
    }

    /// 序列化为 16 字节小端头。
    pub fn write_to(&self, out: &mut [u8; NATIVE_HEADER_LEN]) -> Result<(), NativeWireError> {
        if self.version != NATIVE_WIRE_VERSION {
            return Err(NativeWireError::UnsupportedVersion(self.version));
        }
        if self.flags & !FLAG_KNOWN_MASK != 0 {
            return Err(NativeWireError::InvalidFlags(self.flags));
        }
        if self.command.direction() != self.direction() {
            return Err(NativeWireError::DirectionMismatch {
                command: self.command,
                direction: self.direction(),
            });
        }
        out[0] = self.version;
        out[1] = self.flags;
        out[2..4].copy_from_slice(&self.command.to_wire().to_le_bytes());
        out[4..8].copy_from_slice(&self.agent_id.to_le_bytes());
        out[8..16].copy_from_slice(&self.seq.to_le_bytes());
        Ok(())
    }

    /// 从数据报前 16 字节解析头；不足 16 字节直接报错。
    pub fn parse(bytes: &[u8]) -> Result<Self, NativeWireError> {
        if bytes.len() < NATIVE_HEADER_LEN {
            return Err(NativeWireError::FrameTooShort {
                actual: bytes.len(),
                minimum: NATIVE_HEADER_LEN,
            });
        }
        let version = bytes[0];
        if version != NATIVE_WIRE_VERSION {
            return Err(NativeWireError::UnsupportedVersion(version));
        }
        let flags = bytes[1];
        if flags & !FLAG_KNOWN_MASK != 0 {
            return Err(NativeWireError::InvalidFlags(flags));
        }
        let cmd = u16::from_le_bytes([bytes[2], bytes[3]]);
        let command = NativeCommand::from_wire(cmd).ok_or(NativeWireError::UnknownCommand(cmd))?;
        let agent_id = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let seq = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        let header = Self { version, flags, command, agent_id, seq };
        if header.command.direction() != header.direction() {
            return Err(NativeWireError::DirectionMismatch {
                command: header.command,
                direction: header.direction(),
            });
        }
        Ok(header)
    }
}

/// Native Wire v3 帧加解密错误。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum NativeWireError {
    /// 帧长度不足一个固定头（或不足最小帧）。
    #[error("native wire frame too short: {actual} < {minimum}")]
    FrameTooShort {
        /// 实际长度。
        actual: usize,
        /// 该操作要求的最小长度。
        minimum: usize,
    },
    /// 协议版本不是 3。
    #[error("unsupported native wire version: {0}")]
    UnsupportedVersion(u8),
    /// flags 含未定义位。
    #[error("invalid native wire flags: 0x{0:02X}")]
    InvalidFlags(u8),
    /// cmd 字段未知。
    #[error("unknown native wire command: {0}")]
    UnknownCommand(u16),
    /// 帧类型与方向位矛盾。
    #[error("native wire command {command:?} does not match direction {direction:?}")]
    DirectionMismatch {
        /// 头里的帧类型。
        command: NativeCommand,
        /// 头里的方向。
        direction: NativeDirection,
    },
    /// AES-256-GCM 认证失败：密钥不匹配，或头/密文被篡改。
    #[error("native wire authentication failed")]
    Authentication,
    /// 加密失败（负载长度超出 GCM 限制，正常帧不会发生）。
    #[error("native wire encryption failed")]
    Encryption,
}

/// 构造 96-bit GCM nonce：`direction(u32 LE) || seq(u64 LE)`。
pub const fn packet_nonce(direction: NativeDirection, seq: u64) -> [u8; 12] {
    let dir = direction.nonce_word().to_le_bytes();
    let seq = seq.to_le_bytes();
    [dir[0], dir[1], dir[2], dir[3], seq[0], seq[1], seq[2], seq[3], seq[4], seq[5], seq[6], seq[7]]
}

/// 用会话密钥封装一条 Native Wire v3 控制帧。
pub fn seal_frame(
    session_key: &[u8; NATIVE_KEY_LEN],
    direction: NativeDirection,
    command: NativeCommand,
    agent_id: u32,
    seq: u64,
    payload: &[u8],
) -> Result<Vec<u8>, NativeWireError> {
    let header = NativeHeader::new(direction, command, agent_id, seq);
    let mut header_bytes = [0u8; NATIVE_HEADER_LEN];
    header.write_to(&mut header_bytes)?;
    let nonce = packet_nonce(direction, seq);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(session_key));
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: payload, aad: &header_bytes })
        .map_err(|_| NativeWireError::Encryption)?;
    let mut frame = Vec::with_capacity(NATIVE_HEADER_LEN + ciphertext.len());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(&ciphertext);
    Ok(frame)
}

/// 认证并解密一条 Native Wire v3 控制帧，返回解析好的头与明文载荷。
pub fn open_frame(
    session_key: &[u8; NATIVE_KEY_LEN],
    frame: &[u8],
) -> Result<(NativeHeader, Vec<u8>), NativeWireError> {
    if frame.len() < NATIVE_MIN_FRAME_LEN {
        return Err(NativeWireError::FrameTooShort {
            actual: frame.len(),
            minimum: NATIVE_MIN_FRAME_LEN,
        });
    }
    let header = NativeHeader::parse(&frame[..NATIVE_HEADER_LEN])?;
    let nonce = packet_nonce(header.direction(), header.seq);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(session_key));
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload { msg: &frame[NATIVE_HEADER_LEN..], aad: &frame[..NATIVE_HEADER_LEN] },
        )
        .map_err(|_| NativeWireError::Authentication)?;
    Ok((header, plaintext))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const KEY: [u8; NATIVE_KEY_LEN] = [0x3Cu8; NATIVE_KEY_LEN];
    const AGENT_ID: u32 = 0x1122_3344;

    #[test]
    fn header_layout_is_fixed_16_bytes_little_endian() {
        let header = NativeHeader::new(
            NativeDirection::ServerToAgent,
            NativeCommand::SessionResponse,
            AGENT_ID,
            0x0102_0304_0506_0708,
        );
        let mut bytes = [0u8; NATIVE_HEADER_LEN];
        header.write_to(&mut bytes).unwrap();
        assert_eq!(bytes[0], NATIVE_WIRE_VERSION);
        assert_eq!(bytes[1], 1);
        assert_eq!(&bytes[2..4], &2u16.to_le_bytes());
        assert_eq!(&bytes[4..8], &AGENT_ID.to_le_bytes());
        assert_eq!(&bytes[8..16], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(NativeHeader::parse(&bytes).unwrap(), header);
    }

    #[test]
    fn seal_then_open_round_trips_payload() {
        let payload = b"native-wire-v3-payload";
        let frame = seal_frame(
            &KEY,
            NativeDirection::AgentToServer,
            NativeCommand::Session,
            AGENT_ID,
            7,
            payload,
        )
        .unwrap();
        assert_eq!(frame.len(), NATIVE_HEADER_LEN + payload.len() + NATIVE_TAG_LEN);

        let (header, opened) = open_frame(&KEY, &frame).unwrap();
        assert_eq!(header.command, NativeCommand::Session);
        assert_eq!(header.direction(), NativeDirection::AgentToServer);
        assert_eq!(header.agent_id, AGENT_ID);
        assert_eq!(header.seq, 7);
        assert_eq!(opened, payload);
    }

    #[test]
    fn round_trips_empty_payload() {
        let frame = seal_frame(
            &KEY,
            NativeDirection::ServerToAgent,
            NativeCommand::SessionResponse,
            AGENT_ID,
            0,
            &[],
        )
        .unwrap();
        assert_eq!(frame.len(), NATIVE_MIN_FRAME_LEN);
        let (_, opened) = open_frame(&KEY, &frame).unwrap();
        assert!(opened.is_empty());
    }

    #[test]
    fn tampering_header_body_or_tag_is_rejected() {
        let frame = seal_frame(
            &KEY,
            NativeDirection::AgentToServer,
            NativeCommand::Session,
            AGENT_ID,
            9,
            b"secret",
        )
        .unwrap();

        for index in [0usize, 1, 2, 4, 8, NATIVE_HEADER_LEN, frame.len() - 1] {
            let mut tampered = frame.clone();
            tampered[index] ^= 0x01;
            assert!(
                matches!(
                    open_frame(&KEY, &tampered),
                    Err(NativeWireError::Authentication
                        | NativeWireError::InvalidFlags(_)
                        | NativeWireError::UnknownCommand(_)
                        | NativeWireError::UnsupportedVersion(_)
                        | NativeWireError::DirectionMismatch { .. })
                ),
                "tampered byte {index} must be rejected"
            );
        }
    }

    #[test]
    fn wrong_key_and_wrong_direction_are_rejected() {
        let frame = seal_frame(
            &KEY,
            NativeDirection::AgentToServer,
            NativeCommand::Session,
            AGENT_ID,
            1,
            b"x",
        )
        .unwrap();
        let other_key = [0x7Au8; NATIVE_KEY_LEN];
        assert_eq!(open_frame(&other_key, &frame), Err(NativeWireError::Authentication));

        // 把方向位改成 server→agent：cmd 仍是 Session，头校验先拒绝。
        let mut flipped = frame.clone();
        flipped[1] ^= 1;
        assert!(matches!(
            open_frame(&KEY, &flipped),
            Err(NativeWireError::DirectionMismatch { .. })
        ));
    }

    #[test]
    fn nonce_separates_direction_and_sequence() {
        assert_ne!(
            packet_nonce(NativeDirection::AgentToServer, 7),
            packet_nonce(NativeDirection::ServerToAgent, 7)
        );
        assert_ne!(
            packet_nonce(NativeDirection::AgentToServer, 7),
            packet_nonce(NativeDirection::AgentToServer, 8)
        );
        assert_eq!(&packet_nonce(NativeDirection::AgentToServer, 7)[..4], &[0, 0, 0, 0]);
        assert_eq!(&packet_nonce(NativeDirection::ServerToAgent, 7)[..4], &[1, 0, 0, 0]);
    }

    #[test]
    fn short_frame_is_rejected() {
        assert_eq!(
            open_frame(&KEY, &[0u8; NATIVE_MIN_FRAME_LEN - 1]),
            Err(NativeWireError::FrameTooShort {
                actual: NATIVE_MIN_FRAME_LEN - 1,
                minimum: NATIVE_MIN_FRAME_LEN
            })
        );
    }
}
