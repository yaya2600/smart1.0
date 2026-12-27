//! Shared agent metadata serialization for Native Wire v3 registration.

use thiserror::Error;

use crate::demon::DemonProtocolError;

/// Error type for agent-protocol serialization and parsing operations.
#[derive(Debug, Error)]
pub enum AgentProtocolError {
    /// A length field overflowed the 32-bit wire format.
    #[error("protocol error: {0}")]
    Protocol(#[from] DemonProtocolError),

    /// A cryptographic operation failed.
    #[error("crypto error: {0}")]
    Crypto(#[from] crate::crypto::CryptoError),

    /// The teamserver returned an unexpected or invalid response.
    #[error("invalid agent response: {0}")]
    InvalidResponse(&'static str),
}

/// Extension flag requesting monotonic CTR mode from the teamserver.
///
/// When set in the init metadata extension flags, the teamserver tracks
/// per-agent CTR block offsets instead of resetting to 0 on every message.
/// Must match the teamserver's `INIT_EXT_MONOTONIC_CTR` constant.
pub const INIT_EXT_MONOTONIC_CTR: u32 = 1 << 0;

/// Extension flag opting in to server-side sequence-number replay protection.
///
/// When set, the agent prefixes every callback payload (before encryption) with
/// an 8-byte little-endian monotonic sequence number.  The teamserver rejects
/// any callback whose decrypted sequence number is not strictly greater than the
/// last one it accepted for this agent.  Must match the teamserver's
/// `INIT_EXT_SEQ_PROTECTED` constant.
pub const INIT_EXT_SEQ_PROTECTED: u32 = 1 << 1;

/// Host metadata sent in the initial ECDH registration packet.
///
/// Fields are serialized in a specific big-endian wire order by
/// [`serialize_init_metadata`].
#[derive(Debug, Clone)]
pub struct AgentMetadata {
    /// Machine hostname.
    pub hostname: String,
    /// Effective username.
    pub username: String,
    /// Domain or workgroup name.
    pub domain_name: String,
    /// Best-effort internal IP address.
    pub internal_ip: String,
    /// Full path to the agent executable (sent as UTF-16LE on the wire).
    pub process_path: String,
    /// Current process identifier.
    pub process_pid: u32,
    /// Current thread identifier.
    pub process_tid: u32,
    /// Parent process identifier.
    pub process_ppid: u32,
    /// Process architecture (0=unknown, 1=x86, 2=x64, 3=IA64).
    pub process_arch: u32,
    /// Whether the agent is running with elevated/admin privileges.
    pub elevated: bool,
    /// Base address of the agent module.
    pub base_address: u64,
    /// OS major version.
    pub os_major: u32,
    /// OS minor version.
    pub os_minor: u32,
    /// OS product type.
    pub os_product_type: u32,
    /// OS service pack level.
    pub os_service_pack: u32,
    /// OS build number.
    pub os_build: u32,
    /// OS architecture (0=x86, 9=x64, 5=ARM, 12=ARM64, 6=Itanium).
    pub os_arch: u32,
    /// Sleep delay in seconds.
    pub sleep_delay: u32,
    /// Sleep jitter percentage.
    pub sleep_jitter: u32,
    /// Kill date as a Unix timestamp, or 0 for none.
    pub kill_date: u64,
    /// Working-hours bitmask, or 0 for disabled.
    pub working_hours: i32,
}

/// Serialize agent metadata for the ECDH registration packet.
///
/// Fields are big-endian length-prefixed strings/u32/u64; `process_path` uses
/// UTF-16LE with a big-endian byte-length prefix; trailing extension flags keep
/// the original layout expected by the teamserver parser.
pub fn serialize_init_metadata(
    agent_id: u32,
    m: &AgentMetadata,
) -> Result<Vec<u8>, AgentProtocolError> {
    let mut buf = Vec::with_capacity(256);

    buf.extend_from_slice(&agent_id.to_be_bytes());
    buf.extend_from_slice(&length_prefixed_bytes(m.hostname.as_bytes())?);
    buf.extend_from_slice(&length_prefixed_bytes(m.username.as_bytes())?);
    buf.extend_from_slice(&length_prefixed_bytes(m.domain_name.as_bytes())?);
    buf.extend_from_slice(&length_prefixed_bytes(m.internal_ip.as_bytes())?);
    buf.extend_from_slice(&length_prefixed_utf16le(&m.process_path)?);
    buf.extend_from_slice(&m.process_pid.to_be_bytes());
    buf.extend_from_slice(&m.process_tid.to_be_bytes());
    buf.extend_from_slice(&m.process_ppid.to_be_bytes());
    buf.extend_from_slice(&m.process_arch.to_be_bytes());
    buf.extend_from_slice(&u32::from(m.elevated).to_be_bytes());
    buf.extend_from_slice(&m.base_address.to_be_bytes());
    buf.extend_from_slice(&m.os_major.to_be_bytes());
    buf.extend_from_slice(&m.os_minor.to_be_bytes());
    buf.extend_from_slice(&m.os_product_type.to_be_bytes());
    buf.extend_from_slice(&m.os_service_pack.to_be_bytes());
    buf.extend_from_slice(&m.os_build.to_be_bytes());
    buf.extend_from_slice(&m.os_arch.to_be_bytes());
    buf.extend_from_slice(&m.sleep_delay.to_be_bytes());
    buf.extend_from_slice(&m.sleep_jitter.to_be_bytes());
    buf.extend_from_slice(&m.kill_date.to_be_bytes());
    buf.extend_from_slice(&m.working_hours.to_be_bytes());

    // Extension flags: opt in to monotonic CTR mode and sequence-number replay protection.
    buf.extend_from_slice(&(INIT_EXT_MONOTONIC_CTR | INIT_EXT_SEQ_PROTECTED).to_be_bytes());

    Ok(buf)
}

/// Encode `bytes` as a big-endian 4-byte length prefix followed by `bytes`.
fn length_prefixed_bytes(bytes: &[u8]) -> Result<Vec<u8>, AgentProtocolError> {
    let len = u32::try_from(bytes.len()).map_err(|_| {
        AgentProtocolError::Protocol(DemonProtocolError::LengthOverflow {
            context: "length-prefixed field",
            length: bytes.len(),
        })
    })?;
    let mut out = Vec::with_capacity(4 + bytes.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(out)
}

/// Encode `value` as a UTF-16LE string with a big-endian 4-byte byte-length prefix.
fn length_prefixed_utf16le(value: &str) -> Result<Vec<u8>, AgentProtocolError> {
    let utf16: Vec<u16> = value.encode_utf16().collect();
    let byte_len = utf16.len().checked_mul(2).ok_or(AgentProtocolError::Protocol(
        DemonProtocolError::LengthOverflow {
            context: "UTF-16LE field byte length overflow",
            length: utf16.len(),
        },
    ))?;
    let len = u32::try_from(byte_len).map_err(|_| {
        AgentProtocolError::Protocol(DemonProtocolError::LengthOverflow {
            context: "UTF-16LE length-prefixed field",
            length: byte_len,
        })
    })?;
    let mut out = Vec::with_capacity(4 + byte_len);
    out.extend_from_slice(&len.to_be_bytes());
    for unit in utf16 {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn test_metadata() -> AgentMetadata {
        AgentMetadata {
            hostname: "DESKTOP-TEST".into(),
            username: "testuser".into(),
            domain_name: "WORKGROUP".into(),
            internal_ip: "192.168.1.100".into(),
            process_path: "C:\\Windows\\System32\\notepad.exe".into(),
            process_pid: 1234,
            process_tid: 5678,
            process_ppid: 900,
            process_arch: 2,
            elevated: false,
            base_address: 0x7FF6_0000_0000,
            os_major: 10,
            os_minor: 0,
            os_product_type: 1,
            os_service_pack: 0,
            os_build: 19045,
            os_arch: 9,
            sleep_delay: 5000,
            sleep_jitter: 10,
            kill_date: 0,
            working_hours: 0,
        }
    }

    #[test]
    fn serialize_init_metadata_has_monotonic_ctr_and_seq_protected_flags() {
        let buf = serialize_init_metadata(0x1111_2222, &test_metadata()).expect("serialize");
        let tail = &buf[buf.len() - 4..];
        let ext_flags = u32::from_be_bytes(tail.try_into().expect("4 bytes"));
        assert_ne!(ext_flags & INIT_EXT_MONOTONIC_CTR, 0, "INIT_EXT_MONOTONIC_CTR must be set");
        assert_ne!(ext_flags & INIT_EXT_SEQ_PROTECTED, 0, "INIT_EXT_SEQ_PROTECTED must be set");
    }

    #[test]
    fn serialize_init_metadata_hostname_round_trips() {
        let buf = serialize_init_metadata(0x1111_2222, &test_metadata()).expect("serialize");
        let hostname_len = u32::from_be_bytes(buf[4..8].try_into().expect("len")) as usize;
        let hostname = std::str::from_utf8(&buf[8..8 + hostname_len]).expect("utf8");
        assert_eq!(hostname, "DESKTOP-TEST");
    }

    #[test]
    fn utf16le_encoding_matches_havoc_format() {
        let encoded = length_prefixed_utf16le("A").expect("encode");
        // 'A' = U+0041 → UTF-16LE = [0x41, 0x00], byte length = 2
        assert_eq!(&encoded[0..4], &2_u32.to_be_bytes());
        assert_eq!(&encoded[4..6], &[0x41, 0x00]);
    }
}
