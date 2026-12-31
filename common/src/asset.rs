//! Master → agent 资产下发协议（BOF、后续插件等共享）。
//!
//! 线格式（全部小端）：
//! `[version u8 = 1][op u8][name_len u16][name utf8][sha256 32][data_len u32][data]`
//! - `PUT` 携带 `data_len` 与数据；`GET` 只带名字，用于查询资产是否存在。
//! - 资产以逻辑槽位名（如 `fs` / `proc`）索引，同时校验内容的 SHA-256，
//!   这样 BOF 重新编译后不需要同步改 agent 里的硬编码哈希。

use sha2::{Digest, Sha256};

/// 当前资产协议版本。
pub const ASSET_PROTOCOL_VERSION: u8 = 1;
/// 资产 SHA-256 长度（字节）。
pub const ASSET_ID_LEN: usize = 32;
/// 单个资产允许的最大字节数（1 MiB，足够覆盖当前所有 BOF）。
pub const MAX_ASSET_BYTES: usize = 1024 * 1024;
/// 逻辑槽位名最大长度（字节）。
pub const MAX_ASSET_NAME_LEN: usize = 32;

/// `op`：下发资产。
pub const ASSET_OP_PUT: u8 = 1;
/// `op`：查询资产是否已就位。
pub const ASSET_OP_GET: u8 = 2;

/// 固定头：version + op + name_len + name。
const HEADER_PREFIX_LEN: usize = 1 + 1 + 2;
/// `PUT` 固定后缀长度：sha256 + data_len。
const PUT_SUFFIX_LEN: usize = ASSET_ID_LEN + 4;

/// 资产协议解析错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetProtocolError {
    /// 载荷比固定头还短。
    TooShort,
    /// 协议版本不是 [`ASSET_PROTOCOL_VERSION`]。
    UnsupportedVersion(u8),
    /// 未知操作码。
    UnknownOp(u8),
    /// 槽位名不是合法 UTF-8。
    InvalidName,
    /// 槽位名为空、过长或包含不允许的字符。
    InvalidSlot,
    /// 单个资产超过 [`MAX_ASSET_BYTES`]。
    TooLarge,
    /// 长度字段与实际载荷不一致。
    LengthMismatch,
    /// 数据的 SHA-256 与随包 id 不一致。
    HashMismatch,
}

impl core::fmt::Display for AssetProtocolError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooShort => write!(f, "asset payload too short"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported asset protocol version {version}")
            }
            Self::UnknownOp(op) => write!(f, "unknown asset operation {op}"),
            Self::InvalidName => write!(f, "asset slot name is not valid UTF-8"),
            Self::InvalidSlot => {
                write!(f, "asset slot name is empty, too long, or has invalid chars")
            }
            Self::TooLarge => write!(f, "asset exceeds maximum size"),
            Self::LengthMismatch => write!(f, "asset length field does not match payload"),
            Self::HashMismatch => write!(f, "asset sha256 does not match data"),
        }
    }
}

/// 解析后的资产消息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetMessage<'a> {
    /// 下发/更新一个资产。
    Put {
        /// 逻辑槽位名。
        name: &'a str,
        /// 内容 SHA-256。
        id: [u8; ASSET_ID_LEN],
        /// 资产内容。
        data: &'a [u8],
    },
    /// 查询一个资产是否存在。
    Get {
        /// 逻辑槽位名。
        name: &'a str,
    },
}

