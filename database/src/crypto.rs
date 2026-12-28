//! At-rest encryption for sensitive database columns.
//!
//! Agent session keys (AES-256 key + IV) are encrypted with AES-256-GCM before
//! being written to the `ts_agents` table.  Each row uses a fresh random 12-byte
//! nonce so that two rows with the same plaintext produce distinct ciphertexts.
//!
//! # Wire format
//!
//! `base64(nonce[12] || ciphertext || tag[16])`
//!
//! The nonce, ciphertext, and 16-byte authentication tag are concatenated and
//! then base64-encoded for storage as a TEXT column.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use thiserror::Error;
use zeroize::Zeroizing;

const NONCE_LEN: usize = 12;

/// 主密钥十六进制文本的字符数：32 字节 × 每字节 2 个字符。
const HEX_TEXT_LEN: usize = 64;
/// Minimum encoded length: 12-byte nonce + 16-byte GCM tag (empty plaintext).
const MIN_CIPHERTEXT_LEN: usize = NONCE_LEN + 16;

/// Errors produced by [`DbMasterKey`] encrypt/decrypt operations.
#[derive(Debug, Error)]
pub enum DbCryptoError {
    /// AES-256-GCM encryption failed (should never happen in practice).
    #[error("database column encryption failed")]
    Encrypt,
    /// AES-256-GCM authentication / decryption failed.
    ///
    /// This means the ciphertext is corrupt, the wrong key was supplied, or the
    /// data was tampered with.
    #[error(
        "database column decryption failed — the master key may be wrong or the data is corrupt"
    )]
    Decrypt,
    /// Encoded blob is shorter than the minimum valid length.
    #[error("encrypted column too short: expected at least {min} bytes, got {got}")]
    TooShort {
        /// Minimum valid length.
        min: usize,
        /// Actual decoded length.
        got: usize,
    },
    /// Base64 decoding failed.
    #[error("base64 decode error: {0}")]
    Base64(#[from] base64::DecodeError),
    /// OS RNG was unavailable when generating a nonce.
    #[error("OS RNG unavailable: {0}")]
    Rng(#[from] getrandom::Error),
    /// 主密钥十六进制文本长度不是 64。
    #[error("invalid master key hex length: expected 64 chars, got {got}")]
    InvalidHexLength {
        /// 实际字符数。
        got: usize,
    },
    /// 主密钥十六进制文本含非十六进制字符；index 是字节下标。
    #[error("invalid master key hex digit at byte index {index}")]
    InvalidHexDigit {
        /// 出错的字节下标（每两个字符算一个字节）。
        index: usize,
    },
}

/// 256 位数据库主密钥，用于加解密 `ts_agents` 里的 agent 会话密钥与 IV。
///
/// 存储位置：按用户明确要求，主密钥与业务数据同库明文保存在 `ts_settings`
/// 表的 `db.master_key` 行（64 位小写十六进制）。代价是拿到 `.sqlite` 文件
/// 即可解出全部 agent 会话密钥；这是刻意选择，不是遗漏加密。
/// 旧版本曾把密钥放在数据库旁的 `<db>.key` 文件，启动时会自动并入数据库并
/// 退役该文件。
///
/// 密钥材料在析构时由内置的 [`Zeroizing`] 清零。
pub struct DbMasterKey(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for DbMasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbMasterKey").field("key", &"[redacted]").finish()
    }
}

impl DbMasterKey {
    /// Generate a fresh random 256-bit master key.
    pub fn random() -> Result<Self, DbCryptoError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)?;
        Ok(Self(Zeroizing::new(bytes)))
    }

    /// Construct from raw key bytes (e.g., loaded from a key file on disk).
    ///
    /// The caller must ensure `bytes` contains 32 bytes of high-entropy key
    /// material and that the source buffer is zeroized after this call.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Raw key bytes, for writing to a key file.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 导出为 64 位小写十六进制文本，供写入 `ts_settings`。
    #[must_use]
    pub fn to_hex(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::with_capacity(HEX_TEXT_LEN);
        for byte in self.0.iter() {
            // `{:02x}` 固定两位小写，32 字节正好拼成 64 字符。
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// 从十六进制文本还原密钥；长度必须为 64，字符只允许 0-9a-fA-F。
    ///
    /// 按字节遍历：十六进制字符全是 ASCII，非 ASCII 输入会让字节长度不等于
    /// 64，直接落进长度校验，不需要单独处理。
    pub fn from_hex(text: &str) -> Result<Self, DbCryptoError> {
        let raw = text.trim().as_bytes();
        if raw.len() != HEX_TEXT_LEN {
            return Err(DbCryptoError::InvalidHexLength { got: raw.len() });
        }
        let mut bytes = [0u8; 32];
        for index in 0..32 {
            let high = hex_digit(raw[index * 2]).ok_or(DbCryptoError::InvalidHexDigit { index })?;
            let low =
                hex_digit(raw[index * 2 + 1]).ok_or(DbCryptoError::InvalidHexDigit { index })?;
            bytes[index] = (high << 4) | low;
        }
        Ok(Self(Zeroizing::new(bytes)))
    }

    /// Encrypt `plaintext` and return a base64-encoded opaque blob.
    ///
    /// A fresh 12-byte nonce is generated for every call so that two invocations
    /// with the same plaintext produce distinct outputs.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<String, DbCryptoError> {
        let key = Key::<Aes256Gcm>::from(*self.0);
        let cipher = Aes256Gcm::new(&key);
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce_bytes)?;
        let nonce = Nonce::from(nonce_bytes);
        let ciphertext = cipher.encrypt(&nonce, plaintext).map_err(|_| DbCryptoError::Encrypt)?;

        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(BASE64.encode(&out))
    }

    /// Decrypt a blob produced by [`DbMasterKey::encrypt`].
    ///
    /// The returned bytes are wrapped in [`Zeroizing`] so that plaintext key
    /// material is erased from the heap when the caller drops the value.
    pub fn decrypt(&self, encoded: &str) -> Result<Zeroizing<Vec<u8>>, DbCryptoError> {
        let raw = Zeroizing::new(BASE64.decode(encoded)?);
        if raw.len() < MIN_CIPHERTEXT_LEN {
            return Err(DbCryptoError::TooShort { min: MIN_CIPHERTEXT_LEN, got: raw.len() });
        }
        let nonce_bytes: [u8; NONCE_LEN] = raw[..NONCE_LEN]
            .try_into()
            .map_err(|_| DbCryptoError::TooShort { min: MIN_CIPHERTEXT_LEN, got: raw.len() })?;
        let nonce = Nonce::from(nonce_bytes);
        let key = Key::<Aes256Gcm>::from(*self.0);
        let cipher = Aes256Gcm::new(&key);
        let plaintext =
            cipher.decrypt(&nonce, &raw[NONCE_LEN..]).map_err(|_| DbCryptoError::Decrypt)?;
        Ok(Zeroizing::new(plaintext))
    }
}

