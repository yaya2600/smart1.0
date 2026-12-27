//! ECDH 注册元数据解析与共享初始化类型。
//!
//! 经典 Demon 传输解析器已随 Native Wire v3 切换删除；本模块只保留三端
//! ECDH 注册共用的元数据解析、扩展标志常量与回调包类型。

use red_cell_common::AgentEncryptionInfo;
use red_cell_common::AgentRecord;
use red_cell_common::demon::{DemonCommand, DemonProtocolError};
use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::warn;
use zeroize::Zeroizing;

use crate::platform::{basename, os_version_label, process_arch_label, windows_arch_label};

/// 扩展标志：请求单调（非 legacy）CTR 模式。
pub const INIT_EXT_MONOTONIC_CTR: u32 = 1 << 0;

/// 扩展标志：回调序列号防重放保护。
pub const INIT_EXT_SEQ_PROTECTED: u32 = 1 << 1;

/// 扩展标志：内层命令载荷使用大端编码（Archon 家族标记）。
pub const INIT_EXT_ARCHON_BODY_BE: u32 = 1 << 2;

/// 历史初始化密钥配置；Native Wire v3 已不使用 HKDF 初始化秘密，
/// 但监听器配置与 dispatch 上下文仍保留该类型以维持配置兼容。
#[derive(Clone, Debug)]
pub enum DemonInitSecretConfig {
    /// 无初始化秘密。
    None,
    /// 单个未版本化秘密。
    Unversioned(Zeroizing<Vec<u8>>),
    /// 多版本秘密列表。
    Versioned(Vec<(u8, Zeroizing<Vec<u8>>)>),
}

/// 一条已解析的回调包。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemonCallbackPackage {
    /// 原始命令标识。
    pub command_id: u32,
    /// 关联请求标识。
    pub request_id: u32,
    /// 原始载荷字节。
    pub payload: Vec<u8>,
}

impl DemonCallbackPackage {
    /// 尝试把命令标识转换为已知的 Demon 命令枚举。
    pub fn command(&self) -> Result<DemonCommand, DemonProtocolError> {
        self.command_id.try_into()
    }
}

