//! ECDH session packet flow (existing connection_id).

use red_cell_common::crypto::ecdh::{open_session_packet, seal_session_response};
use red_cell_common::demon::{DemonCommand, DemonPackage};
use red_cell_common::wire::{NativeCommand, NativeDirection};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::warn;

use crate::listeners::ListenerManagerError;
use smartlink_core::AgentRegistry;
use smartlink_core::DemonCallbackPackage;
use smartlink_core::EventBus;
use smartlink_core::database::ecdh::EcdhRepository;
use smartlink_core::dispatch::CommandDispatcher;
use smartlink_core::events::broadcast_teamserver_line;

use super::parse::parse_ecdh_session_payload;
use super::types::EcdhResponse;

/// Infrastructure dependencies for processing an ECDH session packet.
pub(crate) struct EcdhSessionContext<'a> {
    pub(crate) ecdh_db: EcdhRepository,
    pub(crate) registry: &'a AgentRegistry,
    pub(crate) dispatcher: &'a CommandDispatcher,
    pub(crate) events: &'a EventBus,
    pub(crate) listener_name: &'a str,
}

pub(crate) async fn process_ecdh_session(
    body: &[u8],
    session_key: &[u8; 32],
    agent_id: u32,
    connection_id: &[u8; 16],
    ctx: EcdhSessionContext<'_>,
) -> Result<EcdhResponse, ListenerManagerError> {
    let EcdhSessionContext { ecdh_db, registry, dispatcher, events, listener_name } = ctx;

    // body = Native Wire v3 帧：16 字节明文头（AAD）+ AES-256-GCM 密文 + 16 字节标签。
    let opened = open_session_packet(session_key, body).map_err(|e| {
        let msg = format!("Native session decrypt failed: {e}");
        let text = format!("[listener={listener_name}] agent={agent_id:08X} {msg}");
        broadcast_teamserver_line(events, "teamserver", &text);
        warn!(listener = listener_name, agent_id = format_args!("{agent_id:08X}"), %e, "Native session decrypt failed");
        ListenerManagerError::InvalidConfig { message: msg }
    })?;
    if opened.header.direction() != NativeDirection::AgentToServer
        || opened.header.command != NativeCommand::Session
        || opened.header.agent_id != agent_id
    {
        let msg = format!(
            "Native session header mismatch: agent={} seq={}",
            opened.header.agent_id, opened.header.seq
        );
        let text = format!("[listener={listener_name}] agent={agent_id:08X} {msg}");
        broadcast_teamserver_line(events, "teamserver", &text);
        warn!(
            listener = listener_name,
            agent_id = format_args!("{agent_id:08X}"),
            "Native session header mismatch"
        );
        return Err(ListenerManagerError::InvalidConfig { message: msg });
    }

    let seq_num = opened.header.seq;
    // Reject replays and oversized forward gaps. Native Wire v3 把 seq 放在明文中头，
    // 已经过 AEAD 认证，不再需要旧版前缀解析。
    let accepted = ecdh_db.advance_seq_num(connection_id, agent_id, seq_num).await.map_err(|e| {
        let msg = format!("Native session seq_num rejected: {e}");
        let text = format!("[listener={listener_name}] agent={agent_id:08X} {msg}");
        broadcast_teamserver_line(events, "teamserver", &text);
        warn!(listener = listener_name, agent_id = format_args!("{agent_id:08X}"), %e, "Native session seq_num rejected");
        ListenerManagerError::InvalidConfig {
            message: msg,
        }
    })?;

    if !accepted {
        let msg = format!("Native session replay detected: seq_num {seq_num} already seen");
        let text = format!("[listener={listener_name}] agent={agent_id:08X} {msg}");
        broadcast_teamserver_line(events, "teamserver", &text);
        warn!(
            listener = listener_name,
            agent_id = format_args!("{agent_id:08X}"),
            seq_num,
            "Native session replay rejected"
        );
        return Err(ListenerManagerError::InvalidConfig { message: msg });
    }

    let mut packages: Vec<DemonCallbackPackage> = if opened.payload.is_empty() {
        Vec::new()
    } else {
        parse_ecdh_session_payload(&opened.payload)
            .map_err(|e| {
                let msg = format!("Native session payload parse failed: {e}");
                let text = format!("[listener={listener_name}] agent={agent_id:08X} {msg}");
                broadcast_teamserver_line(events, "teamserver", &text);
                warn!(listener = listener_name, agent_id = format_args!("{agent_id:08X}"), error = %e, "Native session inner payload parse failed");
                ListenerManagerError::InvalidConfig {
                    message: msg,
                }
            })?
            .into_iter()
            .map(|p: DemonPackage| DemonCallbackPackage {
                command_id: p.command_id,
                request_id: p.request_id,
                payload: p.payload,
            })
            .collect()
    };

    // ECDH 会话包没有 legacy 协议的外层 GET_JOB 命令头：agent 没有待回传的
    // 执行结果时，明文里只有一个 8 字节 seq_num 前缀，解析出的 packages 为
    // 空。这里必须补一个合成的取任务包，否则 dispatch_packages 没有任何可
    // 派发项，handle_get_job 永远不会执行，上传分块、截图等任务会一直滞留
    // 在队列里直到超时。legacy 路径在 `parse_batched_callback_packages`
    // 中做了同样的补偿。
    packages.insert(
        0,
        DemonCallbackPackage {
            command_id: u32::from(DemonCommand::CommandGetJob),
            request_id: 0,
            payload: Vec::new(),
        },
    );

    // Packet is authenticated and seq-validated — now it is safe to refresh liveness.
    // Log and broadcast on failure so operators can distinguish callback success
    // from liveness-state drift (stale last_seen / last_call_in timestamps).
    // We do not return an error here because the seq_num has already been advanced;
    // propagating an error would cause the agent to retry with the same seq_num,
    // which would be rejected as a replay.
    if let Err(e) = ecdh_db.touch_session(connection_id).await {
        let text = format!(
            "[listener={listener_name}] agent={agent_id:08X} ECDH liveness drift: \
             touch_session failed — agent is alive but last_seen is stale: {e}"
        );
        broadcast_teamserver_line(events, "teamserver", &text);
        warn!(
            listener = listener_name,
            agent_id = format_args!("{agent_id:08X}"),
            %e,
            "ECDH liveness drift: touch_session failed — last_seen not updated"
        );
    }

    // Refresh the agent's last_call_in so the liveness monitor does not mark the
    // agent dead while it is actively communicating via ECDH callback packets
    // (which do not contain CommandCheckin).
    match OffsetDateTime::now_utc().format(&Rfc3339) {
        Err(e) => {
            let text = format!(
                "[listener={listener_name}] agent={agent_id:08X} ECDH liveness drift: \
                 timestamp format failed — set_last_call_in skipped: {e}"
            );
            broadcast_teamserver_line(events, "teamserver", &text);
            warn!(
                listener = listener_name,
                agent_id = format_args!("{agent_id:08X}"),
                %e,
                "ECDH liveness drift: timestamp format failed — set_last_call_in skipped"
            );
        }
        Ok(ts) => {
            if let Err(e) = registry.set_last_call_in(agent_id, ts).await {
                let text = format!(
                    "[listener={listener_name}] agent={agent_id:08X} ECDH liveness drift: \
                     set_last_call_in failed — agent is alive but last_call_in is stale: {e}"
                );
                broadcast_teamserver_line(events, "teamserver", &text);
                warn!(
                    listener = listener_name,
                    agent_id = format_args!("{agent_id:08X}"),
                    %e,
                    "ECDH liveness drift: set_last_call_in failed — last_call_in not updated"
                );
            }
        }
    }

    // Archon（C/ASM 分支）内层载荷按大端编码；Phantom/Specter（Rust）按小端。
    // 早期实现固定用小端，Archon 的 FS_UPLOAD 等命令因此解析失败
    //（实测报 unknown DemonFilesystemCommand value: 50331648 = 0x03000000）。
    let endian = if registry.payload_is_big_endian(agent_id).await {
        smartlink_core::dispatch::PayloadEndian::Be
    } else {
        smartlink_core::dispatch::PayloadEndian::Le
    };
    let response_bytes = match dispatcher.dispatch_packages(agent_id, &packages, endian).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let text = format!(
                "[listener={listener_name}] agent={agent_id:08X} ECDH callback dispatch failed: {error}"
            );
            broadcast_teamserver_line(events, "teamserver", &text);
            warn!(
                listener = listener_name,
                agent_id = format_args!("{agent_id:08X}"),
                %error,
                "ECDH callback dispatch failed"
            );
            return Err(ListenerManagerError::InvalidConfig { message: error.to_string() });
        }
    };

    let sealed = seal_session_response(session_key, agent_id, opened.header.seq, &response_bytes)
        .map_err(|e| {
        let msg = format!("ECDH seal_session_response failed: {e}");
        let text = format!("[listener={listener_name}] agent={agent_id:08X} {msg}");
        broadcast_teamserver_line(events, "teamserver", &text);
        warn!(listener = listener_name, agent_id = format_args!("{agent_id:08X}"), %e, "ECDH seal_session_response failed");
        ListenerManagerError::InvalidConfig { message: msg }
    })?;

    Ok(EcdhResponse { payload: sealed, agent_id })
}
