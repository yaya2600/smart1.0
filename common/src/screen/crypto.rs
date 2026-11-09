//! SmartLink 屏幕 UDP 载荷加密（AES-256-CTR）。
//!
//! 设计文档：`docs/PLAN-SMARTLINK-V1.md` §4.2 / §7.1（U6）。
//!
//! ## 分工：头明文，载荷密文
//!
//! 包头 18 字节**必须明文**：接收端拿到一个数据报时，得先读 `agent_id`
//! 才能从密钥表里找到该 agent 的会话密钥，才有能力解密载荷。这是协议
//! 约束，不是漏加密。
//!
//! 只有载荷被加密，包括 FEC 生成的冗余片 —— 冗余片同样是画面数据，
//! 不加密等于把 H.264 切片直接摆在链路上。
//!
//! ## 密钥派生
//!
//! 每个 agent 的屏幕通道子密钥：
//!
//! ```text
//! ScreenKey = HKDF-SHA256(
//!     salt = "screen-udp",
//!     ikm  = 该 agent 的 32 字节会话密钥,
//!     info = agent_id 的 4 字节大端,
//! ) -> 32 字节
//! ```
//!
//! - `salt` 是固定字符串，作用是把这条子密钥与 DEMON 主会话密钥隔开：
//!   即使有人拿到屏幕密文，也不能直接用来推主会话的 keystream。
//! - `info` 里带 `agent_id`，保证同一份会话密钥在不同 agent 上派生出不同
//!   的屏幕密钥，密钥表按 `agent_id` 存取不会串台。
//!
//! ## 计数器：一包一个，不重叠
//!
//! 每条数据报用 128 位初始向量，高 64 位恒 0，低 64 位放
//! `ctr_nonce_typed(type, frame_seq, frag_idx)`
//! `= (frame_seq << 18) | (type << 16) | frag_idx`，`block_offset` 固定 0。
//!
//! 「一帧的每一片」与「不同帧的同一片号」都落在不同计数器上，CTR
//! keystream 天然不重叠，不需要再维护一个全局递增的 block offset。
//!
//! 计数器里带数据报类型是必须的：keepalive / IDR 请求 / NACK 与数据帧
//! 共用同一套发送序号，不带类型就会让「序号 N 的控制包」与「序号 N
//! 数据帧的第 0 片」共用 IV，构成 CTR keystream 复用。类型在包头里是
//! 明文，收发两侧都能独立解析，所以线上格式不受影响。
//!
//! 前提是调用方保证 **`frame_seq` 在同一密钥寿命内单调递增、不回绕**；
//! 回绕到 0 之前必须先换密钥。分片下标的合法性由
//! [`ScreenUdpHeader::write_to`] / [`ScreenUdpHeader::parse`] 统一拦截，
//! 真正走到本模块时一定已合法，所以 [`packet_iv`] 只做纯字节计算；
//! 单调性本模块无法自证，只能写进文档与调用点注释。
//!
//! ## 为什么不做 AEAD
//!
//! 决策见 §4.2：省 16 字节/包。代价是没有完整性校验：被篡改的密文会解出
//! 乱码，交给重组层 / H.264 解码器丢弃。对屏幕推流可接受——攻击者最多让
//! 某一帧花屏，拿不到明文，也无法伪造出可解码的画面。

use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{
    AGENT_IV_LENGTH, AGENT_KEY_LENGTH, CryptoError, decrypt_agent_data_at_offset,
    encrypt_agent_data_at_offset,
};

use super::udp_header::{
    SCREEN_UDP_HEADER_LEN, SCREEN_UDP_MAX_PAYLOAD, ScreenUdpDatagramType, ScreenUdpHeader,
    ScreenUdpHeaderError, ctr_nonce_typed,
};

/// 屏幕通道子密钥长度，单位字节。
///
/// 与 AES-256 的密钥长度一致，也与 [`AGENT_KEY_LENGTH`] 相同；
/// 下面有编译期断言，任何一方改动都会在构建时报错。
pub const SCREEN_KEY_LEN: usize = 32;

/// CTR 初始向量长度，单位字节（等于 AES 分组长度 16）。
pub const SCREEN_IV_LEN: usize = AGENT_IV_LENGTH;

/// HKDF salt：屏幕通道子密钥的域分隔字符串。
///
/// 固定值，不参与协商；改它等于换协议版本，两端口必须同时升级。
const SCREEN_KEY_SALT: &[u8] = b"screen-udp";

