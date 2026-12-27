use red_cell_common::crypto::ecdh::{
    ConnectionId, build_registration_response, extract_session_agent_id, open_registration_packet,
    open_session_packet, seal_session_response,
};
use red_cell_common::demon::{DemonCommand, DemonMessage, DemonPackage, DemonPivotCommand};
use red_cell_common::wire::{NativeCommand, NativeDirection, NativeHeader};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::warn;

use crate::agent_events::{agent_mark_event, agent_new_event};
use crate::demon::parse_ecdh_agent_metadata;
use crate::{AgentRegistry, DemonPacketParser, EventBus};

use super::win32_error_code_name;
use super::{
    BuiltinDispatchContext, BuiltinHandlerDependencies, CallbackParser, CommandDispatchError,
    CommandDispatcher, DemonCallbackPackage, DemonProtocolError, PayloadEndian,
    agent_response_event,
};

/// Native Wire 注册包重放窗口（秒），与 edge 注册链路保持一致。
const PIVOT_REG_REPLAY_WINDOW_SECS: u64 = 300;

/// SMB 管道帧前缀长度：4 字节大端负载长度。
const SMB_FRAME_PREFIX_LEN: usize = 4;

/// 构造 pivot 回调载荷错误。
fn pivot_invalid(message: impl Into<String>) -> CommandDispatchError {
    CommandDispatchError::InvalidCallbackPayload {
        command_id: u32::from(DemonCommand::CommandPivot),
        message: message.into(),
    }
}

/// 去掉子代理 SMB 管道帧的 4 字节大端长度前缀并校验长度。
fn smb_frame_body(raw: &[u8]) -> Result<&[u8], CommandDispatchError> {
    if raw.len() < SMB_FRAME_PREFIX_LEN {
        return Err(pivot_invalid("SMB 帧长度不足，缺少 4 字节长度前缀"));
    }
    let declared = u32::from_be_bytes(
        raw[..SMB_FRAME_PREFIX_LEN].try_into().map_err(|_| pivot_invalid("SMB 帧长度头无效"))?,
    ) as usize;
    let body = &raw[SMB_FRAME_PREFIX_LEN..];
    if body.len() != declared {
        return Err(pivot_invalid(format!(
            "SMB 帧长度不匹配：声明 {declared}，实际 {}",
            body.len()
        )));
    }
    Ok(body)
}

/// 判断原始管道帧是否为旧版经典 Demon 信封（保留给过渡期回退）。
fn is_classic_pivot_envelope(raw: &[u8]) -> bool {
    raw.len() >= 8
        && u32::from_be_bytes(raw[4..8].try_into().unwrap_or([0; 4]))
            == red_cell_common::demon::DEMON_MAGIC_VALUE
}

/// 识别 Native Wire v3 会话请求帧；非会话帧返回 None。
fn native_session_body(raw: &[u8]) -> Option<&[u8]> {
    let body = smb_frame_body(raw).ok()?;
    let header = NativeHeader::parse(body).ok()?;
    if header.direction() == NativeDirection::AgentToServer
        && header.command == NativeCommand::Session
    {
        Some(body)
    } else {
        None
    }
}

