//! Demon transport processing: init, reconnect, and callback dispatch.

use std::net::IpAddr;

use tracing::debug;

use crate::listeners::{
    DemonInitRateLimiter, ListenerManagerError, MAX_RECONNECT_PROBES_PER_AGENT,
    RECONNECT_PROBE_WINDOW_DURATION, ReconnectProbeRateLimiter, UnknownCallbackProbeWarningLimiter,
};
use smartlink_core::AgentRegistry;
use smartlink_core::DemonCallbackPackage;
use smartlink_core::DemonPacketParser;
use smartlink_core::ParsedDemonPacket;
use smartlink_core::TeamserverError;
use smartlink_core::agent_events::{agent_new_event, agent_reregistered_event};
use smartlink_core::demon::DemonParserError;
use smartlink_core::demon::build_init_ack;
use smartlink_core::demon::build_reconnect_ack;
use smartlink_core::dispatch::CommandDispatchError;
use smartlink_core::dispatch::CommandDispatcher;
use smartlink_core::dispatch::PayloadEndian;
use smartlink_core::events::EventBus;
use smartlink_core::events::broadcast_teamserver_warning;
use smartlink_core::sockets::AgentSocketSnapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DemonHttpDisposition {
    Ok,
    Fake404,
    TooManyRequests,
}

#[derive(Clone, Debug)]
pub(crate) struct ProcessedDemonResponse {
    pub(crate) agent_id: u32,
    pub(crate) payload: Vec<u8>,
    pub(crate) http_disposition: DemonHttpDisposition,
}

pub(crate) fn map_command_dispatch_error(error: CommandDispatchError) -> ListenerManagerError {
    ListenerManagerError::InvalidConfig { message: error.to_string() }
}

