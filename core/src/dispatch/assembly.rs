use red_cell_common::demon::DemonCommand;
use tracing::warn;

use crate::{AgentRegistry, Database, EventBus};

use super::{
    BofChunkTracker, CallbackParser, CommandDispatchError, DOTNET_INFO_ENTRYPOINT_EXECUTED,
    DOTNET_INFO_FAILED, DOTNET_INFO_FINISHED, DOTNET_INFO_NET_VERSION, DOTNET_INFO_PATCHED,
    DownloadTracker, PAYLOAD_ENDIAN, PayloadEndian, SL_CALLBACK_CHUNK, SL_CHUNK_KIND_CLIPBOARD,
    SL_CHUNK_KIND_FS, SL_CHUNK_KIND_HARVEST, SL_CHUNK_KIND_INJECT_DLL,
    SL_CHUNK_KIND_INJECT_SHELLCODE, SL_CHUNK_KIND_INPUT, SL_CHUNK_KIND_MEMFILE, SL_CHUNK_KIND_PROC,
    SL_CHUNK_KIND_PROC_COMMAND, SL_CHUNK_KIND_SCREEN_STREAM, SL_CHUNK_KIND_SCREENSHOT,
    SL_CHUNK_KIND_SPAWN_DLL, SL_CHUNK_KIND_TRANSFER, broadcast_and_persist_agent_response,
    loot_context, parse_chunk,
};

// Re-import agent_response_event for the other handler functions that still use it.
#[allow(unused_imports)]
use super::agent_response_event;

/// Havoc BOF/CoffeeLdr callback sub-type: standard output from the BOF.
pub(super) const BOF_CALLBACK_OUTPUT: u32 = 0x00;
/// Havoc BOF/CoffeeLdr callback sub-type: error output from the BOF.
pub(super) const BOF_CALLBACK_ERROR: u32 = 0x0d;
/// Havoc `COMMAND_INLINEEXECUTE_EXCEPTION` — an exception was thrown during BOF execution.
pub(super) const BOF_EXCEPTION: u32 = 1;
/// Havoc `COMMAND_INLINEEXECUTE_SYMBOL_NOT_FOUND` — a required DLL export was not resolved.
pub(super) const BOF_SYMBOL_NOT_FOUND: u32 = 2;
/// Havoc `COMMAND_INLINEEXECUTE_RAN_OK` — the BOF ran to completion successfully.
pub(super) const BOF_RAN_OK: u32 = 3;
/// Havoc `COMMAND_INLINEEXECUTE_COULD_NO_RUN` — the loader could not start the BOF at all.
pub(super) const BOF_COULD_NOT_RUN: u32 = 4;

/// 判断一条回调是否是本项目的 BOF 分片帧（前 4 字节小端 0x53）。
///
/// 仅供 dispatcher 注册闭包在进入原生解析器前分流；分片帧的 kind 决定最终
/// 落库路径，与回调挂在哪条命令号上无关，所以每个相关命令都要先嗅一次。
pub(super) fn is_chunk_frame(payload: &[u8]) -> bool {
    payload.len() >= 4
        && u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) == SL_CALLBACK_CHUNK
}

