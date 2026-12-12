//! 实时屏幕流（阶段 1a）的帧封装。
//!
//! 设计文档：`docs/SCREEN-STREAM-PROTOCOL.md`。
//!
//! 一帧由「26 字节帧头 + 变长 H.264 Annex-B 码流」组成，帧头字段全部小端。
//! 注意：Demon 回调外层（command_id / request_id / 长度前缀）是**大端**，两者
//! 编码方向相反，解析时不要混用同一个读取函数。
//!
//! 为什么不复用截图（2510）的 payload：截图格式是
//! `[success u32 LE][image_len u32 LE][image bytes]`，没有帧序号、时间戳、
//! 分片信息，也无法表达关键帧；流式播放需要这些字段判断丢帧与能否独立解码。

use thiserror::Error;

/// 帧头魔数，ASCII `SCM1`（Screen Capture Message v1）。
///
/// 固定 4 字节直接写进字节流。协议不兼容变更时末位字符递增为 `SCM2`；
/// 接收端遇到未知魔数必须整包丢弃并计数，不得猜测解析。
pub const SCREEN_FRAME_MAGIC: [u8; 4] = *b"SCM1";

/// 帧头固定长度，单位字节。负载紧跟其后。
pub const SCREEN_FRAME_HEADER_LEN: usize = 26;

// ── 帧头各字段相对起始位置的偏移 ──────────────────────────────────────────
// 全部由前一项偏移加字段宽度推导，改布局时只需改这一处。

/// `magic` 字段偏移。
const OFFSET_MAGIC: usize = 0;
/// `frame_seq` 字段偏移。
const OFFSET_FRAME_SEQ: usize = OFFSET_MAGIC + SCREEN_FRAME_MAGIC.len();
/// `capture_ts_us` 字段偏移。
const OFFSET_CAPTURE_TS: usize = OFFSET_FRAME_SEQ + core::mem::size_of::<u32>();
/// `flags` 字段偏移。
const OFFSET_FLAGS: usize = OFFSET_CAPTURE_TS + core::mem::size_of::<u64>();
/// `reserved` 字段偏移。
const OFFSET_RESERVED: usize = OFFSET_FLAGS + core::mem::size_of::<u8>();
/// `fragment_index` 字段偏移。
const OFFSET_FRAGMENT_INDEX: usize = OFFSET_RESERVED + core::mem::size_of::<u8>();
/// `fragment_total` 字段偏移。
const OFFSET_FRAGMENT_TOTAL: usize = OFFSET_FRAGMENT_INDEX + core::mem::size_of::<u16>();
/// `payload_len` 字段偏移。
const OFFSET_PAYLOAD_LEN: usize = OFFSET_FRAGMENT_TOTAL + core::mem::size_of::<u16>();
/// 负载起始偏移，数值等于帧头长度。
const OFFSET_PAYLOAD: usize = OFFSET_PAYLOAD_LEN + core::mem::size_of::<u32>();

/// `reserved` 字段的合法值：必须为 0。
const RESERVED_VALUE: u8 = 0;

/// 分片总数的下界：至少 1 片（一帧至少占一个分片）。
const MIN_FRAGMENT_TOTAL: u16 = 1;

/// 屏幕帧标志位（1 字节，阶段 1a 只有最低位有效）。
///
/// 用 newtype 而不是 `bool` 字段，是为了给未来协议位留位置而不用改结构体布局。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenFrameFlags(u8);

impl ScreenFrameFlags {
    /// 关键帧标志（IDR）。置位表示该帧不依赖前面任何帧，可独立解码。
    ///
    /// 关键帧首段带 SPS/PPS（Spike H 实测：`00 00 00 01 09 10` + `00 00 00 01 67 4D 00 28`）。
    pub const KEYFRAME: Self = Self(0b0000_0001);

    /// 编码器后端标志：本帧由 Agent 硬件编码器（GPU MFT）产出。
    pub const ENCODER_HARDWARE: Self = Self(0b0000_0010);