/// ECDH 注册元数据解析错误。
#[derive(Debug, Error)]
pub enum AgentMetadataError {
    /// 元数据字段非法或缺失。
    #[error("invalid agent metadata: {0}")]
    Invalid(&'static str),
    /// 读取字段时缓冲区不足。
    #[error("agent metadata buffer too short: {context} expected {expected}, actual {actual}")]
    BufferTooShort {
        /// 字段名。
        context: &'static str,
        /// 期望字节数。
        expected: usize,
        /// 实际剩余字节数。
        actual: usize,
    },
}

fn read_fixed<const N: usize>(
    bytes: &[u8],
    offset: &mut usize,
    context: &'static str,
) -> Result<[u8; N], AgentMetadataError> {
    let remaining = bytes.len().saturating_sub(*offset);
    if remaining < N {
        return Err(AgentMetadataError::BufferTooShort { context, expected: N, actual: remaining });
    }
    let value: [u8; N] = bytes[*offset..*offset + N].try_into().map_err(|_| {
        AgentMetadataError::BufferTooShort { context, expected: N, actual: remaining }
    })?;
    *offset += N;
    Ok(value)
}

fn read_u32_be(
    bytes: &[u8],
    offset: &mut usize,
    context: &'static str,
) -> Result<u32, AgentMetadataError> {
    Ok(u32::from_be_bytes(read_fixed::<4>(bytes, offset, context)?))
}

fn read_u64_be(
    bytes: &[u8],
    offset: &mut usize,
    context: &'static str,
) -> Result<u64, AgentMetadataError> {
    Ok(u64::from_be_bytes(read_fixed::<8>(bytes, offset, context)?))
}

fn read_length_prefixed_bytes_be(
    bytes: &[u8],
    offset: &mut usize,
    context: &'static str,
) -> Result<Vec<u8>, AgentMetadataError> {
    let len = usize::try_from(read_u32_be(bytes, offset, context)?)
        .map_err(|_| AgentMetadataError::Invalid("length conversion overflow"))?;
    let remaining = bytes.len().saturating_sub(*offset);
    if remaining < len {
        return Err(AgentMetadataError::BufferTooShort {
            context,
            expected: len,
            actual: remaining,
        });
    }
    let value = bytes[*offset..*offset + len].to_vec();
    *offset += len;
    Ok(value)
}

fn read_length_prefixed_string_be(
    bytes: &[u8],
    offset: &mut usize,
    context: &'static str,
) -> Result<String, AgentMetadataError> {
    let raw = read_length_prefixed_bytes_be(bytes, offset, context)?;
    Ok(String::from_utf8_lossy(&raw).trim_end_matches('\0').to_owned())
}

fn read_length_prefixed_utf16_be(
    bytes: &[u8],
    offset: &mut usize,
    context: &'static str,
) -> Result<String, AgentMetadataError> {
    let raw = read_length_prefixed_bytes_be(bytes, offset, context)?;
    if raw.len() % 2 != 0 {
        return Err(AgentMetadataError::Invalid("utf16 field length must be even"));
    }
    let words: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    Ok(String::from_utf16_lossy(&words).trim_end_matches('\0').to_owned())
}

/// 解析 ECDH 注册元数据（agent → teamserver）。
///
/// 返回 `(agent_record, legacy_ctr, seq_protected)`。
pub fn parse_ecdh_agent_metadata(
    metadata: &[u8],
    external_ip: &str,
    now: OffsetDateTime,
) -> Result<(AgentRecord, bool, bool), AgentMetadataError> {
    let mut offset = 0_usize;

    let agent_id = read_u32_be(metadata, &mut offset, "ecdh init agent_id")?;
    if agent_id == 0 {
        warn!("rejecting ECDH registration with reserved agent_id 0x00000000");
        return Err(AgentMetadataError::Invalid("agent_id 0 is reserved and not allowed"));
    }
    let hostname = read_length_prefixed_string_be(metadata, &mut offset, "hostname")?;
    let username = read_length_prefixed_string_be(metadata, &mut offset, "username")?;
    let domain_name = read_length_prefixed_string_be(metadata, &mut offset, "domain name")?;
    let internal_ip = read_length_prefixed_string_be(metadata, &mut offset, "internal ip")?;
    let process_path = read_length_prefixed_utf16_be(metadata, &mut offset, "process path")?;
    let process_pid = read_u32_be(metadata, &mut offset, "process pid")?;
    let process_tid = read_u32_be(metadata, &mut offset, "process tid")?;
    let process_ppid = read_u32_be(metadata, &mut offset, "process ppid")?;
    let process_arch = read_u32_be(metadata, &mut offset, "process arch")?;
    let elevated = read_u32_be(metadata, &mut offset, "elevated")? != 0;
    let base_address = read_u64_be(metadata, &mut offset, "base address")?;
    let os_major = read_u32_be(metadata, &mut offset, "os major")?;
    let os_minor = read_u32_be(metadata, &mut offset, "os minor")?;
    let os_product_type = read_u32_be(metadata, &mut offset, "os product type")?;
    let os_service_pack = read_u32_be(metadata, &mut offset, "os service pack")?;
    let os_build = read_u32_be(metadata, &mut offset, "os build")?;
    let os_arch = read_u32_be(metadata, &mut offset, "os arch")?;
    let sleep_delay = read_u32_be(metadata, &mut offset, "sleep delay")?;
    let sleep_jitter = read_u32_be(metadata, &mut offset, "sleep jitter")?;
    let kill_date_raw = read_u64_be(metadata, &mut offset, "kill date")?;
    let working_hours =
        i32::from_be_bytes(read_fixed::<4>(metadata, &mut offset, "working hours")?);

    let mut archon_body_be = false;
    let (legacy_ctr, seq_protected) = if metadata.len() - offset >= 4 {
        let ext_flags = read_u32_be(metadata, &mut offset, "init extension flags")?;
        let monotonic = ext_flags & INIT_EXT_MONOTONIC_CTR != 0;
        let seq_prot = ext_flags & INIT_EXT_SEQ_PROTECTED != 0;
        archon_body_be = ext_flags & INIT_EXT_ARCHON_BODY_BE != 0;
        (!monotonic, seq_prot)
    } else {
        (true, false)
    };

    if offset < metadata.len() {
        let trailing = metadata.len() - offset;
        warn!(
            agent_id = format_args!("0x{agent_id:08X}"),
            trailing_bytes = trailing,
            "rejecting ECDH registration with trailing bytes after extension flags"
        );
        return Err(AgentMetadataError::Invalid("trailing bytes after ECDH init metadata"));
    }

    let timestamp =
        now.format(&Rfc3339).map_err(|_| AgentMetadataError::Invalid("invalid timestamp"))?;
    let kill_date = match kill_date_raw {
        0 => None,
        value => Some(
            i64::try_from(value)
                .map_err(|_| AgentMetadataError::Invalid("kill date exceeds i64 range"))?,
        ),
    };

    let (os_version, os_build_label) = os_version_label(
        os_major,
        os_minor,
        os_product_type,
        os_service_pack,
        os_build,
        &process_path,
    );

    Ok((
        AgentRecord {
            agent_id,
            active: true,
            reason: String::new(),
            note: String::new(),
            encryption: AgentEncryptionInfo::default(),
            hostname,
            username,
            domain_name,
            external_ip: external_ip.to_owned(),
            internal_ip,
            process_name: basename(&process_path),
            process_path,
            base_address,
            process_pid,
            process_tid,
            process_ppid,
            process_arch: process_arch_label(process_arch).to_owned(),
            elevated,
            os_version,
            os_build: os_build_label,
            os_arch: windows_arch_label(os_arch).to_owned(),
            sleep_delay,
            sleep_jitter,
            kill_date,
            working_hours: (working_hours != 0).then_some(working_hours),
            first_call_in: timestamp.clone(),
            last_call_in: timestamp,
            archon_magic: archon_body_be.then_some(0),
        },
        legacy_ctr,
        seq_protected,
    ))
}