/// 处理一条 `SlEmitChunk` 分片回调。
///
/// 没凑齐就静默返回；凑齐后按 `kind` 分派到对应命令的落库路径。
pub(super) async fn handle_chunk_callback(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    downloads: &DownloadTracker,
    chunks: &BofChunkTracker,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let command_id = u32::from(DemonCommand::CommandInlineExecute);
    let frame = parse_chunk(payload, command_id)?;
    let kind = frame.kind;
    // 没凑齐就先返回；后续分片会继续塞进同一张共享表。
    let Some(bytes) = chunks.push(agent_id, request_id, frame) else {
        return Ok(None);
    };

    match kind {
        SL_CHUNK_KIND_CLIPBOARD => {
            let response =
                red_cell_common::clipboard::decode_response(&bytes).map_err(|error| {
                    CommandDispatchError::InvalidCallbackPayload {
                        command_id,
                        message: format!("剪贴板分片重组后解码失败：{error}"),
                    }
                })?;
            super::clipboard::persist_clipboard_response(
                registry, database, events, agent_id, request_id, response,
            )
            .await?;
        }
        SL_CHUNK_KIND_SCREENSHOT => {
            // BOF 产物固定小端（与 Specter 原生 2510 响应同格式）。Archon 的回调
            // 作用域是 Be，这里显式切回 Le 再交给原生解码器，避免字段被读反。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::screenshot::handle_screenshot_callback(
                        registry, database, events, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        // 2530 / 2560 的正常通道是 KCP；能落到这里说明 agent 走了 BOF 分片降级路径。
        // 重组后的字节就是一条完整的原生回调体，直接交给对应 handler 解析落库，
        // 不另造格式——这样降级路径与原生命令的落库结果保持一致。
        SL_CHUNK_KIND_TRANSFER => {
            // 分片只有 Rust agent 会发（小端）；显式切回 Le，避免被外层 Be 作用域读反。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::transfer::handle_transfer_callback(
                        events, downloads, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        SL_CHUNK_KIND_MEMFILE => {
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::transfer::handle_mem_file_callback(events, agent_id, request_id, &bytes),
                )
                .await?;
        }
        SL_CHUNK_KIND_INPUT => {
            // 2600 成功回执为空、失败带原因文本；与原生路径同口径走 handler，
            // 不静默丢弃，否则等待回执的一方会一直等到超时。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::screen_input::handle_screen_input_callback(agent_id, request_id, &bytes),
                )
                .await?;
        }
        SL_CHUNK_KIND_SCREEN_STREAM => {
            // 2590 的正常通道是 UDP 2601（FEC + NACK）。agent 拿不到 UDP 时才走
            // BOF 分片降级，重组后的字节与原生 2590 回调体完全一致，交给同一个
            // handler 解析。这里必须用全局槽：原生 2590 handler 注册时取的就是
            // `FrameSink::global()`，用独立实例会让 UI 拉不到降级路径进来的帧。
            super::screen_stream::handle_screen_stream_callback(
                crate::frame_sink::FrameSink::global(),
                agent_id,
                request_id,
                &bytes,
            )
            .await?;
        }
        SL_CHUNK_KIND_HARVEST => {
            // 2580 凭据采集：BOF 产物与 Specter 原生 2580 回执同格式（小端）。
            // Archon 的回调作用域是 Be，这里显式切回 Le 再交给原生解码器。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::harvest::handle_harvest_callback(
                        registry, database, events, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        SL_CHUNK_KIND_PROC => {
            // 12 进程列表：BOF 产物与 Specter 原生 12 号回执同格式（小端）。
            // Archon 的回调作用域是 Be，这里显式切回 Le 再交给原生解码器。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::process::handle_process_list_callback(
                        registry, database, events, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        SL_CHUNK_KIND_PROC_COMMAND => {
            // 4112 进程子命令：Modules / Grep / Memory / Kill 四合一。
            // 首字段 subcmd 由原生解码器分流，与直接回 0x1010 同一条落库路径。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::process::handle_process_command_callback(
                        registry, database, events, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        SL_CHUNK_KIND_FS => {
            // 15 文件系统：八条短回执子命令。Download / Upload 仍在 agent 侧走原生，
            // 不会落到这里；重组后的字节与原生 15 号回执完全一致。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::handle_filesystem_callback(
                        registry, database, events, downloads, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        SL_CHUNK_KIND_INJECT_DLL => {
            // 22 DLL 注入：BOF 产物只有 `[status u32]`，复用原生状态解码器。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::process::handle_inject_dll_callback(
                        registry, database, events, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        SL_CHUNK_KIND_INJECT_SHELLCODE => {
            // 24 Shellcode 注入：产物同 22。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::process::handle_inject_shellcode_callback(
                        registry, database, events, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        SL_CHUNK_KIND_SPAWN_DLL => {
            // 26 SpawnDll：产物同 22。
            PAYLOAD_ENDIAN
                .scope(
                    PayloadEndian::Le,
                    super::process::handle_spawn_dll_callback(
                        registry, database, events, agent_id, request_id, &bytes,
                    ),
                )
                .await?;
        }
        other => {
            // 未登记的种类说明 agent 与本端版本不一致；整包丢弃，不让它污染别的命令。
            warn!(agent_id, request_id, kind = other, "未知 BOF 分片种类，整包丢弃");
        }
    }
    Ok(None)
}
/// Handle a `COMMAND_INLINEEXECUTE` (BOF/CoffeeLdr) callback from a Demon agent.
///
/// Parses the Havoc BOF callback sub-type and emits an operator event describing
/// the outcome.  Sub-types are:
///
/// | Value  | Meaning |
/// |--------|---------|
/// | `0x00` | Standard output text produced by the BOF |
/// | `0x0d` | Error output text produced by the BOF |
/// | `1`    | An exception occurred during BOF execution |
/// | `2`    | A required symbol (DLL export) was not found |
/// | `3`    | BOF ran to completion (`COMMAND_INLINEEXECUTE_RAN_OK`) |
/// | `4`    | BOF could not be started (`COMMAND_INLINEEXECUTE_COULD_NO_RUN`) |
/// 兼容旧调用点的入口：内部自建重组表。
///
/// 生产路径（dispatcher 注册闭包）必须走带共享 [`BofChunkTracker`] 的版本，
/// 否则每个回调都会新建一张空表，分片永远凑不齐。
// 只有单元测试还在用这个签名（测试里都是单片回调，不需要跨回调共享表）。
#[allow(dead_code)]
pub(super) async fn handle_inline_execute_callback(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let chunks = BofChunkTracker::new();
    // 测试入口没有下载表可用，临时建一张仅本回调内有效的表；
    // 生产路径由 dispatcher 注册闭包注入共享实例（见 `register_output_handlers`）。
    let downloads = DownloadTracker::from_max_download_bytes(crate::DEFAULT_MAX_DOWNLOAD_BYTES);
    handle_inline_execute_callback_with_chunks(
        registry, database, events, &downloads, &chunks, agent_id, request_id, payload,
    )
    .await
}

/// 带共享分片表的 BOF 回调入口。
pub(super) async fn handle_inline_execute_callback_with_chunks(
    registry: &AgentRegistry,
    database: &Database,
    events: &EventBus,
    downloads: &DownloadTracker,
    chunks: &BofChunkTracker,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    // 分片回调是本项目扩展，线格式固定小端。这里按原始字节嗅探，不经过
    // `PAYLOAD_ENDIAN`：Archon 的回调作用域是 Be，若交给解析器先读，
    // `53 00 00 00` 会被读成 `0x53000000`，整包落进未知类型分支静默丢弃。
    if payload.len() >= 4
        && u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) == SL_CALLBACK_CHUNK
    {
        return handle_chunk_callback(
            registry, database, events, downloads, chunks, agent_id, request_id, payload,
        )
        .await;
    }

    let mut parser = CallbackParser::new(payload, u32::from(DemonCommand::CommandInlineExecute));
    let callback_type = parser.read_u32("bof callback type")?;

    let (kind, message, output_text) = match callback_type {
        BOF_CALLBACK_OUTPUT => {
            let output = parser.read_oem_string("bof output")?;
            ("Good", format!("Received BOF Output [{} bytes]:", output.len()), Some(output))
        }
        BOF_CALLBACK_ERROR => {
            let output = parser.read_oem_string("bof error output")?;
            ("Error", format!("Received BOF Error Output [{} bytes]:", output.len()), Some(output))
        }
        BOF_EXCEPTION => {
            let exception = parser.read_u32("bof exception code")?;
            let address = parser.read_u64("bof exception address")?;
            (
                "Error",
                format!(
                    "Exception 0x{exception:08X} occurred while executing BOF at address \
                     0x{address:016X}"
                ),
                None,
            )
        }
        BOF_SYMBOL_NOT_FOUND => {
            let symbol = parser.read_string("bof missing symbol")?;
            ("Error", format!("Symbol not found: {symbol}"), None)
        }
        BOF_RAN_OK => {
            // BOF 已结束，未凑齐的分片不会再有后续；主动清掉，别占着内存等超时。
            let dropped = chunks.discard_request(agent_id, request_id);
            if dropped > 0 {
                warn!(agent_id, request_id, dropped, "BOF 已结束，丢弃未凑齐的分片");
            }
            ("Good", "BOF execution completed".to_owned(), None)
        }
        BOF_COULD_NOT_RUN => ("Error", "Failed to execute object file".to_owned(), None),
        unknown => {
            warn!(
                agent_id,
                request_id, unknown, "unknown BOF callback type — callback silently dropped"
            );
            return Ok(None);
        }
    };

    let context = loot_context(registry, agent_id, request_id).await;
    broadcast_and_persist_agent_response(
        database,
        events,
        super::AgentResponseEntry {
            agent_id,
            command_id: u32::from(DemonCommand::CommandInlineExecute),
            request_id,
            kind: kind.to_owned(),
            message: message.clone(),
            extra: Default::default(),
            output: output_text.clone().unwrap_or_default(),
        },
        &context,
    )
    .await?;
    Ok(None)
}

pub(super) async fn handle_assembly_inline_execute_callback(
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let mut parser =
        CallbackParser::new(payload, u32::from(DemonCommand::CommandAssemblyInlineExecute));
    let info_id = parser.read_u32("assembly inline execute info id")?;

    let (kind, message) = match info_id {
        DOTNET_INFO_PATCHED => {
            ("Info", "[HwBpEngine] Amsi/Etw has been hooked & patched".to_owned())
        }
        DOTNET_INFO_NET_VERSION => {
            ("Info", format!("Using CLR Version: {}", parser.read_utf16("assembly clr version")?))
        }
        DOTNET_INFO_ENTRYPOINT_EXECUTED => (
            "Good",
            format!(
                "Assembly has been executed [Thread: {}]",
                parser.read_u32("assembly entrypoint thread id")?
            ),
        ),
        DOTNET_INFO_FINISHED => ("Good", "Finished executing assembly.".to_owned()),
        DOTNET_INFO_FAILED => {
            ("Error", "Failed to execute assembly or initialize the clr".to_owned())
        }
        unknown => {
            warn!(
                agent_id,
                request_id, unknown, "unknown .NET assembly info ID — callback silently dropped"
            );
            return Ok(None);
        }
    };

    events.broadcast(agent_response_event(
        agent_id,
        u32::from(DemonCommand::CommandAssemblyInlineExecute),
        request_id,
        kind,
        &message,
        None,
    )?);
    Ok(None)
}

/// Handle a `CommandPsImport` (0x1011) callback from a Demon agent.
///
/// When the agent finishes importing a PowerShell script into memory it sends
/// back a callback with a single UTF-8 output string describing the result.
/// This handler reads the output and broadcasts it to connected operators.
pub(super) async fn handle_ps_import_callback(
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let mut parser = CallbackParser::new(payload, u32::from(DemonCommand::CommandPsImport));
    let output = parser.read_string("ps import output")?;

    let message = if output.is_empty() {
        "PowerShell script imported successfully".to_owned()
    } else {
        output
    };

    events.broadcast(agent_response_event(
        agent_id,
        u32::from(DemonCommand::CommandPsImport),
        request_id,
        "Good",
        &message,
        None,
    )?);
    Ok(None)
}

pub(super) async fn handle_assembly_list_versions_callback(
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let mut parser =
        CallbackParser::new(payload, u32::from(DemonCommand::CommandAssemblyListVersions));
    let mut output = String::new();
    while !parser.is_empty() {
        output.push_str(&format!("   - {}\n", parser.read_utf16("assembly version")?));
    }

    events.broadcast(agent_response_event(
        agent_id,
        u32::from(DemonCommand::CommandAssemblyListVersions),
        request_id,
        "Info",
        "List available assembly versions:",
        Some(output.trim_end().to_owned()),
    )?);
    Ok(None)
}