    /// 编码器后端标志：本帧由 Agent 软件编码器（CPU MFT）产出。
    pub const ENCODER_SOFTWARE: Self = Self(0b0000_0100);

    /// 已定义标志位总掩码。
    const KNOWN_MASK: u8 = Self::KEYFRAME.0 | Self::ENCODER_HARDWARE.0 | Self::ENCODER_SOFTWARE.0;

    /// 除已定义标志位以外的保留位掩码。解码时一律清零，避免未来版本字段被误读。
    const RESERVED_MASK: u8 = !Self::KNOWN_MASK;

    /// 从原始字节构造：保留位被静默清零。
    ///
    /// 选择「清零」而不是「报错」，是为了前向兼容：未来版本新增标志位时，
    /// 旧接收端仍能正确解出关键帧与否，不至于整帧丢弃。
    pub fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & !Self::RESERVED_MASK)
    }

    /// 原始字节表示（保留位恒为 0）。
    pub fn bits(self) -> u8 {
        self.0
    }

    /// 是否关键帧。
    pub fn is_keyframe(self) -> bool {
        self.0 & Self::KEYFRAME.0 != 0
    }

    /// 附加编码器硬件/软件标记，便于监控端直接区分「硬编 / 软编」。
    pub fn with_encoder(self, hardware: bool) -> Self {
        let cleared = self.0 & !(Self::ENCODER_HARDWARE.0 | Self::ENCODER_SOFTWARE.0);
        let bit = if hardware { Self::ENCODER_HARDWARE.0 } else { Self::ENCODER_SOFTWARE.0 };
        Self(cleared | bit)
    }

    /// 还原编码器后端标记；老版本 Agent 未写入这两位时返回 `None`。
    pub fn is_hardware_encoder(self) -> Option<bool> {
        if self.0 & Self::ENCODER_HARDWARE.0 != 0 {
            Some(true)
        } else if self.0 & Self::ENCODER_SOFTWARE.0 != 0 {
            Some(false)
        } else {
            None
        }
    }

    /// 构造一个「关键帧」标志。
    pub fn keyframe() -> Self {
        Self::KEYFRAME
    }
}

/// 一帧屏幕流的完整内容：帧头 + 编码后的码流片段。
///
/// 阶段 1a 每帧一个 HTTP 回调，`fragment_total` 恒为 1；分片字段保留是
/// 为了让阶段 2 的 UDP 通道复用同一帧头，避免升到 `SCM2`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenFrame {
    /// 帧序号，从 0 起单调递增。接收端据此判断是否丢帧（差值 > 1 即丢帧）。
    pub frame_seq: u32,
    /// 采集时刻，单位微秒。QPC 相对基准，**不是墙钟**，只用于算端到端延迟。
    pub capture_ts_us: u64,
    /// 帧标志位。
    pub flags: ScreenFrameFlags,
    /// 分片下标，从 0 起。阶段 1a 恒为 0。
    pub fragment_index: u16,
    /// 本帧总分片数，必须 >= 1。阶段 1a 恒为 1。
    pub fragment_total: u16,
    /// H.264 Annex-B 码流片段。阶段 1a 即整帧码流。
    pub payload: Vec<u8>,
}

