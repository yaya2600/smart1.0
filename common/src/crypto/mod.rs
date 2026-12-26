//! Cryptography helpers for agent transport.
//!
//! | Submodule | Responsibility |
//! |-----------|----------------|
//! | [`agent_transport`] | AES-256-CTR, HKDF session derivation, weak-key checks, CTR block math |
//! | [`ecdh`] | X25519 ECDH + AES-256-GCM for Phantom/Specter new-protocol agents |
//!
//! The crate root re-exports the same symbols as before this split so
//! `red_cell_common::crypto::…` remains stable.

pub mod agent_transport;
pub mod ecdh;

pub use agent_transport::{
    AGENT_IV_LENGTH, AGENT_KEY_LENGTH, AgentCryptoMaterial, CryptoError, ctr_blocks_for_len,
    decrypt_agent_data, decrypt_agent_data_at_offset, derive_session_keys,
    derive_session_keys_for_version, encrypt_agent_data, encrypt_agent_data_at_offset,
    generate_agent_crypto_material, is_weak_aes_iv, is_weak_aes_key,
};
#[cfg(feature = "test-utils")]
pub use ecdh::build_registration_packet_from_parts;
pub use ecdh::{
    CONNECTION_ID_LEN, ConnectionId, ECDH_REG_FINGERPRINT_LEN, ECDH_REG_MIN_LEN,
    ECDH_REG_RESP_MIN_LEN, ECDH_SESSION_MIN_LEN, ECDH_SESSION_RESP_MIN_LEN, EcdhError, EcdhSession,
    ListenerKeypair, OpenedSessionFrame, build_registration_packet, build_registration_response,
    extract_session_agent_id, open_registration_packet, open_session_packet, open_session_response,
    parse_registration_response, seal_session_packet, seal_session_response,
};
