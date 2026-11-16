//! Request classification and top-level ECDH entrypoints.

use std::net::IpAddr;

use tracing::{debug, error, warn};

use red_cell_common::crypto::ecdh::{
    ECDH_REG_FINGERPRINT_LEN, ECDH_REG_MIN_LEN, EcdhError, ListenerKeypair,
    extract_connection_id_candidate, open_registration_packet,
};
use red_cell_common::demon::ArchonEnvelope;

use crate::listeners::ListenerManagerError;
use smartlink_core::AgentRegistry;
use smartlink_core::Database;
use smartlink_core::dispatch::CommandDispatcher;
use smartlink_core::events::EventBus;

use super::registration::process_ecdh_registration;
use super::session::{EcdhSessionContext, process_ecdh_session};
use super::types::{ECDH_REPLAY_WINDOW_SECS, EcdhOutcome};

/// 把 16 字节连接 ID 渲染成日志用的十六进制字符串。
fn hex_prefix(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// Process a non-legacy HTTP body as an ECDH new-protocol packet.
///
/// First tries to classify as a session packet (connection_id lookup), then as
/// a registration packet. Returns [`EcdhOutcome::NotEcdh`] when the body is not
/// a valid ECDH packet (caller should fall through to the Archon handler).
/// Returns [`EcdhOutcome::HandledReject`] in two cases that must short-circuit
/// with a fake 404 instead of falling through to the Archon path:
///
/// 1. the packet is positively identified as an ECDH registration but rejected
///    by the replay guard (duplicate fingerprint or DB error);
/// 2. the first 16 bytes were treated as a `connection_id` candidate but no
///    session exists for it **and** the body cannot be parsed as a registration
///    packet either — i.e. a packet addressed to a session that the server has
///    already dropped (typical after a master restart). Parsing it as a Demon
///    packet only produces a misleading `expected N bytes, got 0` error.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn process_ecdh_packet(
    listener_name: &str,
    keypair: Option<&ListenerKeypair>,
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    dispatcher: &CommandDispatcher,
    body: &[u8],
    external_ip: IpAddr,
) -> Result<EcdhOutcome, ListenerManagerError> {
    let ecdh_db = database.ecdh();

    // 前 16 字节曾被当作连接 ID 候选、但在会话表里查不到。注册包同样会
    // 产生候选（前 16 字节是随机 X25519 材料），所以这里只记录事实，
    // 是否按「过期会话」拒绝要等注册解析也失败之后再定。
    let mut stale_session_candidate = false;

    // Try session first: look up the first 16 bytes as a connection_id.
    if let Some(candidate_id) = extract_connection_id_candidate(body) {
        match ecdh_db.lookup_session(&candidate_id).await {
            Ok(Some((agent_id, session_key))) => {
                return Ok(EcdhOutcome::Handled(
                    process_ecdh_session(
                        body,
                        &session_key,
                        agent_id,
                        &candidate_id,
                        EcdhSessionContext { ecdh_db, registry, dispatcher, events, listener_name },
                    )
                    .await?,
                ));
            }
            Ok(None) => {
                // 连接 ID 候选未命中会话：可能是注册包（前 16 字节是随机
                // 密钥材料），也可能是会话刚被清理。保留 debug 以便事后区分。
                stale_session_candidate = true;
                debug!(
                    candidate_id = %hex_prefix(&candidate_id),
                    body_len = body.len(),
                    "ECDH session candidate not found"
                );
            }
            Err(error) => {
                // 数据库故障时不能把包落到 Archon 解析：14 MB 级截图包会被
                // 误报成 invalid Demon packet size，掩盖真实的会话查询失败。
                warn!(
                    candidate_id = %hex_prefix(&candidate_id),
                    body_len = body.len(),
                    %error,
                    "ECDH session lookup failed — rejecting instead of misrouting to Archon"
                );
                return Ok(EcdhOutcome::HandledReject);
            }
        }
    }

    // Try registration.
    let Some(kp) = keypair else {
        // Non-legacy listener without a keypair cannot handle ECDH registration.
        return Ok(EcdhOutcome::NotEcdh);
    };

    if body.len() < ECDH_REG_MIN_LEN {
        // 长度不足以构成注册包，但前 16 字节已被当成连接 ID 候选：这是发往
        // 已不存在会话的短控制包。落到 Archon/Demon 通道只会报出误导性的
        // `invalid Demon packet size`，因此直接按过期会话拒绝。
        if stale_session_candidate {
            warn!(
                listener = listener_name,
                client_ip = %external_ip,
                body_len = body.len(),
                "ECDH packet for unknown session (too short to be a registration) — rejecting"
            );
            return Ok(EcdhOutcome::HandledReject);
        }
        return Ok(EcdhOutcome::NotEcdh);
    }

    // Archon INIT/callback packets are large enough to cross the ECDH_REG_MIN_LEN
    // threshold but are NOT ECDH registrations. ArchonEnvelope::from_bytes validates
    // the declared size field against the actual body length — ECDH packets (which
    // start with an X25519 public key) fail this check because their first 4 bytes
    // are random key material, not a matching size value. Returning NotEcdh here
    // prevents Archon traffic from consuming the tight ECDH registration budget,
    // which would otherwise block new Archon agents when stale agents from previous
    // runs exhaust the per-IP allowance.
    if ArchonEnvelope::from_bytes(body).is_ok() {
        return Ok(EcdhOutcome::NotEcdh);
    }

    let parsed = match open_registration_packet(kp, ECDH_REPLAY_WINDOW_SECS, body) {
        Ok(parsed) => parsed,
        Err(e) => {
            if matches!(&e, EcdhError::ReplayDetected) {
                warn!(
                    listener = listener_name,
                    client_ip = %external_ip,
                    window_secs = ECDH_REPLAY_WINDOW_SECS,
                    "ECDH registration rejected: agent timestamp outside replay window \
                     (synchronize system time on the agent and teamserver; max skew {}s)",
                    ECDH_REPLAY_WINDOW_SECS
                );
            } else {
                debug!(listener = listener_name, error = %e, "ECDH registration packet open failed");
            }
            // 注册解析失败，同时前 16 字节命中过连接 ID 候选：这是发往已不
            // 存在会话的 ECDH 包（master 重启后最常见）。Archon 信封在这之前
            // 已被排除，落到 Demon 通道只会把 AES-GCM 密文当包头解析并报
            // `expected N bytes, got 0`，所以在这里按过期会话拒绝。
            if stale_session_candidate {
                return Ok(EcdhOutcome::HandledReject);
            }
            return Ok(EcdhOutcome::NotEcdh);
        }
    };

    // Reject packets replayed within the timestamp window.  The fingerprint
    // (ephemeral_pubkey[32] || nonce[12]) is unique per genuine registration
    // because the agent generates a fresh ephemeral key each time.  A captured
    // and replayed packet carries identical bytes, so the DB-level unique
    // constraint catches it here — before any session row is created.
    //
    // SAFETY: body.len() >= ECDH_REG_MIN_LEN (68) > ECDH_REG_FINGERPRINT_LEN (44).
    let fingerprint_slice = &body[..ECDH_REG_FINGERPRINT_LEN];
    let fingerprint: [u8; ECDH_REG_FINGERPRINT_LEN] =
        fingerprint_slice.try_into().map_err(|_| ListenerManagerError::InvalidConfig {
            message: "fingerprint slice conversion failed".into(),
        })?;

    match ecdh_db.try_record_reg_fingerprint(&fingerprint, ECDH_REPLAY_WINDOW_SECS).await {
        Ok(true) => {}
        Ok(false) => {
            warn!(
                listener = listener_name,
                client_ip = %external_ip,
                "ECDH registration rejected: duplicate ephemeral pubkey/nonce (replay within window)"
            );
            return Ok(EcdhOutcome::HandledReject);
        }
        Err(e) => {
            // Fail closed: a DB error means we cannot determine whether this
            // packet is a replay, so we reject it rather than allow a potential
            // attacker who caused the DB error to bypass the replay guard.
            // The metric lets operators diagnose sustained DB instability.
            error!(
                listener = listener_name,
                error = %e,
                "ECDH replay fingerprint DB check failed — rejecting registration (fail-closed)"
            );
            return Ok(EcdhOutcome::HandledReject);
        }
    }

    Ok(EcdhOutcome::Handled(
        process_ecdh_registration(
            listener_name,
            parsed.session_key,
            &parsed.metadata,
            registry,
            database,
            events,
            external_ip,
        )
        .await?,
    ))
}