/// 编码父代理写给子代理的管道数据：`[agent_id LE][len LE][payload]`，与 SmbRecv 对齐。
fn encode_child_pipe_data(agent_id: u32, payload: &[u8]) -> Result<Vec<u8>, CommandDispatchError> {
    let len =
        u32::try_from(payload.len()).map_err(|_| pivot_invalid("子代理载荷超过 u32 长度上限"))?;
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&agent_id.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// 编码返回给父代理的任务包（CommandPivot 子命令 + 目标 id + 字节串）。
fn encode_parent_pivot_task(
    subcommand: DemonPivotCommand,
    target_id: u32,
    data: &[u8],
) -> Result<Vec<u8>, CommandDispatchError> {
    let len =
        u32::try_from(data.len()).map_err(|_| pivot_invalid("pivot 任务载荷超过 u32 长度上限"))?;
    let mut payload = Vec::with_capacity(12 + data.len());
    payload.extend_from_slice(&u32::from(subcommand).to_le_bytes());
    payload.extend_from_slice(&target_id.to_le_bytes());
    payload.extend_from_slice(&len.to_le_bytes());
    payload.extend_from_slice(data);
    let package =
        DemonPackage { command_id: u32::from(DemonCommand::CommandPivot), request_id: 0, payload };
    Ok(package.to_bytes()?)
}

/// 父代理 PivotAdd 解析出的临时管道 id：原始帧偏移 8..12 的大端 u32。
fn pivot_temp_id(raw: &[u8]) -> Result<u32, CommandDispatchError> {
    if raw.len() < 12 {
        return Err(pivot_invalid("SMB 初始帧过短，无法提取临时管道 id"));
    }
    Ok(u32::from_be_bytes(
        raw[8..12].try_into().map_err(|_| pivot_invalid("临时管道 id 解析失败"))?,
    ))
}

pub(super) async fn handle_pivot_callback(
    context: BuiltinDispatchContext<'_>,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let mut parser = CallbackParser::new(payload, u32::from(DemonCommand::CommandPivot));
    let subcommand = parser.read_u32("pivot subcommand")?;

    match subcommand.try_into() {
        Ok(red_cell_common::demon::DemonPivotCommand::SmbConnect) => {
            handle_pivot_connect_callback(context, agent_id, request_id, &mut parser).await
        }
        Ok(red_cell_common::demon::DemonPivotCommand::SmbDisconnect) => {
            handle_pivot_disconnect_callback(
                context.registry,
                context.events,
                agent_id,
                request_id,
                &mut parser,
            )
            .await
        }
        Ok(red_cell_common::demon::DemonPivotCommand::SmbCommand) => {
            handle_pivot_command_callback(context, agent_id, &mut parser).await
        }
        Ok(red_cell_common::demon::DemonPivotCommand::SmbConnectAck) => {
            Err(pivot_invalid("SmbConnectAck 是服务端下发给父代理的子命令，不应出现在回调中"))
        }
        Ok(red_cell_common::demon::DemonPivotCommand::List) => {
            handle_pivot_list_callback(context.events, agent_id, request_id, &mut parser).await
        }
        Err(error) => Err(CommandDispatchError::InvalidCallbackPayload {
            command_id: u32::from(DemonCommand::CommandPivot),
            message: error.to_string(),
        }),
    }
}

pub(super) async fn handle_pivot_list_callback(
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    parser: &mut CallbackParser<'_>,
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let mut entries: Vec<(u32, String)> = Vec::new();
    while !parser.is_empty() {
        let demon_id = parser.read_u32("pivot list demon id")?;
        let named_pipe = parser.read_utf16("pivot list named pipe")?;
        entries.push((demon_id, named_pipe));
    }

    let (kind, message, output) = if entries.is_empty() {
        ("Info", "No pivots connected".to_owned(), None)
    } else {
        let count = entries.len();
        let mut data = String::from(" DemonID    Named Pipe\n --------   -----------\n");
        for (demon_id, named_pipe) in entries {
            data.push_str(&format!(" {demon_id:08x}   {named_pipe}\n"));
        }
        ("Info", format!("Pivot List [{count}]:"), Some(data.trim_end().to_owned()))
    };

    events.broadcast(agent_response_event(
        agent_id,
        u32::from(DemonCommand::CommandPivot),
        request_id,
        kind,
        &message,
        output,
    )?);
    Ok(None)
}

pub(super) async fn handle_pivot_connect_callback(
    context: BuiltinDispatchContext<'_>,
    parent_agent_id: u32,
    request_id: u32,
    parser: &mut CallbackParser<'_>,
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let registry = context.registry;
    let events = context.events;
    let success = parser.read_u32("pivot connect success")?;
    if success == 0 {
        let error_code = parser.read_u32("pivot connect error code")?;
        let message = match win32_error_code_name(error_code) {
            Some(name) => format!("[SMB] Failed to connect: {name} [{error_code}]"),
            None => format!("[SMB] Failed to connect: [{error_code}]"),
        };
        events.broadcast(agent_response_event(
            parent_agent_id,
            u32::from(DemonCommand::CommandPivot),
            request_id,
            "Error",
            &message,
            None,
        )?);
        return Ok(None);
    }

    let inner = parser.read_bytes("pivot connect inner demon init")?;
    if !is_classic_pivot_envelope(&inner) {
        return handle_native_pivot_connect(context, parent_agent_id, request_id, &inner).await;
    }
    let child_agent_id = inner_demon_agent_id(&inner).map_err(|error| {
        CommandDispatchError::InvalidCallbackPayload {
            command_id: u32::from(DemonCommand::CommandPivot),
            message: error.to_string(),
        }
    })?;
    let listener_name =
        registry.listener_name(parent_agent_id).await.unwrap_or_else(|| "smb".to_owned());

    // Verify the inner envelope contains a DEMON_INIT command; any other
    // command type is invalid in a pivot connect payload regardless of
    // whether the agent is already registered or not.
    let inner_command = inner_demon_command_id(&inner).map_err(|error| {
        CommandDispatchError::InvalidCallbackPayload {
            command_id: u32::from(DemonCommand::CommandPivot),
            message: error.to_string(),
        }
    })?;
    if inner_command != u32::from(DemonCommand::DemonInit) {
        return Err(CommandDispatchError::InvalidCallbackPayload {
            command_id: u32::from(DemonCommand::CommandPivot),
            message: "pivot connect payload did not contain a demon init envelope".to_owned(),
        });
    }

    // If the child agent is already registered this is a pivot reconnect.
    // Re-use the existing record (matching Havoc behaviour) instead of
    // calling parse_for_listener, which would reject the duplicate init.
    let child_agent = if registry.get(child_agent_id).await.is_some() {
        let timestamp = OffsetDateTime::now_utc().format(&Rfc3339).map_err(|e| {
            CommandDispatchError::InvalidCallbackPayload {
                command_id: u32::from(DemonCommand::CommandPivot),
                message: format!("failed to format reconnect timestamp: {e}"),
            }
        })?;
        // Reactivates the agent if it was marked dead and updates last_call_in.
        let updated = registry.set_last_call_in(child_agent_id, timestamp).await?;
        registry.add_link(parent_agent_id, child_agent_id).await?;
        events.broadcast(agent_mark_event(&updated));
        updated
    } else {
        let external_ip =
            registry.get(parent_agent_id).await.map(|agent| agent.external_ip).unwrap_or_default();
        let parsed = DemonPacketParser::with_init_secret_config(
            registry.clone(),
            context.init_secret_config.clone(),
        )
        .parse_for_listener(&inner, external_ip, &listener_name)
        .await;
        let agent = match parsed {
            Ok(crate::ParsedDemonPacket::Init(init)) => init.agent,
            Ok(_) => {
                return Err(CommandDispatchError::InvalidCallbackPayload {
                    command_id: u32::from(DemonCommand::CommandPivot),
                    message: "pivot connect payload did not contain a demon init envelope"
                        .to_owned(),
                });
            }
            Err(error) => {
                return Err(CommandDispatchError::InvalidCallbackPayload {
                    command_id: u32::from(DemonCommand::CommandPivot),
                    message: error.to_string(),
                });
            }
        };
        registry.add_link(parent_agent_id, agent.agent_id).await?;
        let pivots = registry.pivots(agent.agent_id).await;
        events.broadcast(agent_new_event(
            &listener_name,
            red_cell_common::demon::DEMON_MAGIC_VALUE,
            &agent,
            &pivots,
            crate::sockets::AgentSocketSnapshot::default(),
        ));
        agent
    };
    events.broadcast(agent_response_event(
        parent_agent_id,
        u32::from(DemonCommand::CommandPivot),
        request_id,
        "Good",
        &format!(
            "[SMB] Connected to pivot agent [{parent_agent_id:08X}]-<>-<>-[{}]",
            child_agent.name_id()
        ),
        None,
    )?);
    Ok(None)
}

pub(super) async fn handle_pivot_disconnect_callback(
    registry: &AgentRegistry,
    events: &EventBus,
    parent_agent_id: u32,
    request_id: u32,
    parser: &mut CallbackParser<'_>,
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let success = parser.read_u32("pivot disconnect success")?;
    let child_agent_id = parser.read_u32("pivot disconnect child agent id")?;
    if success == 0 {
        events.broadcast(agent_response_event(
            parent_agent_id,
            u32::from(DemonCommand::CommandPivot),
            request_id,
            "Error",
            &format!("[SMB] Failed to disconnect agent {child_agent_id:08X}"),
            None,
        )?);
        return Ok(None);
    }

    let affected =
        registry.disconnect_link(parent_agent_id, child_agent_id, "Disconnected").await?;
    for agent_id in affected {
        if let Some(agent) = registry.get(agent_id).await {
            events.broadcast(agent_mark_event(&agent));
        }
    }
    events.broadcast(agent_response_event(
        parent_agent_id,
        u32::from(DemonCommand::CommandPivot),
        request_id,
        "Info",
        &format!("[SMB] Agent disconnected {child_agent_id:08X}"),
        None,
    )?);
    Ok(None)
}

pub(super) async fn handle_pivot_command_callback(
    context: BuiltinDispatchContext<'_>,
    parent_agent_id: u32,
    parser: &mut CallbackParser<'_>,
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let package = parser.read_bytes("pivot command package")?;
    if let Some(body) = native_session_body(&package) {
        return handle_native_pivot_command(context, parent_agent_id, package.len(), body).await;
    }
    let parsed =
        DemonPacketParser::new(context.registry.clone()).parse(&package, String::new()).await;
    let (child_agent_id, packages) = match parsed {
        Ok(crate::ParsedDemonPacket::Callback { header, packages }) => (header.agent_id, packages),
        Ok(_) => {
            return Err(CommandDispatchError::InvalidCallbackPayload {
                command_id: u32::from(DemonCommand::CommandPivot),
                message: "pivot command payload did not contain a callback envelope".to_owned(),
            });
        }
        Err(error) => {
            return Err(CommandDispatchError::InvalidCallbackPayload {
                command_id: u32::from(DemonCommand::CommandPivot),
                message: error.to_string(),
            });
        }
    };

    let timestamp = OffsetDateTime::now_utc().format(&Rfc3339)?;
    let updated = context.registry.set_last_call_in(child_agent_id, timestamp).await?;
    context.events.broadcast(agent_mark_event(&updated));
    dispatch_builtin_packages(context, child_agent_id, &packages).await
}

pub(super) async fn dispatch_builtin_packages(
    context: BuiltinDispatchContext<'_>,
    agent_id: u32,
    packages: &[DemonCallbackPackage],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    dispatch_builtin_packages_inner(context, agent_id, packages, false).await
}

/// `include_get_job` 为 true 时注册 GET_JOB 处理器：Native v3 子代理的
/// 空会话轮询需要靠合成的 GET_JOB 出队并把任务带进同一加密响应。
async fn dispatch_builtin_packages_inner(
    context: BuiltinDispatchContext<'_>,
    agent_id: u32,
    packages: &[DemonCallbackPackage],
    include_get_job: bool,
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    if context.pivot_dispatch_depth >= context.max_pivot_chain_depth {
        let depth = context.pivot_dispatch_depth;
        let max_depth = context.max_pivot_chain_depth;

        warn!(
            agent_id = format_args!("0x{:08X}", agent_id),
            depth, max_depth, "pivot dispatch depth limit reached — dropping recursive dispatch"
        );

        // Broadcast an error event so the operator console surfaces this as a
        // COMMAND_ERROR for the triggering agent.
        let event = agent_response_event(
            agent_id,
            u32::from(DemonCommand::CommandError),
            0,
            "Error",
            &format!(
                "[Pivot] Dispatch depth limit reached ({depth}/{max_depth}) — \
                 recursive pivot chain rejected for agent {agent_id:08X}"
            ),
            None,
        )?;
        context.events.broadcast(event);

        return Ok(None);
    }

    let mut dispatcher =
        CommandDispatcher::with_max_download_bytes(context.downloads.max_download_bytes());
    dispatcher.register_builtin_handlers(
        BuiltinHandlerDependencies {
            registry: context.registry.clone(),
            events: context.events.clone(),
            database: context.database.clone(),
            sockets: context.sockets.clone(),
            downloads: context.downloads.clone(),
            pivot_dispatch_depth: context.pivot_dispatch_depth + 1,
            max_pivot_chain_depth: context.max_pivot_chain_depth,
            init_secret_config: context.init_secret_config.clone(),
        },
        include_get_job,
    );
    let endian = if context.registry.payload_is_big_endian(agent_id).await {
        PayloadEndian::Be
    } else {
        PayloadEndian::Le
    };
    let response = dispatcher.dispatch_packages(agent_id, packages, endian).await?;
    Ok((!response.is_empty()).then_some(response))
}

/// 处理 Native Wire v3 子代理的 ECDH 注册（经父代理 SMB 管道转发）。
async fn handle_native_pivot_connect(
    context: BuiltinDispatchContext<'_>,
    parent_agent_id: u32,
    request_id: u32,
    raw_initial: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let registry = context.registry;
    let events = context.events;
    let body = smb_frame_body(raw_initial)?;

    let listener_name =
        registry.listener_name(parent_agent_id).await.unwrap_or_else(|| "smb".to_owned());
    let keypair = context
        .database
        .ecdh()
        .get_keypair(&listener_name)
        .await?
        .ok_or_else(|| pivot_invalid("pivot 监听器密钥对不存在，无法解密子代理注册包"))?;
    let parsed = open_registration_packet(&keypair, PIVOT_REG_REPLAY_WINDOW_SECS, body)
        .map_err(|e| pivot_invalid(format!("子代理 ECDH 注册包解析失败：{e}")))?;

    let now = OffsetDateTime::now_utc();
    let external_ip =
        registry.get(parent_agent_id).await.map(|agent| agent.external_ip).unwrap_or_default();
    let (agent, legacy_ctr, seq_protected) =
        parse_ecdh_agent_metadata(&parsed.metadata, &external_ip, now)
            .map_err(|e| pivot_invalid(format!("子代理 ECDH 元数据解析失败：{e}")))?;
    let child_agent_id = agent.agent_id;
    if child_agent_id == parent_agent_id {
        return Err(pivot_invalid("子代理 agent_id 不能与父代理相同"));
    }

    let connection_id = ConnectionId::generate()
        .map_err(|e| pivot_invalid(format!("子代理 connection_id 生成失败：{e}")))?;
    let response = build_registration_response(&connection_id, &parsed.session_key, child_agent_id)
        .map_err(|e| pivot_invalid(format!("子代理注册响应构造失败：{e}")))?;

    let ecdh = context.database.ecdh();
    ecdh.store_session(&connection_id, child_agent_id, &parsed.session_key).await?;

    let existed = registry.get(child_agent_id).await.is_some();
    let child_agent = if existed {
        registry.reregister_full(agent.clone(), &listener_name, legacy_ctr, seq_protected).await?;
        if let Err(cleanup_err) =
            ecdh.delete_other_sessions_for_agent(child_agent_id, &connection_id).await
        {
            warn!(
                agent_id = format_args!("0x{child_agent_id:08X}"),
                %cleanup_err,
                "pivot 重注册清理旧会话失败"
            );
        }
        let timestamp = now.format(&Rfc3339)?;
        let updated = registry.set_last_call_in(child_agent_id, timestamp).await?;
        registry.add_link(parent_agent_id, child_agent_id).await?;
        events.broadcast(agent_mark_event(&updated));
        updated
    } else {
        if let Err(error) = registry
            .insert_full(agent.clone(), &listener_name, 0, legacy_ctr, true, seq_protected)
            .await
        {
            if let Err(cleanup_err) = ecdh.delete_session(&connection_id).await {
                warn!(%cleanup_err, "pivot 注册失败后回滚 ECDH 会话失败");
            }
            return Err(error.into());
        }
        registry.add_link(parent_agent_id, child_agent_id).await?;
        let pivots = registry.pivots(child_agent_id).await;
        events.broadcast(agent_new_event(
            &listener_name,
            0,
            &agent,
            &pivots,
            crate::sockets::AgentSocketSnapshot::default(),
        ));
        agent
    };

    events.broadcast(agent_response_event(
        parent_agent_id,
        u32::from(DemonCommand::CommandPivot),
        request_id,
        "Good",
        &format!(
            "[SMB] Connected to pivot agent [{parent_agent_id:08X}]-<>-<>-[{}]",
            child_agent.name_id()
        ),
        None,
    )?);

    let temp_id = pivot_temp_id(raw_initial)?;
    let wrapped = encode_child_pipe_data(child_agent_id, &response)?;
    let ack = encode_parent_pivot_task(DemonPivotCommand::SmbConnectAck, temp_id, &wrapped)?;
    Ok(Some(ack))
}

/// 处理 Native Wire v3 子代理会话请求：解密回调、派发任务并在同一响应里加密返回。
async fn handle_native_pivot_command(
    context: BuiltinDispatchContext<'_>,
    parent_agent_id: u32,
    _raw_len: usize,
    body: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let registry = context.registry;
    let header =
        NativeHeader::parse(body).map_err(|e| pivot_invalid(format!("pivot 帧头无效：{e}")))?;
    if header.direction() != NativeDirection::AgentToServer
        || header.command != NativeCommand::Session
    {
        return Err(pivot_invalid("pivot 帧方向或类型无效"));
    }
    let child_agent_id =
        extract_session_agent_id(body).ok_or_else(|| pivot_invalid("pivot 帧缺少有效 agent_id"))?;
    if registry.parent_of(child_agent_id).await != Some(parent_agent_id) {
        return Err(pivot_invalid(format!(
            "agent 0x{child_agent_id:08X} 不是父代理 0x{parent_agent_id:08X} 的 pivot 子节点"
        )));
    }

    let ecdh = context.database.ecdh();
    let (connection_id, session_key) = ecdh
        .lookup_session_by_agent(child_agent_id)
        .await?
        .ok_or_else(|| pivot_invalid(format!("agent 0x{child_agent_id:08X} 没有 ECDH 会话")))?;
    let opened = open_session_packet(&session_key, body)
        .map_err(|e| pivot_invalid(format!("pivot 会话解密失败：{e}")))?;
    if opened.header.agent_id != child_agent_id
        || opened.header.direction() != NativeDirection::AgentToServer
        || opened.header.command != NativeCommand::Session
    {
        return Err(pivot_invalid("pivot 会话头与 agent_id 不匹配"));
    }
    let seq = opened.header.seq;
    if !ecdh.advance_seq_num(&connection_id.0, child_agent_id, seq).await? {
        return Err(pivot_invalid(format!("pivot 会话重放：seq {seq} 已被使用")));
    }
    if let Err(error) = ecdh.touch_session(&connection_id.0).await {
        warn!(
            agent_id = format_args!("0x{child_agent_id:08X}"),
            %error,
            "pivot 会话 last_seen 更新失败"
        );
    }

    let mut packages: Vec<DemonCallbackPackage> = if opened.payload.is_empty() {
        Vec::new()
    } else {
        DemonMessage::from_bytes(&opened.payload)
            .map_err(|e| pivot_invalid(format!("pivot 会话内层载荷解析失败：{e}")))?
            .packages
            .into_iter()
            .map(|p| DemonCallbackPackage {
                command_id: p.command_id,
                request_id: p.request_id,
                payload: p.payload,
            })
            .collect()
    };
    // 子代理可能只发空会话包来拉取任务；补合成的 GET_JOB 触发出队。
    packages.insert(
        0,
        DemonCallbackPackage {
            command_id: u32::from(DemonCommand::CommandGetJob),
            request_id: 0,
            payload: Vec::new(),
        },
    );

    let response_bytes = dispatch_builtin_packages_inner(context, child_agent_id, &packages, true)
        .await?
        .unwrap_or_default();
    let sealed = seal_session_response(&session_key, child_agent_id, seq, &response_bytes)
        .map_err(|e| pivot_invalid(format!("pivot 响应加密失败：{e}")))?;
    let wrapped = encode_child_pipe_data(child_agent_id, &sealed)?;
    let package =
        encode_parent_pivot_task(DemonPivotCommand::SmbCommand, child_agent_id, &wrapped)?;
    Ok(Some(package))
}

pub(super) fn inner_demon_agent_id(bytes: &[u8]) -> Result<u32, DemonProtocolError> {
    Ok(red_cell_common::demon::DemonEnvelope::from_bytes(bytes)?.header.agent_id)
}

/// Extract the top-level command ID from a raw Demon envelope payload.
pub(super) fn inner_demon_command_id(bytes: &[u8]) -> Result<u32, DemonProtocolError> {
    let envelope = red_cell_common::demon::DemonEnvelope::from_bytes(bytes)?;
    if envelope.payload.len() < 4 {
        return Err(DemonProtocolError::BufferTooShort {
            context: "inner command id",
            expected: 4,
            actual: envelope.payload.len(),
        });
    }
    Ok(u32::from_be_bytes([
        envelope.payload[0],
        envelope.payload[1],
        envelope.payload[2],
        envelope.payload[3],
    ]))
}