/// 计算资产内容的 SHA-256。
#[must_use]
pub fn sha256_id(data: &[u8]) -> [u8; ASSET_ID_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// 构造 `PUT` 载荷；超过大小上限或槽位名非法时返回错误。
pub fn encode_put(name: &str, data: &[u8]) -> Result<Vec<u8>, AssetProtocolError> {
    validate_slot(name)?;
    if data.len() > MAX_ASSET_BYTES {
        return Err(AssetProtocolError::TooLarge);
    }
    let data_len = u32::try_from(data.len()).map_err(|_| AssetProtocolError::TooLarge)?;
    let name_len = u16::try_from(name.len()).map_err(|_| AssetProtocolError::InvalidSlot)?;
    let id = sha256_id(data);
    let mut payload =
        Vec::with_capacity(HEADER_PREFIX_LEN + name.len() + PUT_SUFFIX_LEN + data.len());
    payload.push(ASSET_PROTOCOL_VERSION);
    payload.push(ASSET_OP_PUT);
    payload.extend_from_slice(&name_len.to_le_bytes());
    payload.extend_from_slice(name.as_bytes());
    payload.extend_from_slice(&id);
    payload.extend_from_slice(&data_len.to_le_bytes());
    payload.extend_from_slice(data);
    Ok(payload)
}

/// 构造 `GET` 载荷。
pub fn encode_get(name: &str) -> Result<Vec<u8>, AssetProtocolError> {
    validate_slot(name)?;
    let name_len = u16::try_from(name.len()).map_err(|_| AssetProtocolError::InvalidSlot)?;
    let mut payload = Vec::with_capacity(HEADER_PREFIX_LEN + name.len());
    payload.push(ASSET_PROTOCOL_VERSION);
    payload.push(ASSET_OP_GET);
    payload.extend_from_slice(&name_len.to_le_bytes());
    payload.extend_from_slice(name.as_bytes());
    Ok(payload)
}

/// 解析资产消息；`PUT` 会顺带校验 SHA-256。
pub fn decode_asset(payload: &[u8]) -> Result<AssetMessage<'_>, AssetProtocolError> {
    if payload.len() < HEADER_PREFIX_LEN {
        return Err(AssetProtocolError::TooShort);
    }
    let version = payload[0];
    if version != ASSET_PROTOCOL_VERSION {
        return Err(AssetProtocolError::UnsupportedVersion(version));
    }
    let op = payload[1];
    let name_len = usize::from(u16::from_le_bytes([payload[2], payload[3]]));
    let name_end = HEADER_PREFIX_LEN.checked_add(name_len).ok_or(AssetProtocolError::TooShort)?;
    if payload.len() < name_end {
        return Err(AssetProtocolError::TooShort);
    }
    let name = core::str::from_utf8(&payload[HEADER_PREFIX_LEN..name_end])
        .map_err(|_| AssetProtocolError::InvalidName)?;
    validate_slot(name)?;
    let rest = &payload[name_end..];
    match op {
        ASSET_OP_GET => {
            if !rest.is_empty() {
                return Err(AssetProtocolError::LengthMismatch);
            }
            Ok(AssetMessage::Get { name })
        }
        ASSET_OP_PUT => {
            if rest.len() < PUT_SUFFIX_LEN {
                return Err(AssetProtocolError::TooShort);
            }
            let mut id = [0u8; ASSET_ID_LEN];
            id.copy_from_slice(&rest[..ASSET_ID_LEN]);
            let data_len = u32::from_le_bytes([
                rest[ASSET_ID_LEN],
                rest[ASSET_ID_LEN + 1],
                rest[ASSET_ID_LEN + 2],
                rest[ASSET_ID_LEN + 3],
            ]) as usize;
            let data = &rest[PUT_SUFFIX_LEN..];
            if data.len() != data_len {
                return Err(AssetProtocolError::LengthMismatch);
            }
            if data.len() > MAX_ASSET_BYTES {
                return Err(AssetProtocolError::TooLarge);
            }
            if sha256_id(data) != id {
                return Err(AssetProtocolError::HashMismatch);
            }
            Ok(AssetMessage::Put { name, id, data })
        }
        other => Err(AssetProtocolError::UnknownOp(other)),
    }
}

/// 槽位名只允许 ASCII 字母、数字、下划线、连字符，且非空、不超过上限。
fn validate_slot(name: &str) -> Result<(), AssetProtocolError> {
    if name.is_empty() || name.len() > MAX_ASSET_NAME_LEN {
        return Err(AssetProtocolError::InvalidSlot);
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(AssetProtocolError::InvalidSlot);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_round_trips_and_verifies_hash() {
        let data = b"sample bof bytes";
        let payload = encode_put("fs", data).expect("encode");
        let AssetMessage::Put { name, id, data: decoded } = decode_asset(&payload).expect("decode")
        else {
            panic!("expected Put");
        };
        assert_eq!(name, "fs");
        assert_eq!(decoded, data);
        assert_eq!(id, sha256_id(data));
    }

    #[test]
    fn get_round_trips() {
        let payload = encode_get("proc").expect("encode");
        assert_eq!(decode_asset(&payload), Ok(AssetMessage::Get { name: "proc" }));
    }

    #[test]
    fn corrupt_data_is_rejected() {
        let mut payload = encode_put("fs", b"sample").expect("encode");
        let last = payload.len() - 1;
        payload[last] ^= 0x01;
        assert_eq!(decode_asset(&payload), Err(AssetProtocolError::HashMismatch));
    }

    #[test]
    fn invalid_slot_names_are_rejected() {
        for name in ["", "../fs", "fs/proc", &"a".repeat(MAX_ASSET_NAME_LEN + 1)] {
            assert!(encode_put(name, b"x").is_err(), "slot {name:?} must be rejected");
        }
    }

    #[test]
    fn oversize_asset_is_rejected() {
        let data = vec![0u8; MAX_ASSET_BYTES + 1];
        assert_eq!(encode_put("fs", &data), Err(AssetProtocolError::TooLarge));
    }

    #[test]
    fn truncated_payloads_are_rejected() {
        let payload = encode_put("fs", b"sample").expect("encode");
        for len in 0..payload.len() {
            assert!(decode_asset(&payload[..len]).is_err(), "len {len} must be rejected");
        }
    }
}
