//! KCP 数据报的 Native Wire v3 AES-256-GCM 封装。
//!
//! 线格式：`[lane tag: u8 = 0x04] | [agent_id: u32 LE] | [nonce: 12] | [ciphertext + tag: 16]`。
//! AAD 是 lane tag + agent_id（5 字节），载荷是完整的 KCP 段（段头 + 载荷）。
//! agent_id 明文用于服务端在屏幕 lane 未建链时冷启动路由；AEAD 认证它不可篡改。
//! 每条数据报用随机 96-bit nonce，重传重新封装也天然得到新 nonce。

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use getrandom::fill as getrandom_fill;
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop};

use super::super::{TRANSPORT_LANE_KCP, TRANSPORT_LANE_TAG_LEN};
use super::{KCP_AGENT_ID_LEN, KCP_AUTH_TAG_LEN, KCP_NONCE_LEN};

/// KCP 数据面子密钥长度，单位字节。
const KCP_KEY_LEN: usize = 32;

/// HKDF salt：与屏幕通道子密钥做域分隔。
const KCP_KEY_SALT: &[u8] = b"kcp-udp";

/// HKDF info：绑定 Native Wire v3 的 KCP lane。
const KCP_KEY_INFO: &[u8] = b"kcp-lane-v3";

/// 一条 KCP 会话的数据面密钥。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub(crate) struct KcpCrypto {
    /// 32 字节子密钥原文；不对外暴露，只在本模块内部喂给 AES。
    key: [u8; KCP_KEY_LEN],
}

impl KcpCrypto {
    /// 从会话标识（生产环境为 32 字节会话密钥）派生 KCP 子密钥。
    pub(crate) fn derive(session_id: &[u8]) -> Self {
        let hk = Hkdf::<Sha256>::new(Some(KCP_KEY_SALT), session_id);
        let mut key = [0u8; KCP_KEY_LEN];
        // 32 字节输出对 HKDF-SHA256 永远合法，expand 不会失败。
        let _ = hk.expand(KCP_KEY_INFO, &mut key);
        Self { key }
    }

    /// 加密一个完整的 KCP 段（段头 + 载荷），返回带 lane tag 与 agent_id 的整条数据报。
    pub(crate) fn seal(&self, agent_id: u32, body: &[u8]) -> Option<Vec<u8>> {
        let mut nonce_bytes = [0u8; KCP_NONCE_LEN];
        getrandom_fill(&mut nonce_bytes).ok()?;
        let mut aad = [0u8; TRANSPORT_LANE_TAG_LEN + KCP_AGENT_ID_LEN];
        aad[0] = TRANSPORT_LANE_KCP;
        aad[1..].copy_from_slice(&agent_id.to_le_bytes());
        let ciphertext = self
            .cipher()
            .encrypt(&Nonce::from(nonce_bytes), Payload { msg: body, aad: &aad })
            .ok()?;
        let mut out = Vec::with_capacity(
            TRANSPORT_LANE_TAG_LEN + KCP_AGENT_ID_LEN + KCP_NONCE_LEN + ciphertext.len(),
        );
        out.push(TRANSPORT_LANE_KCP);
        out.extend_from_slice(&agent_id.to_le_bytes());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Some(out)
    }

    /// 认证并解密一条 KCP 数据报，返回 `(agent_id, KCP 段字节)`。
    pub(crate) fn open(&self, datagram: &[u8]) -> Option<(u32, Vec<u8>)> {
        let agent_id = parse_kcp_agent_id(datagram)?;
        let sealed = &datagram[TRANSPORT_LANE_TAG_LEN + KCP_AGENT_ID_LEN..];
        if sealed.len() < KCP_NONCE_LEN + KCP_AUTH_TAG_LEN {
            return None;
        }
        let (nonce_bytes, ciphertext) = sealed.split_at(KCP_NONCE_LEN);
        let nonce_array: [u8; KCP_NONCE_LEN] = nonce_bytes.try_into().ok()?;
        let mut aad = [0u8; TRANSPORT_LANE_TAG_LEN + KCP_AGENT_ID_LEN];
        aad[1..].copy_from_slice(&agent_id.to_le_bytes());
        aad[0] = TRANSPORT_LANE_KCP;
        let body = self
            .cipher()
            .decrypt(&Nonce::from(nonce_array), Payload { msg: ciphertext, aad: &aad })
            .ok()?;
        Some((agent_id, body))
    }

    /// 用本密钥构造 AES-256-GCM 实例；长度由类型固定，不可能失败。
    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(&Key::<Aes256Gcm>::from(self.key))
    }
}

/// 从 KCP 数据报明文前缀读取 `agent_id`（仅用于路由，AEAD 解密时才认证）。
#[must_use]
pub fn parse_kcp_agent_id(datagram: &[u8]) -> Option<u32> {
    if datagram.first().copied() != Some(TRANSPORT_LANE_KCP) {
        return None;
    }
    if datagram.len() < TRANSPORT_LANE_TAG_LEN + KCP_AGENT_ID_LEN {
        return None;
    }
    let bytes = &datagram[TRANSPORT_LANE_TAG_LEN..TRANSPORT_LANE_TAG_LEN + KCP_AGENT_ID_LEN];
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}
