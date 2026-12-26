//! Demon transport header and envelope（仅 SMB pivot 子代理兼容路径保留）。

use super::{DEMON_MAGIC_VALUE, DemonProtocolError, MIN_ENVELOPE_SIZE};

/// Fixed-size Demon transport header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemonHeader {
    /// Packet size excluding the size field itself.
    pub size: u32,
    /// Protocol magic value.
    pub magic: u32,
    /// Agent identifier.
    pub agent_id: u32,
}

impl DemonHeader {
    /// Serialized header length in bytes.
    pub const SERIALIZED_LEN: usize = 12;

    /// Construct a header for the provided payload length.
    pub fn new(agent_id: u32, payload_len: usize) -> Result<Self, DemonProtocolError> {
        let size = payload_len.checked_add(8).ok_or(DemonProtocolError::LengthOverflow {
            context: "Demon header payload",
            length: payload_len,
        })?;
        let size = u32::try_from(size).map_err(|_| DemonProtocolError::LengthOverflow {
            context: "Demon header payload",
            length: payload_len,
        })?;

        Ok(Self { size, magic: DEMON_MAGIC_VALUE, agent_id })
    }

    /// Serialize the header to its big-endian wire format.
    pub fn to_bytes(self) -> [u8; Self::SERIALIZED_LEN] {
        let mut bytes = [0_u8; Self::SERIALIZED_LEN];
        bytes[..4].copy_from_slice(&self.size.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.magic.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.agent_id.to_be_bytes());
        bytes
    }

    /// Parse a header from its big-endian wire format.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DemonProtocolError> {
        if bytes.len() < Self::SERIALIZED_LEN {
            return Err(DemonProtocolError::BufferTooShort {
                context: "Demon header",
                expected: Self::SERIALIZED_LEN,
                actual: bytes.len(),
            });
        }

        let size = u32::from_be_bytes(bytes[0..4].try_into().map_err(|_| {
            DemonProtocolError::BufferTooShort {
                context: "Demon packet size",
                expected: 4,
                actual: bytes.len(),
            }
        })?);
        let magic = u32::from_be_bytes(bytes[4..8].try_into().map_err(|_| {
            DemonProtocolError::BufferTooShort {
                context: "Demon packet magic",
                expected: 4,
                actual: bytes.len().saturating_sub(4),
            }
        })?);
        if magic != DEMON_MAGIC_VALUE {
            return Err(DemonProtocolError::InvalidMagic {
                expected: DEMON_MAGIC_VALUE,
                actual: magic,
            });
        }

        let agent_id = u32::from_be_bytes(bytes[8..12].try_into().map_err(|_| {
            DemonProtocolError::BufferTooShort {
                context: "Demon packet agent id",
                expected: 4,
                actual: bytes.len().saturating_sub(8),
            }
        })?);

        Ok(Self { size, magic, agent_id })
    }
}

/// Full transport packet consisting of a big-endian header and raw payload bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemonEnvelope {
    /// Fixed transport header.
    pub header: DemonHeader,
    /// Raw packet payload following the 12-byte header.
    pub payload: Vec<u8>,
}

impl DemonEnvelope {
    /// Create a transport packet for an agent and payload.
    pub fn new(agent_id: u32, payload: Vec<u8>) -> Result<Self, DemonProtocolError> {
        let header = DemonHeader::new(agent_id, payload.len())?;
        Ok(Self { header, payload })
    }

    /// Serialize the packet to the wire format used by the Demon transport.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(DemonHeader::SERIALIZED_LEN + self.payload.len());
        bytes.extend_from_slice(&self.header.to_bytes());
        bytes.extend_from_slice(&self.payload);
        bytes
    }

    /// Parse a transport packet from the wire format used by the Demon transport.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DemonProtocolError> {
        if bytes.len() < MIN_ENVELOPE_SIZE {
            return Err(DemonProtocolError::BufferTooShort {
                context: "DemonEnvelope",
                expected: MIN_ENVELOPE_SIZE,
                actual: bytes.len(),
            });
        }
        let header = DemonHeader::from_bytes(bytes)?;
        let declared =
            usize::try_from(header.size).map_err(|_| DemonProtocolError::SizeMismatch {
                declared: header.size,
                actual: bytes.len().saturating_sub(4),
            })?;
        let actual = bytes.len().saturating_sub(4);
        if declared != actual {
            return Err(DemonProtocolError::SizeMismatch { declared: header.size, actual });
        }

        Ok(Self { header, payload: bytes[DemonHeader::SERIALIZED_LEN..].to_vec() })
    }
}
