//! KCP 数据报的 Native Wire v3 AES-256-GCM 封装。
//!
//! 线格式：`[lane tag: u8 = 0x04] | [nonce: 12] | [ciphertext + tag: 16]`。
//! AAD 是单字节 lane tag，载荷是完整的 KCP 段（段头 + 载荷）。每条数据报
//! 用随机 96-bit nonce，重传重新封装也天然得到新 nonce，不需要维护全局
//! 计数器或区分方向。

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use getrandom::fill as getrandom_fill;
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop};

use super::super::{TRANSPORT_LANE_KCP, TRANSPORT_LANE_TAG_LEN};
use super::{KCP_AUTH_TAG_LEN, KCP_NONCE_LEN};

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

    /// 加密一个完整的 KCP 段（段头 + 载荷），返回带 lane tag 的整条数据报。
    pub(crate) fn seal(&self, body: &[u8]) -> Option<Vec<u8>> {
        let mut nonce_bytes = [0u8; KCP_NONCE_LEN];
        getrandom_fill(&mut nonce_bytes).ok()?;
        let aad = [TRANSPORT_LANE_KCP];
        let ciphertext = self
            .cipher()
            .encrypt(Nonce::from_slice(&nonce_bytes), Payload { msg: body, aad: &aad })
            .ok()?;
        let mut out = Vec::with_capacity(TRANSPORT_LANE_TAG_LEN + KCP_NONCE_LEN + ciphertext.len());
        out.push(TRANSPORT_LANE_KCP);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Some(out)
    }

    /// 认证并解密一条 KCP 数据报，返回 KCP 段字节（不含 lane tag）。
    pub(crate) fn open(&self, datagram: &[u8]) -> Option<Vec<u8>> {
        if datagram.first().copied() != Some(TRANSPORT_LANE_KCP) {
            return None;
        }
        let sealed = &datagram[TRANSPORT_LANE_TAG_LEN..];
        if sealed.len() < KCP_NONCE_LEN + KCP_AUTH_TAG_LEN {
            return None;
        }
        let (nonce_bytes, ciphertext) = sealed.split_at(KCP_NONCE_LEN);
        let aad = [TRANSPORT_LANE_KCP];
        self.cipher()
            .decrypt(Nonce::from_slice(nonce_bytes), Payload { msg: ciphertext, aad: &aad })
            .ok()
    }

    /// 用本密钥构造 AES-256-GCM 实例；长度由类型固定，不可能失败。
    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&self.key))
    }
}
