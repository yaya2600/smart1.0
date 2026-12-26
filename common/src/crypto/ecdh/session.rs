use super::{AgentTransport, ECDH_SESSION_MIN_LEN, EcdhError, EcdhSession};
use crate::crypto::ecdh::{build_registration_packet, parse_registration_response};
use crate::wire::{
    NATIVE_HEADER_LEN, NativeCommand, NativeDirection, NativeHeader, open_frame, seal_frame,
};

/// 解封后的 Native Wire v3 会话帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedSessionFrame {
    /// 已通过 AEAD 认证的 16 字节明文头。
    pub header: NativeHeader,
    /// 解密后的内层载荷。
    pub payload: Vec<u8>,
}

/// Perform the ECDH registration handshake with the teamserver and return the negotiated session.
pub async fn perform_registration<T: AgentTransport>(
    transport: &T,
    listener_pub_key: &[u8; 32],
    metadata: &[u8],
) -> Result<EcdhSession, EcdhError> {
    let (packet, session_key) = build_registration_packet(listener_pub_key, metadata)?;

    let response = transport.send(&packet).await.map_err(EcdhError::Transport)?;

    let (connection_id, agent_id) = parse_registration_response(&session_key, &response)?;

    Ok(EcdhSession { connection_id, session_key, agent_id })
}

/// Encrypt a Native Wire v3 session request with `seq`, send it, and return the decrypted response payload.
pub async fn send_session_packet<T: AgentTransport>(
    transport: &T,
    session: &EcdhSession,
    seq: u64,
    payload: &[u8],
) -> Result<Vec<u8>, EcdhError> {
    let packet = seal_session_packet(&session.session_key, session.agent_id, seq, payload)?;

    let response = transport.send(&packet).await.map_err(EcdhError::Transport)?;

    if response.is_empty() {
        return Ok(Vec::new());
    }

    let opened = open_session_response(&session.session_key, &response)?;
    if opened.header.agent_id != session.agent_id || opened.header.seq != seq {
        return Err(EcdhError::UnexpectedResponse);
    }
    Ok(opened.payload)
}

/// Encrypt an agent → teamserver Native Wire v3 session frame.
pub fn seal_session_packet(
    session_key: &[u8; 32],
    agent_id: u32,
    seq: u64,
    payload: &[u8],
) -> Result<Vec<u8>, EcdhError> {
    seal_frame(
        session_key,
        NativeDirection::AgentToServer,
        NativeCommand::Session,
        agent_id,
        seq,
        payload,
    )
    .map_err(EcdhError::from)
}

/// Decrypt and validate an agent → teamserver Native Wire v3 session frame.
pub fn open_session_packet(
    session_key: &[u8; 32],
    packet: &[u8],
) -> Result<OpenedSessionFrame, EcdhError> {
    let (header, payload) = open_frame(session_key, packet)?;
    if header.direction() != NativeDirection::AgentToServer
        || header.command != NativeCommand::Session
    {
        return Err(EcdhError::UnexpectedResponse);
    }
    Ok(OpenedSessionFrame { header, payload })
}

/// Build a teamserver → agent Native Wire v3 session response frame.
pub fn seal_session_response(
    session_key: &[u8; 32],
    agent_id: u32,
    seq: u64,
    payload: &[u8],
) -> Result<Vec<u8>, EcdhError> {
    seal_frame(
        session_key,
        NativeDirection::ServerToAgent,
        NativeCommand::SessionResponse,
        agent_id,
        seq,
        payload,
    )
    .map_err(EcdhError::from)
}

/// Decrypt and validate a teamserver → agent Native Wire v3 session response frame.
pub fn open_session_response(
    session_key: &[u8; 32],
    response: &[u8],
) -> Result<OpenedSessionFrame, EcdhError> {
    let (header, payload) = open_frame(session_key, response)?;
    if header.direction() != NativeDirection::ServerToAgent
        || header.command != NativeCommand::SessionResponse
    {
        return Err(EcdhError::UnexpectedResponse);
    }
    Ok(OpenedSessionFrame { header, payload })
}

/// 从 Native Wire v3 帧前 16 字节提取会话路由用的 `agent_id`。
///
/// 仅做头前缀解析，不验证 AEAD；调用方必须随后用会话密钥解密验证。
#[must_use]
pub fn extract_session_agent_id(packet: &[u8]) -> Option<u32> {
    if packet.len() < NATIVE_HEADER_LEN || packet.len() < ECDH_SESSION_MIN_LEN {
        return None;
    }
    let header = NativeHeader::parse(&packet[..NATIVE_HEADER_LEN]).ok()?;
    if header.direction() != NativeDirection::AgentToServer
        || header.command != NativeCommand::Session
    {
        return None;
    }
    Some(header.agent_id)
}