/// 编译期检查：屏幕密钥长度必须等于 agent 会话密钥长度。
///
/// 派生输入按 [`AGENT_KEY_LENGTH`] 校验，输出按 [`SCREEN_KEY_LEN`] 分配；
/// 两者一旦分叉，`HKDF expand` 会静默截断/填充，属于必须被构建挡住的错误。
const _: () = assert!(SCREEN_KEY_LEN == AGENT_KEY_LENGTH);

/// 一条屏幕通道的子密钥。
///
/// 由 per-agent 会话密钥派生，只用于 UDP 屏幕载荷的 AES-256-CTR 加解密。
///
/// - [`Drop`] 时自动清零，避免密钥残留在栈或堆上。
/// - [`std::fmt::Debug`] 只打印 `ScreenKey(<redacted>)`，防止误把密钥
///   带进日志或错误链。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct ScreenKey {
    /// 32 字节子密钥原文；不对外暴露，只在本模块内部喂给 AES。
    bytes: [u8; SCREEN_KEY_LEN],
}

impl ScreenKey {
    /// 从 agent 会话密钥与 `agent_id` 派生屏幕通道子密钥。
    ///
    /// `session_key` 必须是 32 字节（DEMON 主会话密钥的长度）；长度不对
    /// 直接报错，避免把口令、IV 之类的短材料误当密钥用。
    pub fn derive(session_key: &[u8], agent_id: u32) -> Result<Self, ScreenCryptoError> {
        if session_key.len() != AGENT_KEY_LENGTH {
            return Err(ScreenCryptoError::InvalidSessionKeyLength {
                expected: AGENT_KEY_LENGTH,
                actual: session_key.len(),
            });
        }

        // HKDF 的 extract 阶段用固定 salt，expand 阶段用 agent_id 做 info：
        // 同一 agent 的两次派生结果稳定，不同 agent 之间互相独立。
        let hk = Hkdf::<Sha256>::new(Some(SCREEN_KEY_SALT), session_key);
        let mut bytes = [0u8; SCREEN_KEY_LEN];
        hk.expand(&agent_id.to_be_bytes(), &mut bytes)
            .map_err(|_| ScreenCryptoError::HkdfExpand)?;

        Ok(Self { bytes })
    }

    /// 加密一条数据报：写包头 + 加密载荷，返回可直接交给 UDP 发送的字节。
    ///
    /// 载荷上限由 [`SCREEN_UDP_MAX_PAYLOAD`] 控制（1200 字节），超过就报错：
    /// 让调用方在切分片阶段就纠正，而不是发出一个必然被对端丢弃的包。
    pub fn seal(
        &self,
        header: &ScreenUdpHeader,
        payload: &[u8],
    ) -> Result<Vec<u8>, ScreenCryptoError> {
        if payload.len() > SCREEN_UDP_MAX_PAYLOAD {
            return Err(ScreenCryptoError::PayloadTooLarge {
                actual: payload.len(),
                max: SCREEN_UDP_MAX_PAYLOAD,
            });
        }

        // 头先序列化：`write_to` 会校验 frag_idx < frag_cnt，非法组合在这里
        // 就被挡住，不会带着坏头进入加密步骤。
        let mut header_bytes = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut header_bytes)?;

        // IV 由 (类型, frame_seq, frag_idx) 决定，收发两侧都能从头里独立
        // 算出来，不需要在包外再传任何随机数。
        let iv = packet_iv(header.datagram_type, header.frame_seq, header.frag_idx);
        let ciphertext = encrypt_agent_data_at_offset(&self.bytes, &iv, 0, payload)?;

        let mut datagram = Vec::with_capacity(SCREEN_UDP_HEADER_LEN + ciphertext.len());
        datagram.extend_from_slice(&header_bytes);
        datagram.extend_from_slice(&ciphertext);
        Ok(datagram)
    }

    /// 解密一条数据报，返回解析好的包头与明文载荷。
    ///
    /// 顺序固定为「先解析头，再解密」：头是明文，解析失败（截断、类型未知、
    /// 分片越界）时不必浪费一次 AES 运算。
    ///
    /// 错误只代表「这个包不可用」，调用方应丢包并计入协议错误，不要重试；
    /// 真正的重传由 NACK / IDR 请求那套机制负责。
    pub fn open(&self, datagram: &[u8]) -> Result<(ScreenUdpHeader, Vec<u8>), ScreenCryptoError> {
        let (header, payload) = ScreenUdpHeader::parse(datagram)?;
        // 类型从明文头里读，与发送端 seal 时用的是同一个值，因此 IV 必然一致。
        let iv = packet_iv(header.datagram_type, header.frame_seq, header.frag_idx);
        let plaintext = decrypt_agent_data_at_offset(&self.bytes, &iv, 0, payload)?;
        Ok((header, plaintext))
    }
}