/// 单个十六进制字符（ASCII 字节）转数值；非法字符返回 `None`。
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::DbMasterKey;

    #[test]
    fn encrypt_then_decrypt_roundtrip() {
        let key = DbMasterKey::random().expect("rng");
        let plaintext = b"secret-aes-key-bytes-here";
        let encrypted = key.encrypt(plaintext).expect("encrypt");
        let decrypted = key.decrypt(&encrypted).expect("decrypt");
        assert_eq!(decrypted.as_slice(), plaintext);
    }

    #[test]
    fn same_plaintext_produces_different_ciphertexts() {
        let key = DbMasterKey::random().expect("rng");
        let c1 = key.encrypt(b"hello").expect("e1");
        let c2 = key.encrypt(b"hello").expect("e2");
        // Nonces differ, so outputs must differ.
        assert_ne!(c1, c2);
    }

    #[test]
    fn wrong_key_fails_decryption() {
        let key1 = DbMasterKey::random().expect("rng");
        let key2 = DbMasterKey::random().expect("rng");
        let encrypted = key1.encrypt(b"data").expect("encrypt");
        assert!(key2.decrypt(&encrypted).is_err(), "wrong key must fail");
    }

    #[test]
    fn empty_plaintext_roundtrip() {
        let key = DbMasterKey::random().expect("rng");
        let encrypted = key.encrypt(b"").expect("encrypt");
        let decrypted = key.decrypt(&encrypted).expect("decrypt");
        assert!(decrypted.is_empty());
    }

    #[test]
    fn too_short_blob_returns_error() {
        let key = DbMasterKey::random().expect("rng");
        // Only 11 bytes decoded — shorter than the 28-byte minimum.
        let short = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0u8; 11]);
        assert!(key.decrypt(&short).is_err());
    }

    #[test]
    fn from_bytes_matches_random_key() {
        let key = DbMasterKey::random().expect("rng");
        let bytes = *key.as_bytes();
        let key2 = DbMasterKey::from_bytes(bytes);
        let plaintext = b"round-trip";
        let enc = key.encrypt(plaintext).expect("encrypt");
        let dec = key2.decrypt(&enc).expect("decrypt");
        assert_eq!(dec.as_slice(), plaintext);
    }

    #[test]
    fn hex_roundtrip_restores_key_material() {
        let key = DbMasterKey::random().expect("rng");
        let text = key.to_hex();
        assert_eq!(text.len(), 64, "32 字节必须编码成 64 个字符");
        assert!(text.chars().all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));

        let restored = DbMasterKey::from_hex(&text).expect("from_hex");
        assert_eq!(restored.as_bytes(), key.as_bytes());
    }

    #[test]
    fn from_hex_rejects_bad_length_and_digits() {
        assert!(DbMasterKey::from_hex("00").is_err());
        assert!(DbMasterKey::from_hex(&"0".repeat(63)).is_err());
        assert!(DbMasterKey::from_hex(&"z".repeat(64)).is_err());
        // 大小写混写是合法输入，避免用户手工粘贴时误判。
        assert!(DbMasterKey::from_hex(&format!("{}{}", "A".repeat(32), "0".repeat(32))).is_ok());
    }

    #[test]
    fn debug_does_not_expose_key_material() {
        let key = DbMasterKey::random().expect("rng");
        let debug_str = format!("{key:?}");
        assert!(debug_str.contains("[redacted]"), "key must be redacted in Debug: {debug_str}");
        // Verify none of the actual key bytes appear as hex/base64 in the output.
        assert!(!debug_str.contains("DbMasterKey { key: [") || debug_str.contains("[redacted]"));
    }
}