async fn build_callback_response(
    dispatcher: &CommandDispatcher,
    registry: &AgentRegistry,
    events: &EventBus,
    listener_name: &str,
    agent_id: u32,
    packages: &[DemonCallbackPackage],
) -> Result<Vec<u8>, ListenerManagerError> {
    // Demon/Archon（C/ASM）内层载荷为大端，Phantom/Specter（Rust）为小端。
    // 早期实现复用 legacy_ctr 推断字节序，但 Archon 已启用单调 CTR
    //（legacy_ctr = false），会把大端字段按小端误解析。
    let endian = if registry.payload_is_big_endian(agent_id).await {
        PayloadEndian::Be
    } else {
        PayloadEndian::Le
    };
    match dispatcher.dispatch_packages(agent_id, packages, endian).await {
        Ok(payload) => Ok(payload),
        Err(error) => {
            let text = format!(
                "[listener={listener_name}] agent={agent_id:08X} callback dispatch failed: {error}"
            );
            broadcast_teamserver_warning(events, text);
            Err(map_command_dispatch_error(error))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn process_demon_transport(
    listener_name: &str,
    registry: &AgentRegistry,
    parser: &DemonPacketParser,
    events: &EventBus,
    dispatcher: &CommandDispatcher,
    unknown_callback_probe_warning_limiter: &UnknownCallbackProbeWarningLimiter,
    reconnect_probe_rate_limiter: &ReconnectProbeRateLimiter,
    demon_init_rate_limiter: &DemonInitRateLimiter,
    body: &[u8],
    external_ip: String,
) -> Result<ProcessedDemonResponse, ListenerManagerError> {
    match parser.parse_for_listener(body, external_ip.as_str(), listener_name).await {
        Ok(ParsedDemonPacket::Init(init)) => {
            let response =
                build_init_ack(registry, init.agent.agent_id).await.map_err(|error| {
                    ListenerManagerError::InvalidConfig {
                        message: format!("failed to build demon init ack: {error}"),
                    }
                })?;

            let pivots = registry.pivots(init.agent.agent_id).await;
            events.broadcast(agent_new_event(
                listener_name,
                init.header.magic,
                &init.agent,
                &pivots,
                AgentSocketSnapshot::default(),
            ));
            let agent_id = init.agent.agent_id;
            registry.record_packet_ring_exchange(agent_id, body, response.as_slice(), None).await;
            Ok(ProcessedDemonResponse {
                agent_id,
                payload: response,
                http_disposition: DemonHttpDisposition::Ok,
            })
        }
        Ok(ParsedDemonPacket::ReInit(init)) => {
            let response =
                build_init_ack(registry, init.agent.agent_id).await.map_err(|error| {
                    ListenerManagerError::InvalidConfig {
                        message: format!(
                            "failed to build demon init ack for re-registration: {error}"
                        ),
                    }
                })?;

            let pivots = registry.pivots(init.agent.agent_id).await;
            events.broadcast(agent_reregistered_event(
                listener_name,
                init.header.magic,
                &init.agent,
                &pivots,
                AgentSocketSnapshot::default(),
            ));
            let agent_id = init.agent.agent_id;
            registry.record_packet_ring_exchange(agent_id, body, response.as_slice(), None).await;
            Ok(ProcessedDemonResponse {
                agent_id,
                payload: response,
                http_disposition: DemonHttpDisposition::Ok,
            })
        }
        Ok(ParsedDemonPacket::Reconnect { header, .. }) => {
            let agent_known = registry.get(header.agent_id).await.is_some();

            if agent_known {
                if !reconnect_probe_rate_limiter.allow(header.agent_id).await {
                    broadcast_teamserver_warning(
                        events,
                        format!(
                            "[listener={listener_name}] agent={:08X} reconnect probe rate limit exceeded (max {max} probes per {secs}s window, from {external_ip})",
                            header.agent_id,
                            max = MAX_RECONNECT_PROBES_PER_AGENT,
                            secs = RECONNECT_PROBE_WINDOW_DURATION.as_secs(),
                        ),
                    );
                    return Ok(ProcessedDemonResponse {
                        agent_id: header.agent_id,
                        payload: Vec::new(),
                        http_disposition: DemonHttpDisposition::TooManyRequests,
                    });
                }

                let payload =
                    build_reconnect_ack(registry, header.agent_id).await.map_err(|error| {
                        ListenerManagerError::InvalidConfig {
                            message: format!("failed to build reconnect ack: {error}"),
                        }
                    })?;
                registry
                    .record_packet_ring_exchange(header.agent_id, body, payload.as_slice(), None)
                    .await;
                Ok(ProcessedDemonResponse {
                    agent_id: header.agent_id,
                    payload,
                    http_disposition: DemonHttpDisposition::Ok,
                })
            } else {
                let ip: IpAddr =
                    external_ip.parse().unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
                if !demon_init_rate_limiter.allow(ip).await {
                    broadcast_teamserver_warning(
                        events,
                        format!(
                            "[listener={listener_name}] agent={:08X} unknown reconnect rejected (per-IP rate limit) from {external_ip}",
                            header.agent_id
                        ),
                    );
                    return Ok(ProcessedDemonResponse {
                        agent_id: header.agent_id,
                        payload: Vec::new(),
                        http_disposition: DemonHttpDisposition::Fake404,
                    });
                }

                if unknown_callback_probe_warning_limiter.allow(listener_name, &external_ip).await {
                    broadcast_teamserver_warning(
                        events,
                        format!(
                            "[listener={listener_name}] agent={:08X} unknown reconnect probe from {external_ip}",
                            header.agent_id
                        ),
                    );
                } else {
                    debug!(
                        listener = listener_name,
                        agent_id = format_args!("{:08X}", header.agent_id),
                        external_ip,
                        "suppressing unknown reconnect probe warning after per-source limit"
                    );
                }
                Ok(ProcessedDemonResponse {
                    agent_id: header.agent_id,
                    payload: Vec::new(),
                    http_disposition: DemonHttpDisposition::Fake404,
                })
            }
        }
        Ok(ParsedDemonPacket::Callback { header, packages }) => {
            let payload = build_callback_response(
                dispatcher,
                registry,
                events,
                listener_name,
                header.agent_id,
                &packages,
            )
            .await?;

            registry
                .record_packet_ring_exchange(header.agent_id, body, payload.as_slice(), None)
                .await;
            Ok(ProcessedDemonResponse {
                agent_id: header.agent_id,
                payload,
                http_disposition: DemonHttpDisposition::Ok,
            })
        }
        Err(DemonParserError::Registry(TeamserverError::AgentNotFound { agent_id })) => {
            if unknown_callback_probe_warning_limiter.allow(listener_name, &external_ip).await {
                broadcast_teamserver_warning(
                    events,
                    format!(
                        "[listener={listener_name}] agent={agent_id:08X} callback probe (agent not registered) from {external_ip}"
                    ),
                );
            } else {
                debug!(
                    listener = listener_name,
                    agent_id = format_args!("{:08X}", agent_id),
                    external_ip,
                    "suppressing unknown callback probe warning after per-source limit"
                );
            }
            Ok(ProcessedDemonResponse {
                agent_id,
                payload: Vec::new(),
                http_disposition: DemonHttpDisposition::Fake404,
            })
        }
        Err(DemonParserError::ArchonMagicMismatch { agent_id, actual }) => {
            broadcast_teamserver_warning(
                events,
                format!(
                    "[listener={listener_name}] agent={agent_id:08X} Archon magic mismatch (actual 0x{actual:08X}) from {external_ip} — possible replay or probe from different build"
                ),
            );
            Ok(ProcessedDemonResponse {
                agent_id,
                payload: Vec::new(),
                http_disposition: DemonHttpDisposition::Fake404,
            })
        }
        Err(DemonParserError::ArchonMagicNotOnFile { agent_id }) => {
            broadcast_teamserver_warning(
                events,
                format!(
                    "[listener={listener_name}] agent={agent_id:08X} Archon magic not on file (from {external_ip}) — agent may be registered as legacy Demon"
                ),
            );
            Ok(ProcessedDemonResponse {
                agent_id,
                payload: Vec::new(),
                http_disposition: DemonHttpDisposition::Fake404,
            })
        }
        Err(error) => {
            let text = format!("[listener={listener_name}] demon packet decode failed: {error}");
            broadcast_teamserver_warning(events, text);
            Err(ListenerManagerError::InvalidConfig {
                message: format!("failed to parse demon callback: {error}"),
            })
        }
    }
}