impl std::fmt::Debug for ScreenKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 只留类型名：密钥原文绝不能因为一次 `{:?}` 出现在日志里。
        f.write_str("ScreenKey(<redacted>)")
    }
}

/// 计算某个数据报的 CTR 初始向量。
///
/// 128 位 IV 的高 64 位恒 0，低 64 位是
/// [`ctr_nonce_typed`] 的大端字节序。这样 `block_offset` 永远是 0，
/// 计数器唯一性由 `(数据报类型, frame_seq, frag_idx)` 三者共同保证。
pub const fn packet_iv(
    datagram_type: ScreenUdpDatagramType,
    frame_seq: u32,
    frag_idx: u16,
) -> [u8; SCREEN_IV_LEN] {
    let nonce = ctr_nonce_typed(datagram_type, frame_seq, frag_idx).to_be_bytes();
    [
        0, 0, 0, 0, 0, 0, 0, 0, nonce[0], nonce[1], nonce[2], nonce[3], nonce[4], nonce[5],
        nonce[6], nonce[7],
    ]
}

/// 屏幕通道加密相关的错误。
#[derive(Debug, thiserror::Error)]
pub enum ScreenCryptoError {
    /// 传入的会话密钥长度不是 32 字节。
    #[error("screen session key must be {expected} bytes, got {actual}")]
    InvalidSessionKeyLength {
        /// 期望长度，固定为 [`AGENT_KEY_LENGTH`]。
        expected: usize,
        /// 调用方实际传入的长度。
        actual: usize,
    },
    /// 包头不合法（截断、类型未知、分片下标越界、载荷超限）。
    #[error("invalid screen udp header: {0}")]
    Header(#[from] ScreenUdpHeaderError),
    /// 明文载荷超过单个数据报上限。
    #[error("screen payload too large: {actual} > {max}")]
    PayloadTooLarge {
        /// 调用方给的载荷长度。
        actual: usize,
        /// 允许的上限，即 [`SCREEN_UDP_MAX_PAYLOAD`]。
        max: usize,
    },
    /// HKDF expand 失败；正常参数下不会发生，属于编程错误。
    #[error("screen key derivation failed: HKDF expand rejected output length")]
    HkdfExpand,
    /// 底层 AES-CTR 报错（密钥/IV 长度或计数器溢出）。
    #[error("screen payload cipher failed: {0}")]
    Cipher(#[from] CryptoError),
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::screen::udp_header::{
        SCREEN_UDP_FLAG_IDR, SCREEN_UDP_FLAG_LAST_FRAG, ScreenUdpDatagramType,
    };

    /// 32 字节测试会话密钥；取值随意但固定，保证测试可复现。
    const SESSION_KEY: [u8; AGENT_KEY_LENGTH] = [0x5Au8; AGENT_KEY_LENGTH];

    /// 测试用 agent 标识。
    const AGENT_ID: u32 = 0x00C0_FFEE;

    /// 造一条数据片头。
    fn data_header(frame_seq: u32, frag_idx: u16, frag_cnt: u16) -> ScreenUdpHeader {
        ScreenUdpHeader::new(
            ScreenUdpDatagramType::Data,
            SCREEN_UDP_FLAG_IDR | SCREEN_UDP_FLAG_LAST_FRAG,
            AGENT_ID,
            frame_seq,
            frag_idx,
            frag_cnt,
        )
    }

    /// 造一把测试密钥。
    fn key() -> ScreenKey {
        ScreenKey::derive(&SESSION_KEY, AGENT_ID).unwrap()
    }

    #[test]
    fn packet_iv_places_nonce_in_low_64_bits() {
        // nonce = (0x0102_0304 << 18) | (0 << 16) | 0x0506 = 0x0408_0C10_0506，
        // 按 u64 大端铺满低 8 字节；高 8 字节必须全 0。
        let iv = packet_iv(ScreenUdpDatagramType::Data, 0x0102_0304, 0x0506);
        assert_eq!(&iv[..8], &[0u8; 8]);
        assert_eq!(&iv[8..], &[0x00, 0x00, 0x04, 0x08, 0x0C, 0x10, 0x05, 0x06]);
    }

    #[test]
    fn packet_iv_changes_with_frame_and_fragment() {
        let base = packet_iv(ScreenUdpDatagramType::Data, 7, 0);
        assert_ne!(base, packet_iv(ScreenUdpDatagramType::Data, 8, 0));
        assert_ne!(base, packet_iv(ScreenUdpDatagramType::Data, 7, 1));
        // (frame_seq, frag_idx) 在类型固定时仍是双射，跨帧同片号必然不同。
        assert_ne!(
            packet_iv(ScreenUdpDatagramType::Data, 1, 0),
            packet_iv(ScreenUdpDatagramType::Data, 0, 1)
        );
    }

    /// 同一帧序号下，控制包与数据帧首片必须用不同 keystream。
    ///
    /// 回归测试，钉住历史上的缺陷：IV 只由 `(frame_seq, frag_idx)` 决定时，
    /// 「序号 7 的 IDR 请求（4 字节载荷）」与「序号 7 数据帧第 0 片的前 4
    /// 字节」共用同一段 keystream，两段密文异或即得两段明文的异或。
    #[test]
    fn control_and_data_packets_do_not_share_keystream() {
        let key = key();
        // 同样的明文、同样的帧序号、同样的片号，只有数据报类型不同。
        let plaintext = [0x11u8, 0x22, 0x33, 0x44];
        let idr_header =
            ScreenUdpHeader::new(ScreenUdpDatagramType::IdrRequest, 0, AGENT_ID, 7, 0, 1);
        let data_header = ScreenUdpHeader::new(ScreenUdpDatagramType::Data, 0, AGENT_ID, 7, 0, 1);

        let idr = key.seal(&idr_header, &plaintext).unwrap();
        let data = key.seal(&data_header, &plaintext).unwrap();
        // 两个数据报头长度相同，密文起始位置相同；前 4 字节必须不同。
        assert_ne!(
            &idr[SCREEN_UDP_HEADER_LEN..],
            &data[SCREEN_UDP_HEADER_LEN..],
            "控制包与数据帧在同一序号上复用了 keystream"
        );
    }

    #[test]
    fn seal_then_open_round_trips_payload() {
        let key = key();
        let header = data_header(42, 0, 1);
        let payload = b"smartlink-screen-frame";

        let datagram = key.seal(&header, payload).unwrap();
        assert_eq!(datagram.len(), SCREEN_UDP_HEADER_LEN + payload.len());

        let (opened_header, opened_payload) = key.open(&datagram).unwrap();
        assert_eq!(opened_header, header);
        assert_eq!(opened_payload, payload);
    }

    #[test]
    fn round_trips_empty_keepalive_payload() {
        let key = key();
        let header =
            ScreenUdpHeader::new(ScreenUdpDatagramType::KeepAlive, 0, AGENT_ID, 9001, 0, 1);

        let datagram = key.seal(&header, &[]).unwrap();
        // 空载荷只产生包头，没有任何密文字节。
        assert_eq!(datagram.len(), SCREEN_UDP_HEADER_LEN);

        let (opened_header, opened_payload) = key.open(&datagram).unwrap();
        assert_eq!(opened_header, header);
        assert!(opened_payload.is_empty());
    }

    #[test]
    fn round_trips_max_payload() {
        let key = key();
        let header = data_header(43, 0, 1);
        let payload: Vec<u8> = (0..SCREEN_UDP_MAX_PAYLOAD).map(|i| (i % 251) as u8).collect();

        let datagram = key.seal(&header, &payload).unwrap();
        assert_eq!(datagram.len(), SCREEN_UDP_HEADER_LEN + SCREEN_UDP_MAX_PAYLOAD);

        let (_, opened) = key.open(&datagram).unwrap();
        assert_eq!(opened, payload);
    }

    #[test]
    fn same_payload_encrypts_differently_per_fragment() {
        let key = key();
        let payload = b"identical-slice";
        let first = key.seal(&data_header(100, 0, 2), payload).unwrap();
        let second = key.seal(&data_header(100, 1, 2), payload).unwrap();

        // 明文相同、IV 不同 -> 密文必须不同，否则说明 IV 没算对。
        assert_ne!(first[SCREEN_UDP_HEADER_LEN..], second[SCREEN_UDP_HEADER_LEN..]);

        // 两条都能各自解回原文。
        assert_eq!(key.open(&first).unwrap().1, payload);
        assert_eq!(key.open(&second).unwrap().1, payload);
    }

    #[test]
    fn header_prefix_is_not_touched_by_sealing() {
        let key = key();
        let header = data_header(77, 1, 3);
        let mut expected = [0u8; SCREEN_UDP_HEADER_LEN];
        header.write_to(&mut expected).unwrap();

        let datagram = key.seal(&header, b"payload").unwrap();
        assert_eq!(&datagram[..SCREEN_UDP_HEADER_LEN], &expected[..]);
    }

    #[test]
    fn wrong_key_produces_garbage_but_does_not_panic() {
        let sender = key();
        let receiver = ScreenKey::derive(&SESSION_KEY, AGENT_ID + 1).unwrap();
        let payload = b"screen-frame-secret";

        let datagram = sender.seal(&data_header(5, 0, 1), payload).unwrap();
        let (_, opened) = receiver.open(&datagram).unwrap();

        assert_eq!(opened.len(), payload.len());
        assert_ne!(opened, payload);
    }

    #[test]
    fn derive_is_sensitive_to_agent_id_and_session_key() {
        let base = ScreenKey::derive(&SESSION_KEY, AGENT_ID).unwrap();
        let other_agent = ScreenKey::derive(&SESSION_KEY, AGENT_ID + 1).unwrap();
        let mut other_session = SESSION_KEY;
        other_session[0] ^= 0xFF;
        let other_key = ScreenKey::derive(&other_session, AGENT_ID).unwrap();

        assert_ne!(base.bytes, other_agent.bytes);
        assert_ne!(base.bytes, other_key.bytes);
        // 同一输入派生两次必须稳定，否则收发两侧对不上。
        assert_eq!(base.bytes, ScreenKey::derive(&SESSION_KEY, AGENT_ID).unwrap().bytes);
    }

    #[test]
    fn derive_rejects_wrong_session_key_length() {
        let err = ScreenKey::derive(&[0u8; AGENT_KEY_LENGTH - 1], AGENT_ID).unwrap_err();
        match err {
            ScreenCryptoError::InvalidSessionKeyLength { expected, actual } => {
                assert_eq!(expected, AGENT_KEY_LENGTH);
                assert_eq!(actual, AGENT_KEY_LENGTH - 1);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn seal_rejects_oversized_payload() {
        let key = key();
        let payload = vec![0u8; SCREEN_UDP_MAX_PAYLOAD + 1];
        let err = key.seal(&data_header(1, 0, 1), &payload).unwrap_err();
        match err {
            ScreenCryptoError::PayloadTooLarge { actual, max } => {
                assert_eq!(actual, SCREEN_UDP_MAX_PAYLOAD + 1);
                assert_eq!(max, SCREEN_UDP_MAX_PAYLOAD);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn open_rejects_truncated_datagram() {
        let key = key();
        let err = key.open(&[0u8; SCREEN_UDP_HEADER_LEN - 1]).unwrap_err();
        assert!(matches!(err, ScreenCryptoError::Header(ScreenUdpHeaderError::TooShort { .. })));
    }

    #[test]
    fn open_rejects_unknown_datagram_type() {
        let key = key();
        let mut datagram = key.seal(&data_header(1, 0, 1), b"x").unwrap();
        datagram[0] = 0xFE;

        let err = key.open(&datagram).unwrap_err();
        assert!(matches!(err, ScreenCryptoError::Header(ScreenUdpHeaderError::UnknownType(0xFE))));
    }

    #[test]
    fn debug_output_redacts_key_bytes() {
        let text = format!("{:?}", key());
        assert_eq!(text, "ScreenKey(<redacted>)");
        // 防御性检查：任何一段十六进制形式的密钥都不该出现在输出里。
        assert!(!text.contains("5a"));
    }

    #[test]
    fn packet_iv_grid_is_pairwise_unique() {
        use std::collections::HashSet;
        // 类型固定时 (frame_seq, frag_idx) 是双射，任意两对组合都不允许撞 IV。
        let mut seen = HashSet::new();
        for frame_seq in 0..64u32 {
            for frag_idx in 0..64u16 {
                assert!(
                    seen.insert(packet_iv(ScreenUdpDatagramType::Data, frame_seq, frag_idx)),
                    "IV 重复: {frame_seq}/{frag_idx}"
                );
            }
        }
        assert_eq!(seen.len(), 64 * 64);
    }

    #[test]
    fn packet_iv_at_u32_max_and_zero_differ() {
        let last = packet_iv(ScreenUdpDatagramType::Data, u32::MAX, 0);
        let first = packet_iv(ScreenUdpDatagramType::Data, 0, 0);
        assert_ne!(last, first);
        assert_eq!(last.len(), SCREEN_IV_LEN);
        assert_eq!(first.len(), SCREEN_IV_LEN);
    }

    #[test]
    fn packet_iv_accepts_max_fragment_without_assertion() {
        // 疑似缺陷钉住：文档要求 debug 构建断言 frag_idx < 65536，
        // 但本模块没有任何 debug_assert；u16::MAX 会正常返回 IV。
        let iv = packet_iv(ScreenUdpDatagramType::Data, 0, u16::MAX);
        assert_eq!(&iv[8..], &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF]);
    }
}