impl ScreenFrame {
    /// 编码为线上字节序列（帧头 + 负载）。
    ///
    /// 编码前先做与解码端相同的约束校验，保证任何成功编码的帧都能被解码端接受。
    pub fn encode(&self) -> Result<Vec<u8>, ScreenFrameError> {
        Self::validate_fragment_range(self.fragment_index, self.fragment_total)?;

        let payload_len = u32::try_from(self.payload.len())
            .map_err(|_| ScreenFrameError::PayloadTooLarge { length: self.payload.len() })?;

        let mut out = Vec::with_capacity(SCREEN_FRAME_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&SCREEN_FRAME_MAGIC);
        out.extend_from_slice(&self.frame_seq.to_le_bytes());
        out.extend_from_slice(&self.capture_ts_us.to_le_bytes());
        out.push(self.flags.bits());
        out.push(RESERVED_VALUE);
        out.extend_from_slice(&self.fragment_index.to_le_bytes());
        out.extend_from_slice(&self.fragment_total.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    /// 从线上字节序列解码一帧。
    ///
    /// 采用**严格模式**：`payload_len` 必须正好等于帧头之后的剩余字节数。
    /// 多一个字节或少一个字节都返回错误，用于尽早暴露编码端错位，
    /// 而不是把错位的数据悄悄塞进解码器。
    pub fn decode(bytes: &[u8]) -> Result<Self, ScreenFrameError> {
        if bytes.len() < SCREEN_FRAME_HEADER_LEN {
            return Err(ScreenFrameError::TooShort {
                expected: SCREEN_FRAME_HEADER_LEN,
                actual: bytes.len(),
            });
        }

        let magic = read_array::<4>(bytes, OFFSET_MAGIC)?;
        if magic != SCREEN_FRAME_MAGIC {
            return Err(ScreenFrameError::InvalidMagic { actual: magic });
        }

        let frame_seq = u32::from_le_bytes(read_array::<4>(bytes, OFFSET_FRAME_SEQ)?);
        let capture_ts_us = u64::from_le_bytes(read_array::<8>(bytes, OFFSET_CAPTURE_TS)?);
        let flags = ScreenFrameFlags::from_bits_truncate(bytes[OFFSET_FLAGS]);
        let reserved = bytes[OFFSET_RESERVED];
        let fragment_index = u16::from_le_bytes(read_array::<2>(bytes, OFFSET_FRAGMENT_INDEX)?);
        let fragment_total = u16::from_le_bytes(read_array::<2>(bytes, OFFSET_FRAGMENT_TOTAL)?);
        let payload_len = u32::from_le_bytes(read_array::<4>(bytes, OFFSET_PAYLOAD_LEN)?);

        if reserved != RESERVED_VALUE {
            return Err(ScreenFrameError::ReservedNotZero { value: reserved });
        }
        Self::validate_fragment_range(fragment_index, fragment_total)?;

        // 严格长度校验：声明长度必须与剩余字节完全一致。
        let actual_payload = bytes.len() - SCREEN_FRAME_HEADER_LEN;
        let declared_payload = usize::try_from(payload_len)
            .map_err(|_| ScreenFrameError::PayloadTooLarge { length: actual_payload })?;
        if declared_payload != actual_payload {
            return Err(ScreenFrameError::PayloadLengthMismatch {
                declared: payload_len,
                actual: actual_payload,
            });
        }

        Ok(Self {
            frame_seq,
            capture_ts_us,
            flags,
            fragment_index,
            fragment_total,
            payload: bytes[OFFSET_PAYLOAD..].to_vec(),
        })
    }

    /// 校验分片下标与总数的组合是否合法。
    fn validate_fragment_range(index: u16, total: u16) -> Result<(), ScreenFrameError> {
        if total < MIN_FRAGMENT_TOTAL {
            return Err(ScreenFrameError::EmptyFragmentTotal);
        }
        if index >= total {
            return Err(ScreenFrameError::FragmentIndexOutOfRange { index, total });
        }
        Ok(())
    }
}

/// 屏幕帧的编解码错误。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScreenFrameError {
    /// 缓冲区长度不足，连帧头都放不下。
    #[error("屏幕帧太短：至少需要 {expected} 字节，实际 {actual} 字节")]
    TooShort {
        /// 至少需要的字节数。
        expected: usize,
        /// 实际收到的字节数。
        actual: usize,
    },
    /// 帧头魔数不是 `SCM1`，说明这个回调不是屏幕帧，或对端版本不兼容。
    #[error("屏幕帧魔数错误：期望 SCM1，实际 {actual:02X?}")]
    InvalidMagic {
        /// 实际收到的 4 字节魔数。
        actual: [u8; 4],
    },
    /// 保留字段非 0。保留字段必须为 0，否则说明两端对协议布局理解不一致。
    #[error("屏幕帧 reserved 字段必须为 0，实际 {value}")]
    ReservedNotZero {
        /// 实际收到的保留字段值。
        value: u8,
    },
    /// 分片总数为 0，无法表达「本帧一个分片都没有」这种状态。
    #[error("屏幕帧 fragment_total 必须 >= 1，实际为 0")]
    EmptyFragmentTotal,
    /// 分片下标越界（必须严格小于总数）。
    #[error("屏幕帧分片下标越界：index={index}, total={total}")]
    FragmentIndexOutOfRange {
        /// 分片下标。
        index: u16,
        /// 分片总数。
        total: u16,
    },
    /// 声明的负载长度与缓冲区剩余字节数不一致。
    #[error("屏幕帧负载长度不符：声明 {declared} 字节，实际 {actual} 字节")]
    PayloadLengthMismatch {
        /// 帧头声明的长度。
        declared: u32,
        /// 帧头之后实际剩余的字节数。
        actual: usize,
    },
    /// 负载长度超出 `u32` 编码上限。
    #[error("屏幕帧负载过大：{length} 字节，超出 u32 上限")]
    PayloadTooLarge {
        /// 实际负载长度。
        length: usize,
    },
}

/// 从固定长度切片读取 `N` 字节数组。
///
/// 调用方已保证 `offset + N <= bytes.len()`；这里仍用 `get` 而不是索引，
/// 避免未来放宽前置校验时变成 panic。
fn read_array<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], ScreenFrameError> {
    bytes
        .get(offset..offset + N)
        .and_then(|slice| <[u8; N]>::try_from(slice).ok())
        .ok_or(ScreenFrameError::TooShort { expected: offset + N, actual: bytes.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个典型帧：模拟 1080p 关键帧的起手几个字节（AUD + SPS 起始）。
    fn sample_frame() -> ScreenFrame {
        ScreenFrame {
            frame_seq: 42,
            capture_ts_us: 1_234_567,
            flags: ScreenFrameFlags::keyframe(),
            fragment_index: 0,
            fragment_total: 1,
            payload: vec![0x00, 0x00, 0x00, 0x01, 0x09, 0x10],
        }
    }

    #[test]
    fn header_len_matches_field_layout() {
        assert_eq!(SCREEN_FRAME_HEADER_LEN, OFFSET_PAYLOAD);
        assert_eq!(SCREEN_FRAME_HEADER_LEN, 26);
    }

    #[test]
    fn magic_is_ascii_scm1_in_wire_bytes() {
        let bytes = sample_frame().encode().expect("encode");
        assert_eq!(&bytes[OFFSET_MAGIC..OFFSET_FRAME_SEQ], b"SCM1");
    }

    // ── T2.1 典型帧往返 ────────────────────────────────────────────────────

    #[test]
    fn t2_1_round_trip_typical_frame() {
        let original = sample_frame();
        let bytes = original.encode().expect("encode");
        let decoded = ScreenFrame::decode(&bytes).expect("decode");
        assert_eq!(decoded, original);
    }

    // ── T2.2 空负载 ────────────────────────────────────────────────────────

    #[test]
    fn t2_2_round_trip_empty_payload() {
        let mut original = sample_frame();
        original.payload.clear();
        let bytes = original.encode().expect("encode");
        assert_eq!(bytes.len(), SCREEN_FRAME_HEADER_LEN);

        let decoded = ScreenFrame::decode(&bytes).expect("decode");
        assert_eq!(decoded.payload.len(), 0);
        assert_eq!(decoded, original);
    }

    // ── T2.3 末片下标 ──────────────────────────────────────────────────────

    #[test]
    fn t2_3_round_trip_last_fragment_index() {
        let mut original = sample_frame();
        original.fragment_total = 3;
        original.fragment_index = 2;
        let bytes = original.encode().expect("encode");
        let decoded = ScreenFrame::decode(&bytes).expect("decode");
        assert_eq!(decoded.fragment_index, 2);
        assert_eq!(decoded.fragment_total, 3);
        assert_eq!(decoded, original);
    }

    // ── T2.4 缓冲区不足帧头长度 ────────────────────────────────────────────

    #[test]
    fn t2_4_reports_short_buffer_for_every_truncated_length() {
        for len in 0..SCREEN_FRAME_HEADER_LEN {
            let buf = vec![0_u8; len];
            let err = ScreenFrame::decode(&buf).expect_err("应当报错");
            match err {
                ScreenFrameError::TooShort { expected, actual } => {
                    assert_eq!(expected, SCREEN_FRAME_HEADER_LEN, "len={len}");
                    assert_eq!(actual, len, "len={len}");
                }
                other => panic!("len={len} 期望 TooShort，实际 {other:?}"),
            }
        }
    }

    // ── T2.5 声明长度大于实际 ──────────────────────────────────────────────

    #[test]
    fn t2_5_rejects_declared_length_longer_than_buffer() {
        let mut bytes = sample_frame().encode().expect("encode");
        // 把 payload_len 改成比实际大 100 字节。
        let declared = (bytes.len() - SCREEN_FRAME_HEADER_LEN + 100) as u32;
        bytes[OFFSET_PAYLOAD_LEN..OFFSET_PAYLOAD_LEN + 4].copy_from_slice(&declared.to_le_bytes());

        let err = ScreenFrame::decode(&bytes).expect_err("应当报错");
        match err {
            ScreenFrameError::PayloadLengthMismatch { declared: d, actual } => {
                assert_eq!(d, declared);
                assert_eq!(actual, bytes.len() - SCREEN_FRAME_HEADER_LEN);
            }
            other => panic!("期望 PayloadLengthMismatch，实际 {other:?}"),
        }
    }

    // ── T2.6 帧头之后有多余字节 ────────────────────────────────────────────

    #[test]
    fn t2_6_rejects_trailing_bytes_after_payload() {
        let mut bytes = sample_frame().encode().expect("encode");
        bytes.push(0xAA);

        let err = ScreenFrame::decode(&bytes).expect_err("应当报错");
        match err {
            ScreenFrameError::PayloadLengthMismatch { declared, actual } => {
                assert_eq!(declared as usize, actual - 1);
            }
            other => panic!("期望 PayloadLengthMismatch，实际 {other:?}"),
        }
    }

    // ── T2.7 fragment_total = 0 ────────────────────────────────────────────

    #[test]
    fn t2_7_rejects_zero_fragment_total() {
        let mut bytes = sample_frame().encode().expect("encode");
        bytes[OFFSET_FRAGMENT_TOTAL..OFFSET_FRAGMENT_TOTAL + 2]
            .copy_from_slice(&0_u16.to_le_bytes());

        let err = ScreenFrame::decode(&bytes).expect_err("应当报错");
        assert_eq!(err, ScreenFrameError::EmptyFragmentTotal);
    }

    // ── T2.8 index >= total ────────────────────────────────────────────────

    #[test]
    fn t2_8_rejects_fragment_index_at_or_beyond_total() {
        let mut bytes = sample_frame().encode().expect("encode");
        bytes[OFFSET_FRAGMENT_TOTAL..OFFSET_FRAGMENT_TOTAL + 2]
            .copy_from_slice(&2_u16.to_le_bytes());

        // index = 0, total = 2：合法，先确认基线。
        assert!(ScreenFrame::decode(&bytes).is_ok());

        // index = 2, total = 2：越界。
        bytes[OFFSET_FRAGMENT_INDEX..OFFSET_FRAGMENT_INDEX + 2]
            .copy_from_slice(&2_u16.to_le_bytes());
        let err = ScreenFrame::decode(&bytes).expect_err("应当报错");
        assert_eq!(err, ScreenFrameError::FragmentIndexOutOfRange { index: 2, total: 2 });
    }

    // ── T2.9 魔数错误 ──────────────────────────────────────────────────────

    #[test]
    fn t2_9_rejects_wrong_magic() {
        let mut bytes = sample_frame().encode().expect("encode");
        bytes[OFFSET_MAGIC..OFFSET_FRAME_SEQ].copy_from_slice(b"SCM2");

        let err = ScreenFrame::decode(&bytes).expect_err("应当报错");
        assert_eq!(err, ScreenFrameError::InvalidMagic { actual: *b"SCM2" });
    }

    // ── T2.10 reserved 非 0 ────────────────────────────────────────────────

    #[test]
    fn t2_10_rejects_non_zero_reserved() {
        let mut bytes = sample_frame().encode().expect("encode");
        bytes[OFFSET_RESERVED] = 1;

        let err = ScreenFrame::decode(&bytes).expect_err("应当报错");
        assert_eq!(err, ScreenFrameError::ReservedNotZero { value: 1 });
    }

    // ── T2.11 flags 保留位被清零 ───────────────────────────────────────────

    #[test]
    fn t2_11_decodes_successfully_and_clears_reserved_flag_bits() {
        let mut bytes = sample_frame().encode().expect("encode");
        // 高 5 位（bit3..7）是未定义保留位，解码时必须清零；低 3 位已知标志按位保留。
        bytes[OFFSET_FLAGS] = 0xF9;

        let decoded = ScreenFrame::decode(&bytes).expect("应当解码成功");
        assert_eq!(decoded.flags.bits(), ScreenFrameFlags::KEYFRAME.bits());
        assert!(decoded.flags.is_keyframe());
    }

    // ── 编码侧约束 ─────────────────────────────────────────────────────────

    #[test]
    fn encode_rejects_zero_fragment_total() {
        let mut frame = sample_frame();
        frame.fragment_total = 0;
        frame.fragment_index = 0;
        assert_eq!(frame.encode().expect_err("应当报错"), ScreenFrameError::EmptyFragmentTotal);
    }

    #[test]
    fn encode_rejects_index_beyond_total() {
        let mut frame = sample_frame();
        frame.fragment_total = 1;
        frame.fragment_index = 1;
        assert_eq!(
            frame.encode().expect_err("应当报错"),
            ScreenFrameError::FragmentIndexOutOfRange { index: 1, total: 1 }
        );
    }

    #[test]
    fn flags_truncate_clears_reserved_bits_but_keeps_known_flags() {
        assert!(ScreenFrameFlags::from_bits_truncate(0xFF).is_keyframe());
        assert_eq!(ScreenFrameFlags::from_bits_truncate(0xFF).bits(), 0b0000_0111);
        assert!(!ScreenFrameFlags::from_bits_truncate(0xF8).is_keyframe());
        assert_eq!(ScreenFrameFlags::from_bits_truncate(0xF8).bits(), 0);
        assert_eq!(
            ScreenFrameFlags::keyframe().with_encoder(true).is_hardware_encoder(),
            Some(true)
        );
        assert_eq!(
            ScreenFrameFlags::default().with_encoder(false).is_hardware_encoder(),
            Some(false)
        );
        assert_eq!(ScreenFrameFlags::keyframe().is_hardware_encoder(), None);
    }

    #[test]
    fn non_keyframe_round_trips() {
        let mut frame = sample_frame();
        frame.flags = ScreenFrameFlags::default();
        let bytes = frame.encode().expect("encode");
        let decoded = ScreenFrame::decode(&bytes).expect("decode");
        assert!(!decoded.flags.is_keyframe());
        assert_eq!(decoded, frame);
    }

    #[test]
    fn max_u32_frame_seq_round_trips() {
        let mut frame = sample_frame();
        frame.frame_seq = u32::MAX;
        frame.capture_ts_us = u64::MAX;
        let bytes = frame.encode().expect("encode");
        let decoded = ScreenFrame::decode(&bytes).expect("decode");
        assert_eq!(decoded.frame_seq, u32::MAX);
        assert_eq!(decoded.capture_ts_us, u64::MAX);
    }
}
