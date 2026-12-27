//! Cryptography helpers for agent transport.
//!
//! | Submodule | Responsibility |
//! |-----------|----------------|
//! | [`ecdh`] | X25519 ECDH + AES-256-GCM for ECDH agents |

pub mod ecdh;

/// Agent session key length in bytes (X25519/HKDF derived AES-256 key).
pub const SESSION_KEY_LEN: usize = 32;

#[cfg(feature = "test-utils")]
pub use ecdh::build_registration_packet_from_parts;
pub use ecdh::{
    CONNECTION_ID_LEN, ConnectionId, ECDH_REG_FINGERPRINT_LEN, ECDH_REG_MIN_LEN,
    ECDH_REG_RESP_MIN_LEN, ECDH_SESSION_MIN_LEN, ECDH_SESSION_RESP_MIN_LEN, EcdhError, EcdhSession,
    ListenerKeypair, OpenedSessionFrame, build_registration_packet, build_registration_response,
    extract_session_agent_id, open_registration_packet, open_session_packet, open_session_response,
    parse_registration_response, seal_session_packet, seal_session_response,
};
